//! The protocol exchange node-pg performs: startup + authentication, the
//! simple `Query`, and the unnamed `Parse`/`Bind`/`Describe`/`Execute`/`Sync`
//! round trip, all with text formats.

use bytes::BytesMut;
use fallible_iterator::FallibleIterator;
use postgres_protocol::IsNull;
use postgres_protocol::authentication::md5_hash;
use postgres_protocol::authentication::sasl::{ChannelBinding, SCRAM_SHA_256, ScramSha256};
use postgres_protocol::message::backend::Message;
use postgres_protocol::message::frontend;
use serde_json::{Map, Value, json};
use service_engine_core::value::{JsValue, Row};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use super::{PgSettings, pg_types};
use crate::drivers::tls;

/// A parameter as node-pg sends it.
#[derive(Debug, Clone, PartialEq)]
pub enum Param {
    Null,
    Text(String),
    /// Buffers are sent in binary format
    Binary(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PgError {
    Db(DatabaseError),
    Io(String),
    Protocol(String),
}

impl From<std::io::Error> for PgError {
    fn from(e: std::io::Error) -> Self {
        PgError::Io(e.to_string())
    }
}

/// pg-protocol's `DatabaseError`: `length`, `name`, then the error fields
/// in its fixed order (absent ones are `undefined`, so JSON omits them).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DatabaseError {
    pub length: u32,
    pub message: String,
    /// field code (`S`, `C`, ...) -> value
    pub fields: Vec<(u8, String)>,
}

const ERROR_FIELDS: [(u8, &str); 16] = [
    (b'S', "severity"),
    (b'C', "code"),
    (b'D', "detail"),
    (b'H', "hint"),
    (b'P', "position"),
    (b'p', "internalPosition"),
    (b'q', "internalQuery"),
    (b'W', "where"),
    (b's', "schema"),
    (b't', "table"),
    (b'c', "column"),
    (b'd', "dataType"),
    (b'n', "constraint"),
    (b'F', "file"),
    (b'L', "line"),
    (b'R', "routine"),
];

impl DatabaseError {
    /// The error object's enumerable properties, as `JSON.stringify` sees them.
    pub fn js_object(&self) -> Value {
        let mut map = Map::new();
        map.insert("length".into(), json!(self.length));
        map.insert("name".into(), json!("error"));
        for (code, name) in ERROR_FIELDS {
            // the last occurrence wins (`fields[type] = value`)
            if let Some((_, value)) = self.fields.iter().rev().find(|(c, _)| *c == code) {
                map.insert(name.into(), json!(value));
            }
        }
        Value::Object(map)
    }
}

/// One statement's result.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PgResult {
    /// `(name, type OID)` per column
    pub fields: Vec<(String, u32)>,
    pub rows: Vec<Vec<Option<Vec<u8>>>>,
    /// `CommandComplete` tag (`SELECT 3`, `UPDATE 1`, ...)
    pub command: String,
}

impl PgResult {
    /// Rows as node-pg builds them: an object per row, values parsed by
    /// type; a repeated column name keeps its first position, last value.
    pub fn rows(&self) -> Vec<Row> {
        self.rows
            .iter()
            .map(|row| {
                let mut out = Row::new();
                for ((name, oid), value) in self.fields.iter().zip(row) {
                    let v = match value {
                        None => JsValue::Null,
                        Some(bytes) => pg_types::parse(*oid, &String::from_utf8_lossy(bytes)),
                    };
                    out.insert(name.clone(), v);
                }
                out
            })
            .collect()
    }

    /// `rowCount`: the last number of the command tag.
    pub fn row_count(&self) -> u64 {
        self.command
            .rsplit(' ')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    }
}

/// The socket: plain TCP, or TLS after an accepted `SSLRequest`.
enum PgStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl PgStream {
    async fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match self {
            PgStream::Plain(s) => s.write_all(bytes).await,
            PgStream::Tls(s) => {
                s.write_all(bytes).await?;
                s.flush().await
            }
        }
    }

    async fn read_buf(&mut self, buf: &mut BytesMut) -> std::io::Result<usize> {
        match self {
            PgStream::Plain(s) => s.read_buf(buf).await,
            PgStream::Tls(s) => s.read_buf(buf).await,
        }
    }
}

