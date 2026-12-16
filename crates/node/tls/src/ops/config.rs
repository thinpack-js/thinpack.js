use std::sync::{Arc, LazyLock, OnceLock};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::{self, PemObject};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::WebPkiClientVerifier;
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, ServerConfig, SignatureScheme};
use thinpack_ops::JsErrorBox;

use super::tls_error;

static CRYPTO_PROVIDER: LazyLock<Arc<CryptoProvider>> = LazyLock::new(|| {
    #[allow(
        deprecated,
        reason = "thinpack ships the ring backend; rustls deprecates the ring provider only because it lacks post-quantum key exchange"
    )]
    {
        Arc::new(rustls::crypto::ring::default_provider())
    }
});

static NATIVE_ROOTS: LazyLock<Arc<RootCertStore>> = LazyLock::new(|| {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    Arc::new(roots)
});

fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::clone(&CRYPTO_PROVIDER)
}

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

fn parse_certs(pem: &str) -> Result<Vec<CertificateDer<'static>>, JsErrorBox> {
    CertificateDer::pem_slice_iter(pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| tls_error("ERR_TLS_INVALID_CERT", error))
}

fn parse_private_key(pem: &str) -> Result<PrivateKeyDer<'static>, JsErrorBox> {
    PrivateKeyDer::from_pem_slice(pem.as_bytes()).map_err(|error| match error {
        pem::Error::NoItemsFound => tls_error("ERR_TLS_INVALID_KEY", "no private key in key_pem"),
        error => tls_error("ERR_TLS_INVALID_KEY", error),
    })
}

fn parse_root_store(ca_pem: &str) -> Result<Arc<RootCertStore>, JsErrorBox> {
    let mut roots = RootCertStore::empty();
    for certificate in parse_certs(ca_pem)? {
        roots
            .add(certificate)
            .map_err(|error| tls_error("ERR_TLS_INVALID_CERT", error))?;
    }
    Ok(Arc::new(roots))
}

fn parse_alpn(alpn: &str) -> Vec<Vec<u8>> {
    alpn.split(',')
        .filter(|protocol| !protocol.is_empty())
        .map(|protocol| protocol.as_bytes().to_vec())
        .collect()
}

pub(super) fn client_config(
    ca_pem: &str,
    cert_pem: &str,
    key_pem: &str,
    alpn: &str,
    reject_unauthorized: bool,
) -> Result<Arc<ClientConfig>, JsErrorBox> {
    const DEFAULT_CLIENT_ALPN: &str = "http/1.1";
    static DEFAULT_CONFIG: OnceLock<Result<Arc<ClientConfig>, String>> = OnceLock::new();

    if ca_pem.trim().is_empty()
        && cert_pem.trim().is_empty()
        && key_pem.is_empty()
        && alpn == DEFAULT_CLIENT_ALPN
        && reject_unauthorized
    {
        return DEFAULT_CONFIG
            .get_or_init(|| {
                build_client_config("", "", "", DEFAULT_CLIENT_ALPN, true)
                    .map_err(|error| error.to_string())
            })
            .as_ref()
            .map(Arc::clone)
            .map_err(|error| JsErrorBox::new("Error", error.clone()));
    }
    build_client_config(ca_pem, cert_pem, key_pem, alpn, reject_unauthorized)
}

fn build_client_config(
    ca_pem: &str,
    cert_pem: &str,
    key_pem: &str,
    alpn: &str,
    reject_unauthorized: bool,
) -> Result<Arc<ClientConfig>, JsErrorBox> {
    let builder = ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(|error| tls_error("ERR_TLS_CONFIG", error))?;

    let builder = if reject_unauthorized {
        let roots = if ca_pem.trim().is_empty() {
            Arc::clone(&NATIVE_ROOTS)
        } else {
            parse_root_store(ca_pem)?
        };
        builder.with_root_certificates(roots)
    } else {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerification))
    };

    let mut config = if cert_pem.trim().is_empty() {
        builder.with_no_client_auth()
    } else {
        let certificates = parse_certs(cert_pem)?;
        let key = parse_private_key(key_pem)?;
        builder
            .with_client_auth_cert(certificates, key)
            .map_err(|error| tls_error("ERR_TLS_CONFIG", error))?
    };

    config.alpn_protocols = parse_alpn(alpn);
    Ok(Arc::new(config))
}

pub(super) fn server_config(
    cert_pem: &str,
    key_pem: &str,
    ca_pem: &str,
    request_cert: bool,
    alpn: &str,
) -> Result<Arc<ServerConfig>, JsErrorBox> {
    let certificates = parse_certs(cert_pem)?;
    let key = parse_private_key(key_pem)?;

    let provider = crypto_provider();
    let builder = ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|error| tls_error("ERR_TLS_CONFIG", error))?;
    let builder = if request_cert && !ca_pem.trim().is_empty() {
        let roots = parse_root_store(ca_pem)?;
        let verifier = WebPkiClientVerifier::builder_with_provider(roots, provider)
            .build()
            .map_err(|error| tls_error("ERR_TLS_CONFIG", error))?;
        builder.with_client_cert_verifier(verifier)
    } else {
        builder.with_no_client_auth()
    };
    let mut config = builder
        .with_single_cert(certificates, key)
        .map_err(|error| tls_error("ERR_TLS_CONFIG", error))?;
    config.alpn_protocols = parse_alpn(alpn);
    Ok(Arc::new(config))
}
