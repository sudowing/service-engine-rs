//! The gRPC server: the `.proto` text compiled at runtime (`protox` ->
//! `prost_reflect::DescriptorPool`, as `@grpc/proto-loader` loads it in
//! Node) and served by one generic tonic unary handler that routes by
//! method path, decodes the request into a `DynamicMessage`, converts it
//! the way protobufjs does, dispatches to the resource layer and encodes
//! the response. Unknown methods answer `UNIMPLEMENTED` like grpc-js.
//! Node exposes no server reflection, so neither does this server.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use bytes::{Buf, BufMut, Bytes};
use prost_reflect::{DescriptorPool, DynamicMessage, MessageDescriptor};
use protox::file::{ChainFileResolver, File, FileResolver, GoogleFileResolver};
use service_engine_core::constants::HEADER_SERVED_BY;
use service_engine_core::health::GrpcState;
use service_engine_core::service::ServiceState;
use tonic::codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder};

use crate::health::{CHECK_PATH, HealthService, WATCH_PATH};
use crate::methods::{self, Operation};
use crate::structs::{encode_object, to_object};

/// A bound, serving gRPC server (`grpcService`, P-021).
#[derive(Debug)]
pub struct GrpcServer {
    /// the address the server listens on
    pub local_addr: SocketAddr,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    /// what readiness reports for this server (`checks.grpc`)
    state: Arc<GrpcState>,
}

impl GrpcServer {
    /// Stop serving (grpc-js `tryShutdown`); readiness reports gRPC down
    /// from now on.
    pub fn shutdown(mut self) {
        self.state.set_serving(false);
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

/// What [`serve_with`] adds to the generated service (P2, P23).
#[derive(Debug, Default)]
pub struct ServeOptions {
    /// `grpc.health.v1.Health`, served on the same port
    pub health: Option<HealthService>,
    /// `x-served-by: <value>` initial metadata on every method
    pub served_by: Option<String>,
    /// marked serving once bound, not serving after shutdown
    pub state: Option<Arc<GrpcState>>,
}

/// Why starting the server failed (becomes `StartupError BAD_GRPC_BIND`,
/// P-041).
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// the generated proto did not compile
    #[error("invalid proto: {0}")]
    Proto(String),
    /// the port could not be bound
    #[error("bind failed: {0}")]
    Bind(String),
}

/// The generated proto, resolvable as `service.proto`.
struct InMemory(String);

impl FileResolver for InMemory {
    fn resolve_path(&self, path: &Path) -> Option<String> {
        (path == Path::new("service.proto")).then(|| "service.proto".to_owned())
    }

