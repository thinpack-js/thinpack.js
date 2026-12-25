//! Lean `tokio-rustls` client connector for native `fetch`.
//!
//! Loads system trust anchors via `rustls-native-certs` plus any PEM
//! certificates referenced by `NODE_EXTRA_CA_CERTS`. Honors
//! `NODE_TLS_REJECT_UNAUTHORIZED=0` when explicitly set in the process
//! environment.

use std::io;
use std::sync::{Arc, LazyLock};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

static CRYPTO_PROVIDER: LazyLock<Arc<CryptoProvider>> = LazyLock::new(|| {
    #[allow(
        deprecated,
        reason = "thinpack ships the ring backend; rustls deprecates the ring provider only because it lacks post-quantum key exchange"
    )]
    {
        Arc::new(rustls::crypto::ring::default_provider())
    }
});

static VERIFIED_CONFIG: LazyLock<Arc<ClientConfig>> = LazyLock::new(|| {
    let mut roots = RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs().certs;
    roots.add_parsable_certificates(native);

    if let Ok(path) = std::env::var("NODE_EXTRA_CA_CERTS")
        && let Ok(contents) = std::fs::read(&path)
    {
        let extra = CertificateDer::pem_slice_iter(&contents).filter_map(Result::ok);
        roots.add_parsable_certificates(extra);
    }

    let mut config = ClientConfig::builder_with_provider(Arc::clone(&CRYPTO_PROVIDER))
        .with_safe_default_protocol_versions()
        .expect("rustls default protocol versions")
        .with_root_certificates(Arc::new(roots))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(config)
});

static INSECURE_CONFIG: LazyLock<Arc<ClientConfig>> = LazyLock::new(|| {
    let mut config = ClientConfig::builder_with_provider(Arc::clone(&CRYPTO_PROVIDER))
        .with_safe_default_protocol_versions()
        .expect("rustls default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoVerification))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(config)
});

#[derive(Debug)]
struct NoVerification;

impl ServerCertVerifier for NoVerification {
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
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        CRYPTO_PROVIDER
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn client_config() -> Arc<ClientConfig> {
    if std::env::var("NODE_TLS_REJECT_UNAUTHORIZED").as_deref() == Ok("0") {
        Arc::clone(&INSECURE_CONFIG)
    } else {
        Arc::clone(&VERIFIED_CONFIG)
    }
}

/// Performs a TLS client handshake over `stream` for `host` (DNS name or IP).
pub(crate) async fn connect(
    stream: TcpStream,
    host: &str,
) -> Result<TlsStream<TcpStream>, TlsError> {
    let bare = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    let server_name = ServerName::try_from(bare.to_owned())
        .map_err(|_| TlsError::new("ERR_TLS_INVALID_HOST", format!("invalid TLS host: {host}")))?;
    let connector = TlsConnector::from(client_config());
    connector
        .connect(server_name, stream)
        .await
        .map_err(classify_handshake_error)
}

#[derive(Debug)]
pub(crate) struct TlsError {
    pub(crate) code: &'static str,
    pub(crate) message: String,
    pub(crate) io_error: Option<io::Error>,
}

impl TlsError {
    const fn new(code: &'static str, message: String) -> Self {
        Self {
            code,
            message,
            io_error: None,
        }
    }
}

fn classify_handshake_error(error: io::Error) -> TlsError {
    if error.raw_os_error().is_some() {
        let message = error.to_string();
        return TlsError {
            code: "EIO",
            message,
            io_error: Some(error),
        };
    }
    let code = error
        .get_ref()
        .and_then(|source| source.downcast_ref::<rustls::Error>())
        .map_or("ERR_TLS_HANDSHAKE_FAILURE", rustls_error_code);
    TlsError::new(code, error.to_string())
}

const fn rustls_error_code(error: &rustls::Error) -> &'static str {
    match error {
        rustls::Error::InvalidCertificate(cert) => match cert {
            rustls::CertificateError::NotValidForName
            | rustls::CertificateError::NotValidForNameContext { .. } => {
                "ERR_TLS_CERT_ALTNAME_INVALID"
            }
            rustls::CertificateError::UnknownIssuer => "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
            rustls::CertificateError::Expired | rustls::CertificateError::ExpiredContext { .. } => {
                "CERT_HAS_EXPIRED"
            }
            rustls::CertificateError::NotValidYet
            | rustls::CertificateError::NotValidYetContext { .. } => "CERT_NOT_YET_VALID",
            rustls::CertificateError::Revoked => "CERT_REVOKED",
            _ => "ERR_TLS_HANDSHAKE_FAILURE",
        },
        _ => "ERR_TLS_HANDSHAKE_FAILURE",
    }
}
