//! A small closed-loop gRPC load generator for `parity/tools/bench.sh`
//! (oha speaks HTTP only). It loads the target's published proto, sends one unary
//! request over and over from `concurrency` workers sharing one HTTP/2
//! channel, and prints throughput and latency percentiles as JSON.
//!
//! ```sh
//! curl -s localhost:18080/proto > /tmp/service.proto
//! cargo run --release --example grpc_load -- 127.0.0.1:15051 /tmp/service.proto \
//!     SearchPublicUsers '{"context":{"orderBy":"id"}}' 50 10
//! ```

use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use service_engine::JsValue;
use service_engine_grpc::RawCodec;
use service_engine_grpc::structs::encode_object;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [addr, proto_file, method, request, concurrency, seconds] = args.as_slice() else {
        eprintln!(
            "usage: grpc_load <host:port> <proto file> <method> <request json> <concurrency> <seconds>"
        );
        std::process::exit(2);
    };
    let proto = std::fs::read_to_string(proto_file)?;
    let service_name = proto
        .split("service ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .ok_or("no service in the proto")?
        .to_owned();
    let pool = service_engine_grpc::service::compile(&proto)?;
    let service = pool
        .get_service_by_name(&format!("service.{service_name}"))
        .ok_or("service not in the proto")?;
    let input = service
        .methods()
        .find(|m| m.name() == method)
        .ok_or("method not in the proto")?
        .input();
    let request: serde_json::Value = serde_json::from_str(request)?;
    let body = Bytes::from(encode_object(&input, &JsValue::from(request))?);
    let path = http::uri::PathAndQuery::try_from(format!("/service.{service_name}/{method}"))?;
    let channel = tonic::transport::Channel::from_shared(format!("http://{addr}"))?
        .connect()
        .await?;
    let concurrency: usize = concurrency.parse()?;
    let duration = Duration::from_secs(seconds.parse()?);

    // a short warm-up, not measured
    let warm_until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < warm_until {
        let mut grpc = tonic::client::Grpc::new(channel.clone());
        grpc.ready().await?;
        let _ = grpc
            .unary(tonic::Request::new(body.clone()), path.clone(), RawCodec)
            .await;
    }

    let deadline = Instant::now() + duration;
    let errors = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let started = Instant::now();
    let mut workers = Vec::new();
    for _ in 0..concurrency {
        let channel = channel.clone();
        let body = body.clone();
        let path = path.clone();
        let errors = Arc::clone(&errors);
        workers.push(tokio::spawn(async move {
            let mut latencies = Vec::new();
            while Instant::now() < deadline {
                let mut grpc = tonic::client::Grpc::new(channel.clone());
                if grpc.ready().await.is_err() {
                    errors.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    continue;
                }
                let t = Instant::now();
                match grpc
                    .unary(tonic::Request::new(body.clone()), path.clone(), RawCodec)
                    .await
                {
                    Ok(_) => latencies.push(t.elapsed()),
                    Err(_) => {
                        errors.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
            latencies
        }));
    }
    let mut latencies = Vec::new();
    for worker in workers {
        latencies.extend(worker.await?);
    }
    let elapsed = started.elapsed().as_secs_f64();
    latencies.sort();
    let pct = |p: f64| {
        latencies
            .get(((latencies.len() as f64 * p) as usize).min(latencies.len().saturating_sub(1)))
            .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
    };
    println!(
        "{}",
        serde_json::json!({
            "requests": latencies.len(),
            "errors": errors.load(std::sync::atomic::Ordering::Relaxed),
            "rps": latencies.len() as f64 / elapsed,
            "p50_ms": pct(0.50),
            "p90_ms": pct(0.90),
            "p99_ms": pct(0.99),
        })
    );
    Ok(())
}
