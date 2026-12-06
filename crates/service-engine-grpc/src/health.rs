//! `grpc.health.v1.Health` (`grpcHealthService` in `src/health.ts`, P2):
//! `Check` and `Watch`, backed by the readiness check. `ready` and
//! `degraded` answer `SERVING`, `not_ready` `NOT_SERVING`. The known names
//! are `""` (the whole server) and `service.<AppShortName>`; any other name
//! answers `NOT_FOUND` (`Watch` streams `SERVICE_UNKNOWN`), per
//! <https://github.com/grpc/grpc/blob/master/doc/health-checking.md>.
//!
//! The two messages are declared in Rust; no `.proto` file is involved.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use prost::Message as _;
use service_engine_core::health::{ReadinessCheck, ReadinessStatus};

/// `/grpc.health.v1.Health/Check`
pub const CHECK_PATH: &str = "/grpc.health.v1.Health/Check";
/// `/grpc.health.v1.Health/Watch`
pub const WATCH_PATH: &str = "/grpc.health.v1.Health/Watch";

/// `grpc.health.v1.HealthCheckRequest`
#[derive(Clone, PartialEq, prost::Message)]
pub struct HealthCheckRequest {
    /// the service name (`""`: the whole server)
    #[prost(string, tag = "1")]
    pub service: String,
}

/// `grpc.health.v1.HealthCheckResponse`
#[derive(Clone, PartialEq, prost::Message)]
pub struct HealthCheckResponse {
    /// a [`ServingStatus`]
    #[prost(enumeration = "ServingStatus", tag = "1")]
    pub status: i32,
}

/// `grpc.health.v1.HealthCheckResponse.ServingStatus`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
#[repr(i32)]
pub enum ServingStatus {
    Unknown = 0,
    Serving = 1,
    NotServing = 2,
    ServiceUnknown = 3,
}

/// The readiness status the health service reports.
pub type StatusProbe =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ReadinessStatus> + Send>> + Send + Sync + 'static>;

/// A [`StatusProbe`] over a readiness check.
pub fn probe(check: ReadinessCheck) -> StatusProbe {
    Arc::new(move || {
        let check = check.clone();
        Box::pin(async move { check.check().await.status })
    })
}

/// The `grpc.health.v1.Health` implementation.
#[derive(Clone)]
pub struct HealthService {
    probe: StatusProbe,
    names: Vec<String>,
    watch_interval: Duration,
}

impl std::fmt::Debug for HealthService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HealthService")
            .field("names", &self.names)
            .field("watch_interval", &self.watch_interval)
            .finish()
    }
}

impl HealthService {
    /// `grpcHealthService(check, serviceNames, watchIntervalMs = 1000)`
    pub fn new(probe: StatusProbe, names: Vec<String>, watch_interval: Duration) -> Self {
        Self {
            probe,
            names,
            watch_interval,
        }
    }

    /// The status of a service name.
    pub async fn serving_status(&self, name: &str) -> ServingStatus {
        if !self.names.iter().any(|n| n == name) {
            return ServingStatus::ServiceUnknown;
        }
        match (self.probe)().await {
            ReadinessStatus::NotReady => ServingStatus::NotServing,
            _ => ServingStatus::Serving,
        }
    }

    /// `Check`: the status, or `NOT_FOUND` for an unknown name.
    pub async fn check(&self, request: Bytes) -> Result<Bytes, tonic::Status> {
        let request = decode(request)?;
        match self.serving_status(&request.service).await {
            ServingStatus::ServiceUnknown => Err(tonic::Status::not_found(format!(
                "unknown service: {}",
                request.service
            ))),
            status => Ok(encode(status)),
        }
    }

