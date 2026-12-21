//! X.509 legacy-object conversion for `tls.TLSSocket#getPeerCertificate`.
//!
//! Adapted from Deno's `ext/node_crypto/x509.rs` (`Certificate::to_object`,
//! `extract_subject_or_issuer`, `extract_key_info`, `get_subject_alt_name`,
//! `get_info_access_object`) and Node.js'
//! `lib/internal/tls/common.js::translatePeerCertificate` (MIT). The ASN.1
//! decoding uses the `x509-cert` crate already present in the crypto built-in.

use std::fmt::Write as _;

use base64ct::{Base64, Encoding as _};
use der::Decode as _;
use der::Encode as _;
use der::asn1::Uint;
use der::{Sequence, Tag, Tagged as _};
use thinpack_ops::JsBuffer;
use thinpack_ops::serde::{Serialize, Serializer};
use x509_cert::Certificate;
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{
    AuthorityInfoAccessSyntax, BasicConstraints, ExtendedKeyUsage, SubjectAltName,
};
use x509_cert::time::Time;

use super::tls_error;

/// A certificate field value that serializes as a string when there is one
/// value and as an array when there are multiple, matching Node/Deno's legacy
/// subject/issuer object (`StringOrArray` in Deno's x509.rs).
#[derive(Default, Debug, PartialEq, Eq)]
struct StringOrArray(Vec<String>);

impl StringOrArray {
    const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn push(&mut self, value: String) {
        self.0.push(value);
    }
}

impl Serialize for StringOrArray {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if self.0.len() == 1 {
            serializer.serialize_str(&self.0[0])
        } else {
            self.0.serialize(serializer)
        }
    }
}

#[derive(Default, Debug, Serialize)]
#[serde(crate = "thinpack_ops::serde")]
struct SubjectOrIssuer {
    #[serde(rename = "C", skip_serializing_if = "StringOrArray::is_empty")]
    c: StringOrArray,
    #[serde(rename = "ST", skip_serializing_if = "StringOrArray::is_empty")]
    st: StringOrArray,
    #[serde(rename = "L", skip_serializing_if = "StringOrArray::is_empty")]
    l: StringOrArray,
    #[serde(rename = "O", skip_serializing_if = "StringOrArray::is_empty")]
    o: StringOrArray,
    #[serde(rename = "OU", skip_serializing_if = "StringOrArray::is_empty")]
    ou: StringOrArray,
    #[serde(rename = "CN", skip_serializing_if = "StringOrArray::is_empty")]
    cn: StringOrArray,
    #[serde(
        rename = "emailAddress",
        skip_serializing_if = "StringOrArray::is_empty"
    )]
    email_address: StringOrArray,
}

#[derive(Debug, Serialize)]
#[serde(crate = "thinpack_ops::serde")]
pub(super) struct CertificateInfo {
    ca: bool,
    raw: JsBuffer,
    subject: SubjectOrIssuer,
    issuer: SubjectOrIssuer,
    valid_from: String,
    valid_to: String,
    #[serde(rename = "serialNumber")]
    serial_number: String,
    fingerprint: String,
    fingerprint256: String,
    fingerprint512: String,
    subjectaltname: Option<String>,
    #[serde(rename = "infoAccess", skip_serializing_if = "Option::is_none")]
    info_access: Option<Vec<(String, Vec<String>)>>,
    #[serde(rename = "ext_key_usage", skip_serializing_if = "Vec::is_empty")]
    ext_key_usage: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bits: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exponent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    modulus: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pubkey: Option<JsBuffer>,
    #[serde(rename = "asn1Curve", skip_serializing_if = "Option::is_none")]
    asn1_curve: Option<String>,
    #[serde(rename = "nistCurve", skip_serializing_if = "Option::is_none")]
    nist_curve: Option<String>,
}

#[derive(Sequence)]
struct RsaPublicKey {
    modulus: Uint,
    public_exponent: Uint,
}

// Deno uses 72-character PEM lines to match Node.js (`cert_der_to_pem` in
// `ext/node/ops/tls.rs`).
pub(super) fn encode_pem(der: &[u8]) -> String {
    let encoded = Base64::encode_string(der);
    let mut output = String::with_capacity(encoded.len() + encoded.len() / 72 + 64);
    output.push_str("-----BEGIN CERTIFICATE-----\n");
    for line in encoded.as_bytes().chunks(72) {
        output.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        output.push('\n');
    }
    output.push_str("-----END CERTIFICATE-----");
    output
}

fn fingerprint<D: sha2::Digest + Default>(der: &[u8]) -> String {
    let mut digest = D::default();
    sha2::Digest::update(&mut digest, der);
    let bytes = digest.finalize();
    let mut output = String::with_capacity(bytes.len() * 3);
    for (index, byte) in bytes.iter().enumerate() {
        if index != 0 {
            output.push(':');
        }
        let _ = write!(output, "{byte:02X}");
    }
    output
}

