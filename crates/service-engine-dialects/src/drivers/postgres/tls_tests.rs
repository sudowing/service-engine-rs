//! node-pg's `ssl` handshake against an in-process server: `SSLRequest`,
//! then a real TLS handshake with a generated certificate, then a minimal
//! startup (`AuthenticationOk`, `ReadyForQuery`). No database needed.

use std::sync::Arc;

use rcgen::{CertifiedKey, generate_simple_self_signed};
use rustls::ServerConfig;
use rustls::crypto::ring;
use rustls_pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use service_engine_core::config::SslConfig;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

use super::PgSettings;
use super::wire::{PgConn, PgError};

/// `SSLRequest`: length 8, code 80877103.
const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f];

struct TestCert {
    pem: String,
    server: Arc<ServerConfig>,
}

fn test_cert() -> TestCert {
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(signing_key.serialize_der()));
    let server = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key)
        .unwrap();
    TestCert {
        pem: cert.pem(),
        server: Arc::new(server),
    }
}

/// Serve one connection: answer the `SSLRequest` with `answer`; on `S`,
/// accept TLS and complete a trust-auth startup.
async fn fake_server(answer: u8, server: Arc<ServerConfig>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 8];
        socket.read_exact(&mut request).await.unwrap();
        assert_eq!(request, SSL_REQUEST);
        socket.write_all(&[answer]).await.unwrap();
        if answer != b'S' {
            return;
        }
        let Ok(mut tls) = TlsAcceptor::from(server).accept(socket).await else {
            return; // the client rejected the certificate
        };
        let mut length = [0u8; 4];
        tls.read_exact(&mut length).await.unwrap();
        let mut startup = vec![0u8; u32::from_be_bytes(length) as usize - 4];
        tls.read_exact(&mut startup).await.unwrap();
        assert!(
            startup.windows(4).any(|w| w == b"user"),
            "startup message over TLS"
        );
        // AuthenticationOk, ReadyForQuery (idle)
        tls.write_all(&[b'R', 0, 0, 0, 8, 0, 0, 0, 0, b'Z', 0, 0, 0, 5, b'I'])
            .await
            .unwrap();
        tls.flush().await.unwrap();
        let _ = tls.read(&mut [0u8; 1]).await;
    });
    port
}

fn settings(host: &str, port: u16, ssl: SslConfig) -> PgSettings {
    PgSettings {
        host: host.to_owned(),
        port,
        user: "postgres".to_owned(),
        password: String::new(),
        database: "postgres".to_owned(),
        ssl: Some(ssl),
    }
}

fn io_message(result: Result<PgConn, PgError>) -> String {
    match result {
        Err(PgError::Io(message)) => message,
        Err(other) => panic!("expected an I/O error, got {other:?}"),
        Ok(_) => panic!("expected the connection to fail"),
    }
}

#[tokio::test]
async fn connects_over_tls_when_the_ca_is_trusted() {
    let cert = test_cert();
    let port = fake_server(b'S', cert.server.clone()).await;
    let ssl = SslConfig::default().with_ca(cert.pem);
    PgConn::connect(&settings("localhost", port, ssl))
        .await
        .expect("TLS connection with the test CA");
}

#[tokio::test]
async fn rejects_an_unknown_certificate_by_default() {
    let cert = test_cert();
    let port = fake_server(b'S', cert.server).await;
    let message =
        io_message(PgConn::connect(&settings("localhost", port, SslConfig::default())).await);
    assert!(message.contains("invalid peer certificate"), "{message}");
}

#[tokio::test]
async fn rejects_a_certificate_for_another_host() {
    let cert = test_cert();
    let port = fake_server(b'S', cert.server.clone()).await;
    // the certificate names `localhost`, not 127.0.0.1
    let ssl = SslConfig::default().with_ca(cert.pem);
    let message = io_message(PgConn::connect(&settings("127.0.0.1", port, ssl)).await);
    assert!(message.contains("invalid peer certificate"), "{message}");
}

#[tokio::test]
async fn reject_unauthorized_false_accepts_any_certificate() {
    let cert = test_cert();
    let port = fake_server(b'S', cert.server).await;
    PgConn::connect(&settings("127.0.0.1", port, SslConfig::no_verify()))
        .await
        .expect("TLS connection without verification");
}

#[tokio::test]
async fn a_server_without_ssl_fails_like_node_pg() {
    let cert = test_cert();
    let port = fake_server(b'N', cert.server).await;
    let message =
        io_message(PgConn::connect(&settings("localhost", port, SslConfig::default())).await);
    assert_eq!(message, "The server does not support SSL connections");
}