    fn open_file(&self, name: &str) -> Result<File, protox::Error> {
        if name == "service.proto" {
            File::from_source(name, &self.0)
        } else {
            Err(protox::Error::file_not_found(name))
        }
    }
}

/// `protoLoader.loadSync(protoString)`
pub fn compile(proto: &str) -> Result<DescriptorPool, ServeError> {
    let mut resolver = ChainFileResolver::new();
    resolver.add(InMemory(proto.to_owned()));
    resolver.add(GoogleFileResolver::new());
    let mut compiler = protox::Compiler::with_file_resolver(resolver);
    compiler.include_imports(true);
    compiler
        .open_file("service.proto")
        .map_err(|e| ServeError::Proto(e.to_string()))?;
    Ok(compiler.descriptor_pool())
}

/// A method's handler and message types.
#[derive(Clone)]
struct Method {
    input: MessageDescriptor,
    output: MessageDescriptor,
    /// `None` for `service_healthz`
    target: Option<(String, Operation)>,
}

/// grpc-js' default receive limit (4 MiB).
const MAX_RECEIVE_MESSAGE_LENGTH: usize = 4 * 1024 * 1024;

/// Bytes in, bytes out: messages are (de)coded by the caller. Used by the
/// server and usable with `tonic::client::Grpc` for dynamic clients.
#[derive(Clone, Copy, Debug, Default)]
pub struct RawCodec;

/// [`RawCodec`]'s encoder.
#[derive(Debug)]
pub struct RawEncoder;
/// [`RawCodec`]'s decoder.
#[derive(Debug)]
pub struct RawDecoder;

impl Encoder for RawEncoder {
    type Item = Bytes;
    type Error = tonic::Status;
    fn encode(&mut self, item: Bytes, dst: &mut EncodeBuf<'_>) -> Result<(), tonic::Status> {
        dst.put(item);
        Ok(())
    }
}

impl Decoder for RawDecoder {
    type Item = Bytes;
    type Error = tonic::Status;
    fn decode(&mut self, src: &mut DecodeBuf<'_>) -> Result<Option<Bytes>, tonic::Status> {
        let len = src.remaining();
        // grpc-js' default `grpc.max_receive_message_length` and its error
        if len > MAX_RECEIVE_MESSAGE_LENGTH {
            return Err(tonic::Status::resource_exhausted(format!(
                "Received message larger than max ({len} vs {MAX_RECEIVE_MESSAGE_LENGTH})"
            )));
        }
        Ok(Some(src.copy_to_bytes(len)))
    }
}

impl Codec for RawCodec {
    type Encode = Bytes;
    type Decode = Bytes;
    type Encoder = RawEncoder;
    type Decoder = RawDecoder;
    fn encoder(&mut self) -> RawEncoder {
        RawEncoder
    }
    fn decoder(&mut self) -> RawDecoder {
        RawDecoder
    }
}

/// The service's handlers by method path (`/service.<App>/<Method>`).
pub struct GrpcService {
    state: Arc<ServiceState>,
    methods: HashMap<String, Method>,
    health: Option<HealthService>,
    served_by: Option<http::HeaderValue>,
}

impl GrpcService {
    /// `grpcService.addService(protoService[AppShortName].service, grpcMethods)`
    pub fn new(proto: &str, state: Arc<ServiceState>) -> Result<Self, ServeError> {
        let pool = compile(proto)?;
        let service_name = format!("service.{}", state.app_short_name);
        let service = pool
            .get_service_by_name(&service_name)
            .ok_or_else(|| ServeError::Proto(format!("no service {service_name}")))?;
        let mut targets: HashMap<String, (String, Operation)> = HashMap::new();
        for name in state.resources.keys() {
            let published = state.publication(name);
            let rn = service_engine_core::naming::transform_name_for_resolver(name);
            for (op, on, prefix) in [
                (Operation::Read, published.read, "Read"),
                (Operation::Search, published.search, "Search"),
                (Operation::Create, published.create, "Create"),
                (Operation::Update, published.update, "Update"),
                (Operation::Delete, published.delete, "Delete"),
            ] {
                if on {
                    targets.insert(format!("{prefix}{rn}"), (name.clone(), op));
                }
            }
        }
        let mut methods = HashMap::new();
        for m in service.methods() {
            let target = targets.get(m.name()).cloned();
            if target.is_none() && m.name() != "service_healthz" {
                continue;
            }
            methods.insert(
                format!("/{}/{}", service_name, m.name()),
                Method {
                    input: m.input(),
                    output: m.output(),
                    target,
                },
            );
        }
        Ok(GrpcService {
            state,
            methods,
            health: None,
            served_by: None,
        })
    }

    /// Also serve `grpc.health.v1.Health` (P2).
    pub fn with_health(mut self, health: HealthService) -> Self {
        self.health = Some(health);
        self
    }

    /// Send `x-served-by: <value>` initial metadata on every method (P23).
    pub fn with_served_by(mut self, value: Option<&str>) -> Self {
        self.served_by = value.and_then(|v| http::HeaderValue::from_str(v).ok());
        self
    }

    /// One unary call by method path (`/service.<App>/<Method>`): decode
    /// the request, dispatch, encode the response. Unknown paths answer
    /// `UNIMPLEMENTED`.
    pub async fn call_path(&self, path: &str, request: Bytes) -> Result<Bytes, tonic::Status> {
        match self.methods.get(path) {
            Some(method) => self.guarded(path, method, request).await,
            None => Err(tonic::Status::unimplemented(format!(
                "The server does not implement the method {path}"
            ))),
        }
    }

