//! `X509Certificate` parsing, checking and signature verification ops.

use ring::signature;
use thinpack_node_x509::{
    CertificateInfo, CheckFlags, CheckIpResult, check_email, check_host, check_ip, check_issued,
    parse_certificate_input, signature_parts,
};
use thinpack_ops::{JsErrorBox, op2};

fn certificate_error(error: impl std::fmt::Display) -> JsErrorBox {
    JsErrorBox::coded("ERR_CRYPTO_INVALID_KEY", error)
}

fn parse_error(error: thinpack_node_x509::Error) -> JsErrorBox {
    let code = if error.is_pem() {
        "ERR_OSSL_ASN1_WRONG_TAG"
    } else {
        "ERR_OSSL_PEM_NO_START_LINE"
    };
    JsErrorBox::coded(code, error)
}

#[op2]
#[serde]
pub(super) fn op_crypto_x509_certificate(
    #[buffer] input: &[u8],
) -> Result<CertificateInfo, JsErrorBox> {
    parse_certificate_input(input).map_err(parse_error)
}

#[op2]
#[serde]
pub(super) fn op_crypto_x509_check_host(
    #[buffer] der: &[u8],
    #[string] name: &str,
    #[serde] flags: CheckFlags,
) -> Result<Option<String>, JsErrorBox> {
    check_host(der, name, flags).map_err(certificate_error)
}

#[op2]
pub(super) fn op_crypto_x509_check_email(
    #[buffer] der: &[u8],
    #[string] email: &str,
    #[serde] flags: CheckFlags,
) -> Result<bool, JsErrorBox> {
    check_email(der, email, flags).map_err(certificate_error)
}

#[op2]
pub(super) fn op_crypto_x509_check_ip(
    #[buffer] der: &[u8],
    #[string] ip: &str,
) -> Result<u8, JsErrorBox> {
    match check_ip(der, ip).map_err(certificate_error)? {
        CheckIpResult::Match => Ok(1),
        CheckIpResult::NoMatch => Ok(0),
        CheckIpResult::InvalidName => Ok(2),
    }
}

#[op2]
pub(super) fn op_crypto_x509_check_issued(
    #[buffer] der: &[u8],
    #[buffer] other_der: &[u8],
) -> Result<bool, JsErrorBox> {
    check_issued(der, other_der).map_err(certificate_error)
}

use der::asn1::ObjectIdentifier;

const OID_SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.14.3.2.26");
const OID_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1");
const OID_SHA384: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.2");
const OID_SHA512: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.3");

const OID_RSA_ENCRYPTION: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1");
const OID_RSASSA_PSS: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.10");
const OID_EC_PUBLIC_KEY: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
const OID_ED25519: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.112");

const OID_P256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7");
const OID_P384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.34");
const OID_P521: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.35");

const fn digest_oid_name(oid: &ObjectIdentifier) -> Option<&'static str> {
    match *oid {
        OID_SHA1 => Some("sha1"),
        OID_SHA256 => Some("sha256"),
        OID_SHA384 => Some("sha384"),
        OID_SHA512 => Some("sha512"),
        _ => None,
    }
}

fn pss_algorithm(
    parameters: Option<&[u8]>,
) -> Option<&'static dyn signature::VerificationAlgorithm> {
    let hash = match parameters {
        None | Some([]) => "sha1",
        Some(parameters) => {
            let params = pkcs1::RsaPssParamsOwned::try_from(parameters).ok()?;
            digest_oid_name(&params.hash.oid)?
        }
    };
    match hash {
        "sha256" => Some(&signature::RSA_PSS_2048_8192_SHA256),
        "sha384" => Some(&signature::RSA_PSS_2048_8192_SHA384),
        "sha512" => Some(&signature::RSA_PSS_2048_8192_SHA512),
        _ => None,
    }
}

fn rsa_algorithm(
    signature_oid: &str,
    parameters: Option<&[u8]>,
) -> Option<&'static dyn signature::VerificationAlgorithm> {
    match signature_oid {
        "1.2.840.113549.1.1.5" => Some(&signature::RSA_PKCS1_1024_8192_SHA1_FOR_LEGACY_USE_ONLY),
        "1.2.840.113549.1.1.11" => Some(&signature::RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY),
        "1.2.840.113549.1.1.12" => Some(&signature::RSA_PKCS1_2048_8192_SHA384),
        "1.2.840.113549.1.1.13" => Some(&signature::RSA_PKCS1_1024_8192_SHA512_FOR_LEGACY_USE_ONLY),
        "1.2.840.113549.1.1.10" => pss_algorithm(parameters),
        _ => None,
    }
}

