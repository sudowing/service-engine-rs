//! rustls client configuration for the drivers that do their own TLS (the
//! Postgres driver), built from a knex-style [`SslConfig`] the way Node's
//! `tls.connect` reads node-pg's `ssl` option.
//!
//! The crypto provider is always ring, passed explicitly. With the `mssql`
//! feature, tiberius also enables rustls' aws-lc-rs provider, and rustls then
//! refuses to pick a process default on its own ([`install_default_provider`]).

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{WebPkiSupportedAlgorithms, ring};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use service_engine_core::config::SslConfig;

/// Install ring as rustls' process-wide default provider, unless the
/// application already installed one. Libraries that call
/// `ClientConfig::builder()` (tiberius) panic without a default when both
/// ring and aws-lc-rs are compiled in.
pub fn install_default_provider() {
    let _ = ring::default_provider().install_default();
}

/// The rustls client config for `ssl`. Errors are messages for a
/// `DriverError` (e.g. a `ca` with no certificate in it).
pub fn client_config(ssl: &SslConfig) -> Result<Arc<ClientConfig>, String> {
    let provider = Arc::new(ring::default_provider());
    let builder = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    let config = if ssl.reject_unauthorized {
        let mut roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        if let Some(pem) = &ssl.ca {
            let certs = parse_pem(pem)?;
            let (added, _ignored) = roots.add_parsable_certificates(certs);
            if added == 0 {
                return Err("ssl.ca: no usable CA certificate".to_owned());
            }
        }
        builder.with_root_certificates(roots).with_no_client_auth()
    } else {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyCertificate {
                algorithms: provider.signature_verification_algorithms,
            }))
            .with_no_client_auth()
    };
    Ok(Arc::new(config))
}

/// The TLS server name for `host`: a DNS name or an IP address.
pub fn server_name(host: &str) -> Result<ServerName<'static>, String> {
    ServerName::try_from(host.to_owned())
        .map_err(|e| format!("invalid TLS server name {host:?}: {e}"))
}

fn parse_pem(pem: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let certs = CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("ssl.ca: {e}"))?;
    if certs.is_empty() {
        return Err("ssl.ca: no PEM certificate found".to_owned());
    }
    Ok(certs)
}

/// `rejectUnauthorized: false`: any certificate is accepted, but the
/// handshake signatures are still checked, so the session is encrypted to
/// whoever holds the presented certificate's key.
#[derive(Debug)]
struct AcceptAnyCertificate {
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for AcceptAnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_verifying_and_non_verifying_configs() {
        assert!(client_config(&SslConfig::default()).is_ok());
        assert!(client_config(&SslConfig::no_verify()).is_ok());
    }

    #[test]
    fn rejects_a_ca_without_certificates() {
        let err = client_config(&SslConfig::default().with_ca("not a certificate")).unwrap_err();
        assert_eq!(err, "ssl.ca: no PEM certificate found");
    }

    #[test]
    fn server_names_accept_hosts_and_addresses() {
        assert!(server_name("db.example.com").is_ok());
        assert!(server_name("127.0.0.1").is_ok());
        assert!(server_name("::1").is_ok());
        assert!(server_name("bad host").is_err());
    }
}