    /// `Watch`: the status now, then every `watch_interval` when it
    /// changed, until the client goes away.
    pub fn watch(
        &self,
        request: Bytes,
    ) -> Result<tokio::sync::mpsc::Receiver<Result<Bytes, tonic::Status>>, tonic::Status> {
        let name = decode(request)?.service;
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let this = self.clone();
        tokio::spawn(async move {
            let mut last = None;
            loop {
                let status = this.serving_status(&name).await;
                if last != Some(status) {
                    last = Some(status);
                    if tx.send(Ok(encode(status))).await.is_err() {
                        return;
                    }
                }
                tokio::select! {
                    () = tokio::time::sleep(this.watch_interval) => {}
                    () = tx.closed() => return,
                }
            }
        });
        Ok(rx)
    }
}

fn decode(request: Bytes) -> Result<HealthCheckRequest, tonic::Status> {
    HealthCheckRequest::decode(request)
        .map_err(|_| tonic::Status::internal("Error deserializing request"))
}

fn encode(status: ServingStatus) -> Bytes {
    Bytes::from(
        HealthCheckResponse {
            status: status as i32,
        }
        .encode_to_vec(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn fixed(status: ReadinessStatus) -> StatusProbe {
        Arc::new(move || Box::pin(async move { status }))
    }

    fn request(service: &str) -> Bytes {
        Bytes::from(
            HealthCheckRequest {
                service: service.to_owned(),
            }
            .encode_to_vec(),
        )
    }

    fn status_of(bytes: &Bytes) -> ServingStatus {
        let status = HealthCheckResponse::decode(bytes.clone()).unwrap().status;
        ServingStatus::try_from(status).unwrap()
    }

    #[tokio::test]
    async fn maps_ready_and_degraded_to_serving_and_not_ready_to_not_serving() {
        for (status, expected) in [
            (ReadinessStatus::Ready, ServingStatus::Serving),
            (ReadinessStatus::Degraded, ServingStatus::Serving),
            (ReadinessStatus::NotReady, ServingStatus::NotServing),
        ] {
            let health = HealthService::new(fixed(status), vec![String::new()], Duration::ZERO);
            assert_eq!(
                status_of(&health.check(request("")).await.unwrap()),
                expected
            );
        }
    }

    #[tokio::test]
    async fn answers_not_found_for_an_unknown_service() {
        let health = HealthService::new(
            fixed(ReadinessStatus::Ready),
            vec![String::new()],
            Duration::ZERO,
        );
        let err = health.check(request("nope")).await.unwrap_err();
        assert_eq!(err.code(), tonic::Code::NotFound);
        assert_eq!(err.message(), "unknown service: nope");
    }

    #[tokio::test]
    async fn streams_status_changes_on_watch_until_cancelled() {
        let status = Arc::new(Mutex::new(ReadinessStatus::Ready));
        let current = Arc::clone(&status);
        let probe: StatusProbe = Arc::new(move || {
            let s = *current.lock().unwrap();
            Box::pin(async move { s })
        });
        let health = HealthService::new(
            probe,
            vec![String::new(), "service.App".to_owned()],
            Duration::from_millis(5),
        );
        let mut rx = health.watch(request("service.App")).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        *status.lock().unwrap() = ReadinessStatus::NotReady;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let mut writes = Vec::new();
        while let Ok(item) = rx.try_recv() {
            writes.push(status_of(&item.unwrap()));
        }
        assert_eq!(writes, [ServingStatus::Serving, ServingStatus::NotServing]);
        // cancelled: the watcher stops
        drop(rx);
        *status.lock().unwrap() = ReadinessStatus::Ready;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    #[tokio::test]
    async fn streams_service_unknown_on_watch_for_an_unknown_service() {
        let health = HealthService::new(
            fixed(ReadinessStatus::Ready),
            vec![String::new()],
            Duration::from_millis(5),
        );
        let mut rx = health.watch(request("nope")).unwrap();
        tokio::time::sleep(Duration::from_millis(15)).await;
        let mut writes = Vec::new();
        while let Ok(item) = rx.try_recv() {
            writes.push(status_of(&item.unwrap()));
        }
        assert_eq!(writes, [ServingStatus::ServiceUnknown]);
    }
}