/// node-pg's `ssl` handshake: send `SSLRequest`, and on `S` wrap the socket
/// in TLS. The errors are node-pg's.
async fn negotiate_tls(
    mut stream: TcpStream,
    settings: &PgSettings,
    ssl: &service_engine_core::config::SslConfig,
) -> Result<PgStream, PgError> {
    let mut request = BytesMut::new();
    frontend::ssl_request(&mut request);
    stream.write_all(&request).await?;
    let mut answer = [0u8; 1];
    stream.read_exact(&mut answer).await?;
    match answer[0] {
        b'S' => {}
        b'N' => {
            return Err(PgError::Io(
                "The server does not support SSL connections".to_owned(),
            ));
        }
        _ => {
            return Err(PgError::Io(
                "There was an error establishing an SSL connection".to_owned(),
            ));
        }
    }
    let config = tls::client_config(ssl).map_err(PgError::Io)?;
    let name = tls::server_name(&settings.host).map_err(PgError::Io)?;
    let stream = TlsConnector::from(config).connect(name, stream).await?;
    Ok(PgStream::Tls(Box::new(stream)))
}

pub struct PgConn {
    stream: PgStream,
    buf: BytesMut,
}

impl PgConn {
    pub async fn connect(settings: &PgSettings) -> Result<Self, PgError> {
        let tcp = TcpStream::connect((settings.host.as_str(), settings.port)).await?;
        tcp.set_nodelay(true)?;
        let stream = match &settings.ssl {
            None => PgStream::Plain(tcp),
            Some(ssl) => negotiate_tls(tcp, settings, ssl).await?,
        };
        let mut conn = PgConn {
            stream,
            buf: BytesMut::with_capacity(8192),
        };
        let mut out = BytesMut::new();
        frontend::startup_message(
            [
                ("user", settings.user.as_str()),
                ("database", settings.database.as_str()),
                ("client_encoding", "UTF8"),
            ],
            &mut out,
        )?;
        conn.send(&out).await?;
        conn.authenticate(settings).await?;
        Ok(conn)
    }

    async fn send(&mut self, bytes: &[u8]) -> Result<(), PgError> {
        self.stream.write_all(bytes).await?;
        Ok(())
    }

    /// Read one backend message; `length` is its length field.
    async fn read(&mut self) -> Result<(Message, u32), PgError> {
        loop {
            if self.buf.len() >= 5 {
                let length =
                    u32::from_be_bytes([self.buf[1], self.buf[2], self.buf[3], self.buf[4]]);
                if self.buf.len() > length as usize
                    && let Some(message) = Message::parse(&mut self.buf)?
                {
                    return Ok((message, length));
                }
            }
            let n = self.stream.read_buf(&mut self.buf).await?;
            if n == 0 {
                return Err(PgError::Io("Connection terminated unexpectedly".to_owned()));
            }
        }
    }

    async fn authenticate(&mut self, settings: &PgSettings) -> Result<(), PgError> {
        let mut scram: Option<ScramSha256> = None;
        let mut error = None;
        loop {
            let (message, length) = self.read().await?;
            let mut out = BytesMut::new();
            match message {
                Message::AuthenticationOk
                | Message::ParameterStatus(_)
                | Message::BackendKeyData(_) => {}
                Message::AuthenticationCleartextPassword => {
                    frontend::password_message(settings.password.as_bytes(), &mut out)?;
                }
                Message::AuthenticationMd5Password(body) => {
                    let hash = md5_hash(
                        settings.user.as_bytes(),
                        settings.password.as_bytes(),
                        body.salt(),
                    );
                    frontend::password_message(hash.as_bytes(), &mut out)?;
                }
                Message::AuthenticationSasl(body) => {
                    let mut mechanisms = body.mechanisms();
                    let mut supported = false;
                    while let Some(m) = mechanisms.next()? {
                        supported |= m == SCRAM_SHA_256;
                    }
                    if !supported {
                        return Err(PgError::Protocol("SASL: no supported mechanism".to_owned()));
                    }
                    let s = ScramSha256::new(
                        settings.password.as_bytes(),
                        ChannelBinding::unsupported(),
                    );
                    frontend::sasl_initial_response(SCRAM_SHA_256, s.message(), &mut out)?;
                    scram = Some(s);
                }
                Message::AuthenticationSaslContinue(body) => {
                    let s = scram
                        .as_mut()
                        .ok_or_else(|| PgError::Protocol("unexpected SASL continue".into()))?;
                    s.update(body.data())?;
                    frontend::sasl_response(s.message(), &mut out)?;
                }
                Message::AuthenticationSaslFinal(body) => {
                    let s = scram
                        .as_mut()
                        .ok_or_else(|| PgError::Protocol("unexpected SASL final".into()))?;
                    s.finish(body.data())?;
                }
                Message::ErrorResponse(body) => error = Some(database_error(body, length)?),
                Message::ReadyForQuery(_) => {
                    return match error {
                        Some(e) => Err(PgError::Db(e)),
                        None => Ok(()),
                    };
                }
                Message::NoticeResponse(_) => {}
                _ => {
                    return Err(PgError::Protocol(
                        "unexpected message during startup".to_owned(),
                    ));
                }
            }
            if let Some(e) = error.take() {
                return Err(PgError::Db(e));
            }
            if !out.is_empty() {
                self.send(&out).await?;
            }
        }
    }