fn format_hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(output, "{byte:02X}");
    }
    output
}

// Adapted from `attribute_value_to_string` in Deno's x509.rs: string ASN.1
// types decode as UTF-8, anything else is hex-encoded like OpenSSL's legacy
// output.
fn attribute_value_to_string(value: &der::asn1::Any) -> Option<String> {
    match value.tag() {
        Tag::NumericString
        | Tag::BmpString
        | Tag::VisibleString
        | Tag::PrintableString
        | Tag::GeneralString
        | Tag::TeletexString
        | Tag::VideotexString
        | Tag::Utf8String
        | Tag::Ia5String => std::str::from_utf8(value.value()).ok().map(str::to_owned),
        _ => Some(format_hex(value.value())),
    }
}

// Adapted from Deno `x509.rs::extract_subject_or_issuer`: Node's legacy
// object carries OpenSSL's short names for these attributes only.
fn extract_subject_or_issuer(name: &x509_cert::name::Name) -> SubjectOrIssuer {
    let mut result = SubjectOrIssuer::default();
    for rdn in name.iter_rdn() {
        for attribute in rdn.iter() {
            let Some(value) = attribute_value_to_string(&attribute.value) else {
                continue;
            };
            match attribute.oid.to_string().as_str() {
                "2.5.4.6" => result.c.push(value),
                "2.5.4.8" => result.st.push(value),
                "2.5.4.7" => result.l.push(value),
                "2.5.4.10" => result.o.push(value),
                "2.5.4.11" => result.ou.push(value),
                "2.5.4.3" => result.cn.push(value),
                "1.2.840.113549.1.9.1" => result.email_address.push(value),
                _ => {}
            }
        }
    }
    result
}

fn format_time(time: &Time) -> String {
    // Node exposes OpenSSL's human-readable GMT timestamp:
    // "%b %e %H:%M:%S %Y GMT".
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let date = time.to_date_time();
    let month = usize::from(date.month())
        .checked_sub(1)
        .and_then(|index| MONTHS.get(index))
        .copied()
        .unwrap_or("Jan");
    format!(
        "{month} {:2} {:02}:{:02}:{:02} {} GMT",
        date.day(),
        date.hour(),
        date.minutes(),
        date.seconds(),
        date.year()
    )
}

fn format_ip_address(bytes: &[u8]) -> Option<String> {
    match bytes.len() {
        4 => Some(std::net::Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]).to_string()),
        16 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(bytes);
            Some(std::net::Ipv6Addr::from(octets).to_string())
        }
        _ => None,
    }
}

// Adapted from Deno `x509.rs::get_subject_alt_name`.
fn subject_alt_name(extension: Option<SubjectAltName>) -> Option<String> {
    let names = extension?;
    let mut entries = Vec::new();
    for name in &names.0 {
        match name {
            GeneralName::DnsName(name) => entries.push(format!("DNS:{}", name.as_str())),
            GeneralName::Rfc822Name(name) => entries.push(format!("email:{}", name.as_str())),
            GeneralName::IpAddress(address) => {
                let value = format_ip_address(address.as_bytes())
                    .unwrap_or_else(|| format_hex(address.as_bytes()));
                entries.push(format!("IP Address:{value}"));
            }
            GeneralName::UniformResourceIdentifier(name) => {
                entries.push(format!("URI:{}", name.as_str()));
            }
            GeneralName::DirectoryName(name) => entries.push(format!("DirName:{name}")),
            _ => {}
        }
    }
    (!entries.is_empty()).then(|| entries.join(", "))
}

// Adapted from Deno `x509.rs::get_info_access_object`; values are arrays like
// Node's `translatePeerCertificate` turns the legacy newline-delimited field
// into.
fn info_access(extension: Option<AuthorityInfoAccessSyntax>) -> Option<Vec<(String, Vec<String>)>> {
    let access = extension?;
    let mut entries: Vec<(String, Vec<String>)> = Vec::new();
    for description in &access.0 {
        let oid = description.access_method.to_string();
        let method = match oid.as_str() {
            "1.3.6.1.5.5.7.48.1" => "OCSP - URI",
            "1.3.6.1.5.5.7.48.2" => "CA Issuers - URI",
            _ => continue,
        };
        let GeneralName::UniformResourceIdentifier(uri) = &description.access_location else {
            continue;
        };
        if let Some((_, values)) = entries.iter_mut().find(|(key, _)| key == method) {
            values.push(uri.as_str().to_owned());
        } else {
            entries.push((method.to_owned(), vec![uri.as_str().to_owned()]));
        }
    }
    (!entries.is_empty()).then_some(entries)
}

#[derive(Default)]
struct KeyInfo {
    bits: Option<u32>,
    exponent: Option<String>,
    modulus: Option<String>,
    pubkey: Option<Vec<u8>>,
    asn1_curve: Option<String>,
    nist_curve: Option<String>,
}