    /// The request / response message types of a method path.
    pub fn message_types(&self, path: &str) -> Option<(MessageDescriptor, MessageDescriptor)> {
        self.methods
            .get(path)
            .map(|m| (m.input.clone(), m.output.clone()))
    }

    /// [`Self::call`] behind the generic guard (`withErrorGuard`, P3): a
    /// panic answers `INTERNAL` instead of resetting the stream.
    async fn guarded(
        &self,
        path: &str,
        method: &Method,
        request: Bytes,
    ) -> Result<Bytes, tonic::Status> {
        methods::guard(
            &self.state.logger,
            method_name(path),
            self.call(method, request),
        )
        .await
    }

    /// One unary call: decode, dispatch, encode.
    async fn call(&self, method: &Method, request: Bytes) -> Result<Bytes, tonic::Status> {
        let decoded = DynamicMessage::decode(method.input.clone(), request)
            .map_err(|_| tonic::Status::internal("Error deserializing request"))?;
        let args = to_object(&decoded);
        let response = match &method.target {
            None => methods::healthz(&self.state),
            Some((name, op)) => methods::handle(&self.state, name, *op, args).await?,
        };
        let bytes = encode_object(&method.output, &response)
            .map_err(|_| tonic::Status::internal("Error serializing response"))?;
        Ok(Bytes::from(bytes))
    }

    /// Route an HTTP/2 request. Every implemented method's response
    /// starts with the `x-served-by` header when configured (grpc-js
    /// `call.sendMetadata` before the handler runs).
    pub async fn route(
        self: Arc<Self>,
        req: http::Request<axum::body::Body>,
    ) -> http::Response<axum::body::Body> {
        let served_by = self.served_by.clone();
        let (mut response, implemented) = self.dispatch(req).await;
        if implemented && let Some(value) = served_by {
            response.headers_mut().insert(HEADER_SERVED_BY, value);
        }
        response
    }