    /// Collect results until `ReadyForQuery`.
    async fn collect(&mut self) -> Result<Vec<PgResult>, PgError> {
        let mut results = Vec::new();
        let mut current = PgResult::default();
        let mut error = None;
        loop {
            let (message, length) = self.read().await?;
            match message {
                Message::RowDescription(body) => {
                    let mut fields = body.fields();
                    current.fields.clear();
                    while let Some(f) = fields.next()? {
                        current.fields.push((f.name().to_owned(), f.type_oid()));
                    }
                }
                Message::DataRow(body) => {
                    let buffer = body.buffer();
                    let mut ranges = body.ranges();
                    let mut row = Vec::new();
                    while let Some(range) = ranges.next()? {
                        row.push(range.map(|r| buffer[r].to_vec()));
                    }
                    current.rows.push(row);
                }
                Message::CommandComplete(body) => {
                    current.command = body.tag()?.to_owned();
                    results.push(std::mem::take(&mut current));
                }
                Message::EmptyQueryResponse => results.push(std::mem::take(&mut current)),
                Message::ErrorResponse(body) => error = Some(database_error(body, length)?),
                Message::ReadyForQuery(_) => {
                    return match error {
                        Some(e) => Err(PgError::Db(e)),
                        None => Ok(results),
                    };
                }
                _ => {}
            }
        }
    }

    /// The simple query protocol (node-pg without values).
    pub async fn simple_query(&mut self, sql: &str) -> Result<Vec<PgResult>, PgError> {
        let mut out = BytesMut::new();
        frontend::query(sql, &mut out)?;
        self.send(&out).await?;
        self.collect().await
    }

    /// The extended protocol with an unnamed statement, text formats.
    pub async fn extended_query(
        &mut self,
        sql: &str,
        params: Vec<Param>,
    ) -> Result<PgResult, PgError> {
        let mut out = BytesMut::new();
        frontend::parse("", sql, std::iter::empty::<u32>(), &mut out)?;
        let formats: Vec<i16> = params
            .iter()
            .map(|p| i16::from(matches!(p, Param::Binary(_))))
            .collect();
        frontend::bind(
            "",
            "",
            formats,
            params,
            |param, buf| match param {
                Param::Null => Ok::<_, Box<dyn std::error::Error + Send + Sync>>(IsNull::Yes),
                Param::Text(t) => {
                    buf.extend_from_slice(t.as_bytes());
                    Ok(IsNull::No)
                }
                Param::Binary(b) => {
                    buf.extend_from_slice(&b);
                    Ok(IsNull::No)
                }
            },
            std::iter::empty::<i16>(),
            &mut out,
        )
        .map_err(|_| PgError::Protocol("could not encode the parameters".to_owned()))?;
        frontend::describe(b'P', "", &mut out)?;
        frontend::execute("", 0, &mut out)?;
        frontend::sync(&mut out);
        self.send(&out).await?;
        Ok(self.collect().await?.pop().unwrap_or_default())
    }
}

fn database_error(
    body: postgres_protocol::message::backend::ErrorResponseBody,
    length: u32,
) -> Result<DatabaseError, PgError> {
    let mut fields = body.fields();
    let mut out = DatabaseError {
        length,
        ..DatabaseError::default()
    };
    while let Some(field) = fields.next()? {
        let value = String::from_utf8_lossy(field.value_bytes()).into_owned();
        if field.type_() == b'M' {
            out.message = value.clone();
        }
        out.fields.push((field.type_(), value));
    }
    Ok(out)
}
