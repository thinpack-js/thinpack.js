use std::sync::{Arc, LazyLock, Mutex};

use rustc_hash::FxHashMap;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::pem::{self, PemObject};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::{ParsedCertificate, WebPkiClientVerifier};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, ServerConfig, SignatureScheme};
use thinpack_ops::JsErrorBox;

use super::certificate::encode_pem;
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

static NATIVE_CERTS: LazyLock<Arc<Vec<Vec<u8>>>> = LazyLock::new(|| {
    Arc::new(
        rustls_native_certs::load_native_certs()
            .certs
            .into_iter()
            .map(|certificate| certificate.as_ref().to_vec())
            .collect(),
    )
});

// Adapted from Deno's `parse_extra_ca_certs` in `ext/node/ops/tls.rs`: Node
// appends the certificates named by NODE_EXTRA_CA_CERTS to the default store.
static EXTRA_CERTS: LazyLock<Vec<Vec<u8>>> = LazyLock::new(|| {
    let Ok(path) = std::env::var("NODE_EXTRA_CA_CERTS") else {
        return Vec::new();
    };
    let Ok(contents) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    CertificateDer::pem_slice_iter(contents.as_bytes())
        .filter_map(Result::ok)
        .map(|certificate| certificate.as_ref().to_vec())
        .collect()
});

static NATIVE_ROOTS: LazyLock<Arc<RootCertStore>> = LazyLock::new(|| {
    let mut roots = RootCertStore::empty();
    let certificates = NATIVE_CERTS
        .iter()
        .chain(EXTRA_CERTS.iter())
        .map(|certificate| CertificateDer::from(certificate.clone()));
    roots.add_parsable_certificates(certificates);
    Arc::new(roots)
});

fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::clone(&CRYPTO_PROVIDER)
}

/// PEM list for `tls.getCACertificates(type)`.
///
/// Mirrors Deno's `ext/node/ops/tls.rs::op_node_get_ca_certificates`: `system`
/// and `bundled` use the runtime's native root store (no separate Mozilla
/// bundle is shipped), `extra` reads `NODE_EXTRA_CA_CERTS`, and `default` is the
/// trust store rustls actually uses.
pub(super) fn native_certificates_pem(kind: &str) -> Vec<String> {
    match kind {
        "extra" => EXTRA_CERTS.iter().map(|der| encode_pem(der)).collect(),
        "default" => NATIVE_CERTS
            .iter()
            .chain(EXTRA_CERTS.iter())
            .map(|der| encode_pem(der))
            .collect(),
        _ => NATIVE_CERTS.iter().map(|der| encode_pem(der)).collect(),
    }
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

/// Verifies the certificate chain against the configured roots while leaving
/// the hostname decision to JavaScript's `checkServerIdentity` hook, matching
/// Node's split between OpenSSL chain verification and the JS identity check.
#[derive(Debug)]
struct ChainOnlyVerifier {
    roots: Arc<RootCertStore>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for ChainOnlyVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let parsed = ParsedCertificate::try_from(end_entity)?;
        rustls::client::verify_server_cert_signed_by_trust_anchor(
            &parsed,
            &self.roots,
            intermediates,
            now,
            self.algorithms.all,
        )?;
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
    verify_hostname: bool,
) -> Result<Arc<ClientConfig>, JsErrorBox> {
    const MAX_CACHED_ALPN_CONFIGS: usize = 32;
    static DEFAULT_CONFIGS: LazyLock<Mutex<FxHashMap<String, Arc<ClientConfig>>>> =
        LazyLock::new(|| Mutex::new(FxHashMap::default()));

    if ca_pem.trim().is_empty()
        && cert_pem.trim().is_empty()
        && key_pem.is_empty()
        && reject_unauthorized
        && verify_hostname
    {
        let cached = DEFAULT_CONFIGS
            .lock()
            .expect("tls config cache")
            .get(alpn)
            .cloned();
        if let Some(cached) = cached {
            return Ok(cached);
        }
        let built = build_client_config("", "", "", alpn, true, true)?;
        let mut cache = DEFAULT_CONFIGS.lock().expect("tls config cache");
        if cache.len() < MAX_CACHED_ALPN_CONFIGS {
            cache.insert(alpn.to_owned(), Arc::clone(&built));
        }
        return Ok(built);
    }
    build_client_config(
        ca_pem,
        cert_pem,
        key_pem,
        alpn,
        reject_unauthorized,
        verify_hostname,
    )
}

fn build_client_config(
    ca_pem: &str,
    cert_pem: &str,
    key_pem: &str,
    alpn: &str,
    reject_unauthorized: bool,
    verify_hostname: bool,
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
        if verify_hostname {
            builder.with_root_certificates(roots)
        } else {
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(ChainOnlyVerifier {
                    roots,
                    algorithms: CRYPTO_PROVIDER.signature_verification_algorithms,
                }))
        }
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
