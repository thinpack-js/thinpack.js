//! X.509 certificate parsing for `tls.TLSSocket#getPeerCertificate` and
//! `tls.getCACertificates`; the implementation lives in `thinpack-node-x509`
//! so the crypto built-in can expose the same certificate fields.

pub(super) use thinpack_node_x509::{CertificateInfo, encode_pem};

use super::tls_error;

pub(super) fn parse_certificate(der: &[u8]) -> Result<CertificateInfo, thinpack_ops::JsErrorBox> {
    thinpack_node_x509::parse_certificate(der)
        .map_err(|error| tls_error("ERR_TLS_INVALID_CERT", error))
}