fn ecdsa_digest_algorithm(signature_oid: &str) -> Option<&'static ring::digest::Algorithm> {
    match signature_oid {
        "1.2.840.10045.4.1" => Some(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY),
        "1.2.840.10045.4.3.2" => Some(&ring::digest::SHA256),
        "1.2.840.10045.4.3.3" => Some(&ring::digest::SHA384),
        "1.2.840.10045.4.3.4" => Some(&ring::digest::SHA512),
        _ => None,
    }
}

fn ecdsa_algorithm(
    signature_oid: &str,
    curve_oid: &ObjectIdentifier,
) -> Option<&'static dyn signature::VerificationAlgorithm> {
    match (*curve_oid, signature_oid) {
        (OID_P256, "1.2.840.10045.4.3.2") => Some(&signature::ECDSA_P256_SHA256_ASN1),
        (OID_P256, "1.2.840.10045.4.3.3") => Some(&signature::ECDSA_P256_SHA384_ASN1),
        (OID_P384, "1.2.840.10045.4.3.2") => Some(&signature::ECDSA_P384_SHA256_ASN1),
        (OID_P384, "1.2.840.10045.4.3.3") => Some(&signature::ECDSA_P384_SHA384_ASN1),
        _ => None,
    }
}

fn verify_p521(key_bytes: &[u8], signature_oid: &str, tbs_der: &[u8], signature: &[u8]) -> bool {
    use p521::ecdsa::signature::hazmat::PrehashVerifier as _;

    let Ok(key) = p521::ecdsa::VerifyingKey::from_sec1_bytes(key_bytes) else {
        return false;
    };
    let Ok(signature) = p521::ecdsa::DerSignature::from_bytes(signature) else {
        return false;
    };
    let Some(digest) = ecdsa_digest_algorithm(signature_oid) else {
        return false;
    };
    let prehash = ring::digest::digest(digest, tbs_der);
    key.verify_prehash(prehash.as_ref(), &signature).is_ok()
}

fn verify_signature(der: &[u8], public_key_spki: &[u8]) -> Result<bool, JsErrorBox> {
    let parts = signature_parts(der).map_err(certificate_error)?;
    let Ok(spki) = spki::SubjectPublicKeyInfoRef::try_from(public_key_spki) else {
        return Ok(false);
    };
    let key_bytes = spki.subject_public_key.raw_bytes();
    let algorithm: Option<&'static dyn signature::VerificationAlgorithm> = match spki.algorithm.oid
    {
        OID_RSA_ENCRYPTION | OID_RSASSA_PSS => rsa_algorithm(
            &parts.signature_algorithm_oid,
            parts.signature_algorithm_parameters.as_deref(),
        ),
        OID_EC_PUBLIC_KEY => {
            let Some(parameters) = &spki.algorithm.parameters else {
                return Ok(false);
            };
            let Ok(curve) = parameters.decode_as::<ObjectIdentifier>() else {
                return Ok(false);
            };
            if curve == OID_P521 {
                return Ok(verify_p521(
                    key_bytes,
                    &parts.signature_algorithm_oid,
                    &parts.tbs_der,
                    &parts.signature,
                ));
            }
            ecdsa_algorithm(&parts.signature_algorithm_oid, &curve)
        }
        OID_ED25519 => {
            (parts.signature_algorithm_oid == "1.3.101.112").then_some(&signature::ED25519)
        }
        _ => None,
    };
    let Some(algorithm) = algorithm else {
        return Ok(false);
    };
    Ok(signature::UnparsedPublicKey::new(algorithm, key_bytes)
        .verify(&parts.tbs_der, &parts.signature)
        .is_ok())
}

#[op2]
pub(super) fn op_crypto_x509_verify(
    #[buffer] der: &[u8],
    #[buffer] public_key_spki: &[u8],
) -> Result<bool, JsErrorBox> {
    verify_signature(der, public_key_spki)
}