// Adapted from Deno `x509.rs::extract_key_info`: RSA exposes the full SPKI DER
// plus modulus/exponent; EC exposes the raw point, curve names and bit size.
fn extract_key_info(spki: &x509_cert::spki::SubjectPublicKeyInfoOwned) -> KeyInfo {
    match spki.algorithm.oid.to_string().as_str() {
        "1.2.840.113549.1.1.1" => {
            let Ok(key) = RsaPublicKey::from_der(spki.subject_public_key.raw_bytes()) else {
                return KeyInfo::default();
            };
            let modulus_bytes = key.modulus.as_bytes();
            let bits = u32::try_from(modulus_bytes.len() * 8).ok();
            let exponent_bytes = key.public_exponent.as_bytes();
            let mut exp_hex = String::with_capacity(exponent_bytes.len() * 2);
            for byte in exponent_bytes {
                let _ = write!(exp_hex, "{byte:02x}");
            }
            let exp_trimmed = exp_hex.trim_start_matches('0');
            let exponent = format!(
                "0x{}",
                if exp_trimmed.is_empty() {
                    "0"
                } else {
                    exp_trimmed
                }
            );
            KeyInfo {
                bits,
                exponent: Some(exponent),
                modulus: Some(format_hex(modulus_bytes)),
                pubkey: spki.to_der().ok(),
                asn1_curve: None,
                nist_curve: None,
            }
        }
        "1.2.840.10045.2.1" => {
            let mut info = KeyInfo {
                pubkey: Some(spki.subject_public_key.raw_bytes().to_vec()),
                ..KeyInfo::default()
            };
            let Some(parameters) = &spki.algorithm.parameters else {
                return info;
            };
            let Ok(oid) = parameters.decode_as::<der::asn1::ObjectIdentifier>() else {
                return info;
            };
            match oid.to_string().as_str() {
                "1.3.132.0.33" => {
                    info.asn1_curve = Some("secp224r1".to_owned());
                    info.nist_curve = Some("P-224".to_owned());
                    info.bits = Some(224);
                }
                "1.2.840.10045.3.1.7" => {
                    info.asn1_curve = Some("prime256v1".to_owned());
                    info.nist_curve = Some("P-256".to_owned());
                    info.bits = Some(256);
                }
                "1.3.132.0.34" => {
                    info.asn1_curve = Some("secp384r1".to_owned());
                    info.nist_curve = Some("P-384".to_owned());
                    info.bits = Some(384);
                }
                "1.3.132.0.35" => {
                    info.asn1_curve = Some("secp521r1".to_owned());
                    info.nist_curve = Some("P-521".to_owned());
                    info.bits = Some(521);
                }
                other => {
                    info.asn1_curve = Some(other.to_owned());
                }
            }
            info
        }
        _ => KeyInfo::default(),
    }
}

pub(super) fn parse_certificate(der: &[u8]) -> Result<CertificateInfo, thinpack_ops::JsErrorBox> {
    let certificate =
        Certificate::from_der(der).map_err(|error| tls_error("ERR_TLS_INVALID_CERT", error))?;
    let tbs = certificate.tbs_certificate();
    let key = extract_key_info(tbs.subject_public_key_info());
    let ca = tbs
        .get_extension::<BasicConstraints>()
        .ok()
        .flatten()
        .is_some_and(|(_, constraints)| constraints.ca);
    let subject_alt_name = subject_alt_name(
        tbs.get_extension::<SubjectAltName>()
            .ok()
            .flatten()
            .map(|(_, extension)| extension),
    );
    let info_access = info_access(
        tbs.get_extension::<AuthorityInfoAccessSyntax>()
            .ok()
            .flatten()
            .map(|(_, extension)| extension),
    );
    let ext_key_usage = tbs
        .get_extension::<ExtendedKeyUsage>()
        .ok()
        .flatten()
        .map_or_else(Vec::new, |(_, extension)| {
            extension.0.iter().map(ToString::to_string).collect()
        });
    let validity = tbs.validity();
    Ok(CertificateInfo {
        ca,
        raw: der.to_vec().into(),
        subject: extract_subject_or_issuer(tbs.subject()),
        issuer: extract_subject_or_issuer(tbs.issuer()),
        valid_from: format_time(&validity.not_before),
        valid_to: format_time(&validity.not_after),
        serial_number: format_hex(tbs.serial_number().as_bytes()),
        fingerprint: fingerprint::<sha1::Sha1>(der),
        fingerprint256: fingerprint::<sha2::Sha256>(der),
        fingerprint512: fingerprint::<sha2::Sha512>(der),
        subjectaltname: subject_alt_name,
        info_access,
        ext_key_usage,
        bits: key.bits,
        exponent: key.exponent,
        modulus: key.modulus,
        pubkey: key.pubkey.map(Into::into),
        asn1_curve: key.asn1_curve,
        nist_curve: key.nist_curve,
    })
}