    /// The response, and whether a method implemented the path (any other
    /// path answers grpc-js' `UNIMPLEMENTED`).
    async fn dispatch(
        self: Arc<Self>,
        req: http::Request<axum::body::Body>,
    ) -> (http::Response<axum::body::Body>, bool) {
        let path = req.uri().path().to_owned();
        if let Some(health) = self.health.clone() {
            let logger = self.state.logger.clone();
            if path == CHECK_PATH {
                let unary = tower::service_fn(move |request: tonic::Request<Bytes>| {
                    let health = health.clone();
                    let logger = logger.clone();
                    async move {
                        methods::guard(&logger, "Check", health.check(request.into_inner()))
                            .await
                            .map(tonic::Response::new)
                    }
                });
                let response = node_grpc().unary(unary, req).await;
                return (node_grpc_message(response.map(axum::body::Body::new)), true);
            }
            if path == WATCH_PATH {
                let streaming = tower::service_fn(move |request: tonic::Request<Bytes>| {
                    let health = health.clone();
                    let logger = logger.clone();
                    async move {
                        // a failure ends the streaming call with INTERNAL
                        let rx = methods::guard(&logger, "Watch", async {
                            health.watch(request.into_inner())
                        })
                        .await?;
                        Ok::<_, tonic::Status>(tonic::Response::new(
                            tonic::codegen::tokio_stream::wrappers::ReceiverStream::new(rx),
                        ))
                    }
                });
                let response = node_grpc().server_streaming(streaming, req).await;
                return (node_grpc_message(response.map(axum::body::Body::new)), true);
            }
        }
        let Some(method) = self.methods.get(&path).cloned() else {
            let status = tonic::Status::unimplemented(format!(
                "The server does not implement the method {path}"
            ));
            return (node_grpc_message(status.into_http()), false);
        };
        let svc = Arc::clone(&self);
        let unary = tower::service_fn(move |request: tonic::Request<Bytes>| {
            let svc = Arc::clone(&svc);
            let method = method.clone();
            let path = path.clone();
            async move {
                svc.guarded(&path, &method, request.into_inner())
                    .await
                    .map(tonic::Response::new)
            }
        });
        let response = node_grpc().unary(unary, req).await;
        (node_grpc_message(response.map(axum::body::Body::new)), true)
    }
}

/// `SearchUsers` of `/service.App/SearchUsers` (the handler's key).
fn method_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// A default grpc-js server accepts gzip and deflate requests and checks
/// the size itself (in the decoder, for grpc-js' status).
fn node_grpc() -> tonic::server::Grpc<RawCodec> {
    tonic::server::Grpc::new(RawCodec)
        .accept_compressed(tonic::codec::CompressionEncoding::Gzip)
        .accept_compressed(tonic::codec::CompressionEncoding::Deflate)
        .max_decoding_message_size(usize::MAX)
}

/// grpc-js writes `grpc-message` with `encodeURI(details)` (its clients
/// read it back with `decodeURI`, which leaves `?`, `#` and other reserved
/// characters encoded); tonic encodes a different set. Re-encode the
/// trailer like Node, in trailers-only headers and in body trailers.
fn node_grpc_message(
    response: http::Response<axum::body::Body>,
) -> http::Response<axum::body::Body> {
    let (mut parts, body) = response.into_parts();
    reencode_message(&mut parts.headers);
    http::Response::from_parts(parts, axum::body::Body::new(NodeTrailers(body)))
}

fn reencode_message(headers: &mut http::HeaderMap) {
    let Some(value) = headers.get("grpc-message") else {
        return;
    };
    let raw = percent_encoding::percent_decode(value.as_bytes())
        .decode_utf8_lossy()
        .into_owned();
    if let Ok(v) = http::HeaderValue::from_str(&encode_uri(&raw)) {
        headers.insert("grpc-message", v);
    }
}

/// JS `encodeURI(s)`
pub fn encode_uri(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || ";,/?:@&=+$-_.!~*'()#".contains(c) {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// A body whose trailers get [`reencode_message`].
struct NodeTrailers(axum::body::Body);

impl http_body::Body for NodeTrailers {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, axum::Error>>> {
        std::pin::Pin::new(&mut self.0).poll_frame(cx).map(|frame| {
            frame.map(|frame| {
                frame.map(|frame| match frame.into_trailers() {
                    Ok(mut trailers) => {
                        reencode_message(&mut trailers);
                        http_body::Frame::trailers(trailers)
                    }
                    Err(frame) => frame,
                })
            })
        })
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.0.size_hint()
    }
}

/// Compile `proto`, bind `0.0.0.0:<port>` (insecure, HTTP/2) and start
/// serving; resolves once bound (P-021).
pub async fn serve(
    proto: &str,
    state: Arc<ServiceState>,
    port: u16,
) -> Result<GrpcServer, ServeError> {
    serve_with(proto, state, port, ServeOptions::default()).await
}

/// [`serve`] with the health service, `x-served-by` and the readiness
/// state (P2, P23).
pub async fn serve_with(
    proto: &str,
    state: Arc<ServiceState>,
    port: u16,
    options: ServeOptions,
) -> Result<GrpcServer, ServeError> {
    let mut service = GrpcService::new(proto, state)?.with_served_by(options.served_by.as_deref());
    if let Some(health) = options.health {
        service = service.with_health(health);
    }
    let service = Arc::new(service);
    let grpc_state = options
        .state
        .unwrap_or_else(|| Arc::new(GrpcState::new(serde_json::json!(port))));
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port))
        .await
        .map_err(|e| ServeError::Bind(e.to_string()))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| ServeError::Bind(e.to_string()))?;
    let app = axum::Router::new().fallback(move |req: http::Request<axum::body::Body>| {
        let service = Arc::clone(&service);
        async move { service.route(req).await }
    });
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    grpc_state.bound(local_addr.port());
    let serving = Arc::clone(&grpc_state);
    tokio::spawn(async move {
        let stopping = Arc::clone(&serving);
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
                // shut down (or the handle dropped): no longer serving
                stopping.set_serving(false);
            })
            .await;
        serving.set_serving(false);
    });
    Ok(GrpcServer {
        local_addr,
        shutdown: Some(tx),
        state: grpc_state,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P14 (Node `18c4883`; the port's P-040): the proto is compiled in
    /// memory, well-known imports resolve from bundled definitions
    /// (`google/protobuf/struct.proto` for Struct and Value), any other
    /// import is an error, and nothing touches the filesystem.
    #[test]
    fn compiles_in_memory_with_bundled_well_known_types() {
        let proto = "syntax = \"proto3\"; package service;\n\
            import \"google/protobuf/struct.proto\";\n\
            message Doc { optional google.protobuf.Value doc = 1; optional google.protobuf.Struct geo = 2; }\n\
            service App { rpc Get(Doc) returns (Doc); }";
        let pool = compile(proto).expect("well-known imports resolve");
        let doc = pool.get_message_by_name("service.Doc").unwrap();
        assert_eq!(
            doc.get_field_by_name("doc")
                .unwrap()
                .kind()
                .as_message()
                .unwrap()
                .full_name(),
            "google.protobuf.Value"
        );
        let other = "syntax = \"proto3\"; package service; import \"elsewhere/other.proto\";";
        assert!(matches!(compile(other), Err(ServeError::Proto(_))));
    }

    /// P11: an encoded `google.protobuf.Value` (as `encodeValue` builds it)
    /// round-trips through the wire format.
    #[test]
    fn encodes_json_columns_as_google_protobuf_value() {
        let proto = "syntax = \"proto3\"; package service;\n\
            import \"google/protobuf/struct.proto\";\n\
            message Doc { optional google.protobuf.Value doc = 1; }";
        let desc = compile(proto)
            .unwrap()
            .get_message_by_name("service.Doc")
            .unwrap();
        let roundtrip = |doc: serde_json::Value| {
            let value = service_engine_core::interop::encode_value(
                &service_engine_core::value::JsValue::from(doc),
            )
            .unwrap();
            let record = service_engine_core::value::JsValue::Object(
                [("doc".to_owned(), value)].into_iter().collect(),
            );
            let bytes = encode_object(&desc, &record).unwrap();
            to_object(&DynamicMessage::decode(desc.clone(), bytes.as_slice()).unwrap())
                .to_json_value()
        };
        assert_eq!(
            roundtrip(serde_json::json!({ "a": 1, "b": [true, null, "x"] })),
            serde_json::json!({ "doc": { "structValue": { "fields": {
                "a": { "numberValue": 1 },
                "b": { "listValue": { "values": [
                    { "boolValue": true }, { "nullValue": "NULL_VALUE" }, { "stringValue": "x" }
                ] } }
            } } } })
        );
        assert_eq!(
            roundtrip(serde_json::json!([1, 2])),
            serde_json::json!({ "doc": { "listValue": { "values": [{ "numberValue": 1 }, { "numberValue": 2 }] } } })
        );
        assert_eq!(
            roundtrip(serde_json::json!("abc")),
            serde_json::json!({ "doc": { "stringValue": "abc" } })
        );
        assert_eq!(
            roundtrip(serde_json::json!(5)),
            serde_json::json!({ "doc": { "numberValue": 5 } })
        );
        assert_eq!(
            roundtrip(serde_json::json!(true)),
            serde_json::json!({ "doc": { "boolValue": true } })
        );
        // SQL NULL: the optional field is unset
        assert_eq!(roundtrip(serde_json::Value::Null), serde_json::json!({}));
    }

    #[test]
    fn encodes_grpc_message_like_encode_uri() {
        assert_eq!(encode_uri("a ?#\"{}é"), "a%20?#%22%7B%7D%C3%A9");
        let mut headers = http::HeaderMap::new();
        headers.insert("grpc-message", http::HeaderValue::from_static("x%20%3F%23"));
        reencode_message(&mut headers);
        assert_eq!(headers["grpc-message"], "x%20?#");
    }
}
