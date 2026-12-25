//! X.509 certificate parsing shared by the `crypto` and `tls` built-ins.
//!
//! The legacy certificate-object fields, subject-alt-name formatting and
//! fingerprint/date formatting are adapted from Deno's
//! `ext/node_crypto/x509.rs` (MIT) and Node.js' `src/crypto/crypto_x509.cc`
//! and `deps/ncrypto/ncrypto.cc` (MIT). ASN.1 decoding uses `x509-cert`.

use std::fmt::{self, Write as _};
use std::net::IpAddr;

use der::asn1::{Any, ObjectIdentifier, Uint};
use der::{Decode as _, Encode as _, Header, Reader as _, Sequence, SliceReader, Tag, Tagged as _};
use ring::digest::{Algorithm, SHA1_FOR_LEGACY_USE_ONLY, SHA256, SHA512, digest};
use thinpack_ops::JsBuffer;
use thinpack_ops::serde::{Deserialize, Serialize, Serializer};
use x509_cert::Certificate;
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{
    AuthorityInfoAccessSyntax, AuthorityKeyIdentifier, BasicConstraints, ExtendedKeyUsage,
    KeyUsage, SubjectAltName, SubjectKeyIdentifier,
};
use x509_cert::time::Time;

/// Certificate parsing or matching failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    message: String,
    is_pem: bool,
}

impl Error {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_pem: false,
        }
    }

    fn pem(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_pem: true,
        }
    }

    const fn into_pem(mut self) -> Self {
        self.is_pem = true;
        self
    }

    /// Returns whether the failure occurred after locating a PEM certificate boundary.
    #[must_use]
    pub const fn is_pem(&self) -> bool {
        self.is_pem
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<der::Error> for Error {
    fn from(error: der::Error) -> Self {
        Self::new(error.to_string())
    }
}

/// A certificate field value that serializes as a string when there is one
/// value and as an array when there are multiple, matching Node/Deno's legacy
/// subject/issuer object (`StringOrArray` in Deno's x509.rs).
#[derive(Default, Debug, Clone, PartialEq, Eq)]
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

#[derive(Default, Debug, Clone, Serialize)]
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

/// Parsed certificate fields consumed by both TLS' legacy peer certificate
/// object and `crypto.X509Certificate`.
#[derive(Debug, Clone, Serialize)]
#[serde(crate = "thinpack_ops::serde")]
pub struct CertificateInfo {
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
    // `crypto.X509Certificate` properties; TLS' legacy conversion ignores them.
    #[serde(rename = "subjectText")]
    subject_text: String,
    #[serde(rename = "issuerText")]
    issuer_text: String,
    #[serde(rename = "subjectAltName")]
    subject_alt_name: Option<String>,
    #[serde(rename = "infoAccessText")]
    info_access_text: Option<String>,
    #[serde(rename = "validFromUnix")]
    valid_from_unix: i64,
    #[serde(rename = "validToUnix")]
    valid_to_unix: i64,
    #[serde(rename = "keyUsage")]
    key_usage: Option<Vec<String>>,
    spki: JsBuffer,
    #[serde(rename = "signatureAlgorithm")]
    signature_algorithm: Option<String>,
    #[serde(rename = "signatureAlgorithmOid")]
    signature_algorithm_oid: String,
}

#[derive(Sequence)]
struct RsaPublicKey {
    modulus: Uint,
    public_exponent: Uint,
}

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

const OID_C: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.6");
const OID_ST: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.8");
const OID_L: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.7");
const OID_O: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.10");
const OID_OU: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.11");
const OID_CN: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.3");
const OID_EMAIL_ADDRESS: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.1");
const OID_SERIAL_NUMBER: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.5");
const OID_STREET: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.9");
const OID_TITLE: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.12");
const OID_SN: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.4");
const OID_GN: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.42");
const OID_INITIALS: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.43");
const OID_PSEUDONYM: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.65");
const OID_DN_QUALIFIER: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.46");
const OID_DESCRIPTION: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.13");
const OID_BUSINESS_CATEGORY: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.15");
const OID_POSTAL_CODE: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.17");
const OID_NAME: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.41");
const OID_ORG_IDENTIFIER: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.97");
const OID_DC: ObjectIdentifier = ObjectIdentifier::new_unwrap("0.9.2342.19200300.100.1.25");
const OID_UID: ObjectIdentifier = ObjectIdentifier::new_unwrap("0.9.2342.19200300.100.1.1");

const OID_AD_OCSP: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.48.1");
const OID_AD_CA_ISSUERS: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.48.2");

const OID_RSA_ENCRYPTION: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1");
const OID_MD5_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.4");
const OID_SHA1_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.5");
const OID_RSASSA_PSS: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.10");
const OID_SHA256_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.11");
const OID_SHA384_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.12");
const OID_SHA512_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.13");
const OID_EC_PUBLIC_KEY: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
const OID_ECDSA_SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.1");
const OID_ECDSA_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2");
const OID_ECDSA_SHA384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.3");
const OID_ECDSA_SHA512: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.4");
const OID_ED25519: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.112");
const OID_ED448: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.113");

const OID_SECP224R1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.33");
const OID_PRIME256V1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7");
const OID_SECP384R1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.34");
const OID_SECP521R1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.35");

/// Encodes certificate DER as TLS' 72-column PEM without a trailing newline.
///
/// # Panics
///
/// Panics only if `der` exceeds the maximum size representable by PEM encoding.
#[must_use]
pub fn encode_pem(der: &[u8]) -> String {
    if der.is_empty() {
        return "-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----".to_owned();
    }
    let capacity = der::pem::encoded_len("CERTIFICATE", der::pem::LineEnding::LF, der)
        .unwrap_or_else(|_| der.len().saturating_mul(2).saturating_add(128));
    let mut output = vec![0u8; capacity];
    let mut encoder =
        der::pem::Encoder::new_wrapped("CERTIFICATE", 72, der::pem::LineEnding::LF, &mut output)
            .expect("PEM encoder buffer sized via encoded_len");
    encoder.encode(der).expect("PEM encode fits buffer");
    let written = encoder.finish().expect("PEM finish fits buffer");
    output.truncate(written);
    if output.last() == Some(&b'\n') {
        output.pop();
    }
    String::from_utf8(output).expect("PEM output is valid ASCII")
}

fn push_hex_byte(output: &mut String, byte: u8) {
    output.push(char::from(HEX_UPPER[usize::from(byte >> 4)]));
    output.push(char::from(HEX_UPPER[usize::from(byte & 0x0f)]));
}

fn fingerprint(algorithm: &'static Algorithm, der: &[u8]) -> String {
    let bytes = digest(algorithm, der);
    let slice = bytes.as_ref();
    let mut output = String::with_capacity(slice.len().saturating_mul(3));
    for (index, &byte) in slice.iter().enumerate() {
        if index != 0 {
            output.push(':');
        }
        push_hex_byte(&mut output, byte);
    }
    output
}

/// Formats bytes as uppercase hexadecimal without separators.
#[must_use]
pub fn format_hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        push_hex_byte(&mut output, byte);
    }
    output
}

fn decode_bmp_string(bytes: &[u8]) -> Option<String> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_be_bytes(*pair));
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .ok()
}

// Adapted from `attribute_value_to_string` in Deno's x509.rs, matching the
// ASN.1 string types ncrypto converts to UTF-8.
fn attribute_value_to_string(value: &Any) -> Option<String> {
    match value.tag() {
        Tag::NumericString
        | Tag::BmpString
        | Tag::VisibleString
        | Tag::PrintableString
        | Tag::GeneralString
        | Tag::TeletexString
        | Tag::VideotexString
        | Tag::Utf8String
        | Tag::Ia5String => {
            if value.tag() == Tag::BmpString {
                decode_bmp_string(value.value())
            } else {
                std::str::from_utf8(value.value()).ok().map(str::to_owned)
            }
        }
        _ => None,
    }
}

const ATTRIBUTE_SHORT_NAMES: &[(ObjectIdentifier, &str)] = &[
    (OID_C, "C"),
    (OID_ST, "ST"),
    (OID_L, "L"),
    (OID_O, "O"),
    (OID_OU, "OU"),
    (OID_CN, "CN"),
    (OID_EMAIL_ADDRESS, "emailAddress"),
    (OID_SERIAL_NUMBER, "serialNumber"),
    (OID_STREET, "street"),
    (OID_TITLE, "title"),
    (OID_SN, "SN"),
    (OID_GN, "GN"),
    (OID_INITIALS, "initials"),
    (OID_PSEUDONYM, "pseudonym"),
    (OID_DN_QUALIFIER, "dnQualifier"),
    (OID_DESCRIPTION, "description"),
    (OID_BUSINESS_CATEGORY, "businessCategory"),
    (OID_POSTAL_CODE, "postalCode"),
    (OID_NAME, "name"),
    (OID_ORG_IDENTIFIER, "organizationIdentifier"),
    (OID_DC, "DC"),
    (OID_UID, "UID"),
];

const SIGNATURE_ALGORITHMS: &[(ObjectIdentifier, &str)] = &[
    (OID_MD5_WITH_RSA, "md5WithRSAEncryption"),
    (OID_SHA1_WITH_RSA, "sha1WithRSAEncryption"),
    (OID_SHA256_WITH_RSA, "sha256WithRSAEncryption"),
    (OID_SHA384_WITH_RSA, "sha384WithRSAEncryption"),
    (OID_SHA512_WITH_RSA, "sha512WithRSAEncryption"),
    (OID_RSASSA_PSS, "rsassaPss"),
    (OID_ECDSA_SHA1, "ecdsa-with-SHA1"),
    (OID_ECDSA_SHA256, "ecdsa-with-SHA256"),
    (OID_ECDSA_SHA384, "ecdsa-with-SHA384"),
    (OID_ECDSA_SHA512, "ecdsa-with-SHA512"),
    (OID_ED25519, "ED25519"),
    (OID_ED448, "ED448"),
];

const EC_CURVES: &[(ObjectIdentifier, &str, &str, u32)] = &[
    (OID_SECP224R1, "secp224r1", "P-224", 224),
    (OID_PRIME256V1, "prime256v1", "P-256", 256),
    (OID_SECP384R1, "secp384r1", "P-384", 384),
    (OID_SECP521R1, "secp521r1", "P-521", 521),
];

fn lookup_oid_name(
    oid: &ObjectIdentifier,
    table: &[(ObjectIdentifier, &'static str)],
) -> Option<&'static str> {
    let target = oid.as_bytes();
    table
        .iter()
        .find_map(|(candidate, name)| (candidate.as_bytes() == target).then_some(*name))
}

fn attribute_short_name(oid: &ObjectIdentifier) -> Option<&'static str> {
    lookup_oid_name(oid, ATTRIBUTE_SHORT_NAMES)
}

fn push_attribute_name(output: &mut String, oid: &ObjectIdentifier) {
    if let Some(short) = attribute_short_name(oid) {
        output.push_str(short);
    } else {
        let _ = write!(output, "{oid}");
    }
}

// OpenSSL's XN_FLAG_ONELINE-like multiline formatter (Node uses
// `ASN1_STRFLGS_ESC_2253 | ASN1_STRFLGS_ESC_CTRL | UTF8_CONVERT |
// XN_FLAG_SEP_MULTILINE | XN_FLAG_FN_SN`).
fn push_escaped_dn_value(output: &mut String, value: &str) {
    let last = value.len().saturating_sub(1);
    output.reserve(value.len());
    for (index, ch) in value.char_indices() {
        match ch {
            ',' | '+' | '"' | '\\' | '<' | '>' | ';' => {
                output.push('\\');
                output.push(ch);
            }
            ' ' if index == 0 || index == last => {
                output.push_str("\\ ");
            }
            '#' if index == 0 => {
                output.push_str("\\#");
            }
            control if (control as u32) < 0x20 || control == '\u{7f}' => {
                let _ = write!(output, "\\{:02X}", control as u32);
            }
            other => output.push(other),
        }
    }
}

struct NameInfo {
    legacy: SubjectOrIssuer,
    text: String,
}

fn parse_name(name: &x509_cert::name::Name) -> NameInfo {
    let mut legacy = SubjectOrIssuer::default();
    let mut text = String::new();
    for rdn in name.iter_rdn() {
        let mut rdn_started = false;
        for attribute in rdn.iter() {
            let Some(value) = attribute_value_to_string(&attribute.value) else {
                continue;
            };
            if rdn_started {
                text.push_str(" + ");
            } else {
                if !text.is_empty() {
                    text.push('\n');
                }
                rdn_started = true;
            }
            let short = attribute_short_name(&attribute.oid);
            if let Some(short) = short {
                text.push_str(short);
            } else {
                let _ = write!(text, "{}", attribute.oid);
            }
            text.push('=');
            push_escaped_dn_value(&mut text, &value);
            match short {
                Some("C") => legacy.c.push(value),
                Some("ST") => legacy.st.push(value),
                Some("L") => legacy.l.push(value),
                Some("O") => legacy.o.push(value),
                Some("OU") => legacy.ou.push(value),
                Some("CN") => legacy.cn.push(value),
                Some("emailAddress") => legacy.email_address.push(value),
                _ => {}
            }
        }
    }
    NameInfo { legacy, text }
}

fn collect_subject_values(name: &x509_cert::name::Name, target: ObjectIdentifier) -> Vec<String> {
    let mut values = Vec::new();
    for rdn in name.iter_rdn() {
        for attribute in rdn.iter() {
            if attribute.oid == target
                && let Some(value) = attribute_value_to_string(&attribute.value)
            {
                values.push(value);
            }
        }
    }
    values
}

fn format_name_rfc2253(name: &x509_cert::name::Name) -> String {
    let rdns: Vec<_> = name.iter_rdn().collect();
    let mut output = String::new();
    for rdn in rdns.into_iter().rev() {
        let mut rdn_started = false;
        for attribute in rdn.iter() {
            let Some(value) = attribute_value_to_string(&attribute.value) else {
                continue;
            };
            if rdn_started {
                output.push('+');
            } else {
                if !output.is_empty() {
                    output.push(',');
                }
                rdn_started = true;
            }
            push_attribute_name(&mut output, &attribute.oid);
            output.push('=');
            push_escaped_dn_value(&mut output, &value);
        }
    }
    output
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

fn unix_seconds(time: Time) -> i64 {
    i64::try_from(time.to_unix_duration().as_secs()).unwrap_or(i64::MAX)
}

// Node/ncrypto prints IPv6 SAN addresses as eight uppercase hex groups without
// zero compression or padding.
fn format_ip_address(bytes: &[u8]) -> Option<String> {
    match bytes.len() {
        4 => Some(format!(
            "{}.{}.{}.{}",
            bytes[0], bytes[1], bytes[2], bytes[3]
        )),
        16 => {
            let mut output = String::with_capacity(39);
            for (index, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
                if index != 0 {
                    output.push(':');
                }
                let value = u16::from_be_bytes(*pair);
                let _ = write!(output, "{value:X}");
            }
            Some(output)
        }
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AltNameEntry {
    Dns(String),
    Email(String),
    Ip(Vec<u8>),
    Uri(String),
    DirName(String),
    RegisteredId(String),
}

impl AltNameEntry {
    fn text(&self) -> String {
        match self {
            Self::Dns(name) => format!("DNS:{name}"),
            Self::Email(name) => format!("email:{name}"),
            Self::Ip(bytes) => format_ip_address(bytes).map_or_else(
                || format!("IP Address:{}", format_hex(bytes)),
                |address| format!("IP Address:{address}"),
            ),
            Self::Uri(uri) => format!("URI:{uri}"),
            Self::DirName(name) => format!("DirName:{name}"),
            Self::RegisteredId(oid) => format!("Registered ID:{oid}"),
        }
    }
}

fn subject_alt_name_entries(certificate: &Certificate) -> Vec<AltNameEntry> {
    let tbs = certificate.tbs_certificate();
    let Ok(Some((_, names))) = tbs.get_extension::<SubjectAltName>() else {
        return Vec::new();
    };
    names
        .0
        .iter()
        .filter_map(|name| match name {
            GeneralName::DnsName(name) => Some(AltNameEntry::Dns(name.as_str().to_owned())),
            GeneralName::Rfc822Name(name) => Some(AltNameEntry::Email(name.as_str().to_owned())),
            GeneralName::IpAddress(address) => Some(AltNameEntry::Ip(address.as_bytes().to_vec())),
            GeneralName::UniformResourceIdentifier(name) => {
                Some(AltNameEntry::Uri(name.as_str().to_owned()))
            }
            GeneralName::DirectoryName(name) => {
                Some(AltNameEntry::DirName(format_name_rfc2253(name)))
            }
            GeneralName::RegisteredId(oid) => Some(AltNameEntry::RegisteredId(oid.to_string())),
            GeneralName::OtherName(_) | GeneralName::EdiPartyName(_) => None,
        })
        .collect()
}

fn subject_alt_name_string(entries: &[AltNameEntry]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    Some(
        entries
            .iter()
            .map(AltNameEntry::text)
            .collect::<Vec<_>>()
            .join(", "),
    )
}

struct InfoAccess {
    legacy: Option<Vec<(String, Vec<String>)>>,
    text: Option<String>,
}

fn parse_info_access(certificate: &Certificate) -> InfoAccess {
    let tbs = certificate.tbs_certificate();
    let Ok(Some((_, access))) = tbs.get_extension::<AuthorityInfoAccessSyntax>() else {
        return InfoAccess {
            legacy: None,
            text: None,
        };
    };
    let mut entries = Vec::new();
    let mut grouped: Vec<(String, Vec<String>)> = Vec::new();
    for description in &access.0 {
        let method = if description.access_method == OID_AD_OCSP {
            "OCSP - URI"
        } else if description.access_method == OID_AD_CA_ISSUERS {
            "CA Issuers - URI"
        } else {
            continue;
        };
        let GeneralName::UniformResourceIdentifier(uri) = &description.access_location else {
            continue;
        };
        let uri = uri.as_str().to_owned();
        entries.push((method.to_owned(), uri.clone()));
        if let Some((_, values)) = grouped.iter_mut().find(|(key, _)| key == method) {
            values.push(uri);
        } else {
            grouped.push((method.to_owned(), vec![uri]));
        }
    }
    if entries.is_empty() {
        return InfoAccess {
            legacy: None,
            text: None,
        };
    }
    let text = entries
        .iter()
        .map(|(method, uri)| format!("{method}:{uri}"))
        .collect::<Vec<_>>()
        .join("\n");
    InfoAccess {
        legacy: Some(grouped),
        text: Some(text),
    }
}

fn signature_algorithm_name(oid: &ObjectIdentifier) -> Option<&'static str> {
    lookup_oid_name(oid, SIGNATURE_ALGORITHMS)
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
fn extract_key_info(spki: &x509_cert::spki::SubjectPublicKeyInfoOwned, spki_der: &[u8]) -> KeyInfo {
    if spki.algorithm.oid == OID_RSA_ENCRYPTION || spki.algorithm.oid == OID_RSASSA_PSS {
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
            pubkey: Some(spki_der.to_vec()),
            asn1_curve: None,
            nist_curve: None,
        }
    } else if spki.algorithm.oid == OID_EC_PUBLIC_KEY {
        let mut info = KeyInfo {
            pubkey: Some(spki.subject_public_key.raw_bytes().to_vec()),
            ..KeyInfo::default()
        };
        let Some(parameters) = &spki.algorithm.parameters else {
            return info;
        };
        let Ok(oid) = parameters.decode_as::<ObjectIdentifier>() else {
            return info;
        };
        if let Some((_, asn1_curve, nist_curve, bits)) = EC_CURVES
            .iter()
            .find(|(candidate, ..)| candidate.as_bytes() == oid.as_bytes())
        {
            info.asn1_curve = Some((*asn1_curve).to_owned());
            info.nist_curve = Some((*nist_curve).to_owned());
            info.bits = Some(*bits);
        } else {
            info.asn1_curve = Some(oid.to_string());
        }
        info
    } else {
        KeyInfo::default()
    }
}

fn decode_pem_certificate(input: &[u8]) -> Result<Option<Vec<u8>>, Error> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let Ok(text) = std::str::from_utf8(input) else {
        return Ok(None);
    };
    let Some(start) = text.find(BEGIN) else {
        return Ok(None);
    };
    let rest = &text[start + BEGIN.len()..];
    let Some(end) = rest.find(END) else {
        return Err(Error::pem("invalid PEM: missing end certificate boundary"));
    };
    let block = &text[start..start + BEGIN.len() + end + END.len()];
    // OpenSSL accepts arbitrary Base64 line widths; `decode_vec` is locked to 64 columns.
    let mut decoder = der::pem::Decoder::new_detect_wrap(block.as_bytes())
        .map_err(|error| Error::pem(format!("invalid PEM: {error}")))?;
    let mut der = Vec::with_capacity(decoder.remaining_len());
    decoder
        .decode_to_end(&mut der)
        .map_err(|error| Error::pem(format!("invalid PEM: PEM Base64 error: {error}")))?;
    Ok(Some(der))
}

fn parse_der_certificate(der: &[u8]) -> Result<Certificate, Error> {
    // OpenSSL accepts trailing bytes after a DER certificate; match Node's input handling.
    let (certificate, _) = Certificate::from_der_partial(der)?;
    Ok(certificate)
}

/// Parses a DER-encoded X.509 certificate and returns Node's certificate fields.
///
/// # Errors
///
/// Returns an error when the subject, issuer or public key cannot be decoded.
pub fn parse_certificate(der: &[u8]) -> Result<CertificateInfo, Error> {
    let certificate = parse_der_certificate(der)?;
    let tbs = certificate.tbs_certificate();
    let spki = tbs.subject_public_key_info();
    let spki_der = spki.to_der()?;
    let key = extract_key_info(spki, &spki_der);
    let ca = tbs
        .get_extension::<BasicConstraints>()
        .ok()
        .flatten()
        .is_some_and(|(_, constraints)| constraints.ca);
    let alt_names = subject_alt_name_entries(&certificate);
    let alt_name_text = subject_alt_name_string(&alt_names);
    let info_access = parse_info_access(&certificate);
    let key_usage = tbs
        .get_extension::<ExtendedKeyUsage>()
        .ok()
        .flatten()
        .map(|(_, extension)| {
            extension
                .0
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        });
    let ext_key_usage = key_usage.clone().unwrap_or_default();
    let subject = parse_name(tbs.subject());
    let issuer = parse_name(tbs.issuer());
    let validity = tbs.validity();
    let sig_oid = certificate.signature_algorithm().oid;
    let signature_algorithm = signature_algorithm_name(&sig_oid).map(str::to_owned);
    let signature_algorithm_oid = sig_oid.to_string();
    let mut serial = tbs.serial_number().as_bytes();
    while serial.len() > 1 && serial[0] == 0 {
        serial = &serial[1..];
    }
    Ok(CertificateInfo {
        ca,
        raw: der.to_vec().into(),
        subject: subject.legacy,
        issuer: issuer.legacy,
        valid_from: format_time(&validity.not_before),
        valid_to: format_time(&validity.not_after),
        serial_number: format_hex(serial),
        fingerprint: fingerprint(&SHA1_FOR_LEGACY_USE_ONLY, der),
        fingerprint256: fingerprint(&SHA256, der),
        fingerprint512: fingerprint(&SHA512, der),
        subjectaltname: alt_name_text.clone(),
        info_access: info_access.legacy,
        ext_key_usage,
        bits: key.bits,
        exponent: key.exponent,
        modulus: key.modulus,
        pubkey: key.pubkey.map(Into::into),
        asn1_curve: key.asn1_curve,
        nist_curve: key.nist_curve,
        subject_text: subject.text,
        issuer_text: issuer.text,
        subject_alt_name: alt_name_text,
        info_access_text: info_access.text,
        valid_from_unix: unix_seconds(validity.not_before),
        valid_to_unix: unix_seconds(validity.not_after),
        key_usage,
        spki: spki_der.into(),
        signature_algorithm,
        signature_algorithm_oid,
    })
}

/// Parses either a PEM or DER encoded certificate.
///
/// # Errors
///
/// Returns an error when the PEM block or DER certificate is invalid.
pub fn parse_certificate_input(input: &[u8]) -> Result<CertificateInfo, Error> {
    decode_pem_certificate(input)?.map_or_else(
        || parse_certificate(input),
        |der| parse_certificate(&der).map_err(Error::into_pem),
    )
}

/// Returns the DER-encoded `SubjectPublicKeyInfo` of a certificate's key.
///
/// # Errors
///
/// Returns an error when the certificate or its public key cannot be decoded.
pub fn certificate_spki_der(der: &[u8]) -> Result<Vec<u8>, Error> {
    let certificate = parse_der_certificate(der)?;
    Ok(certificate
        .tbs_certificate()
        .subject_public_key_info()
        .to_der()?)
}

/// Signature inputs used by `X509Certificate.verify()`.
#[derive(Debug, Clone)]
pub struct SignatureParts {
    /// DER-encoded `TBSCertificate`, the signed bytes.
    pub tbs_der: Vec<u8>,
    /// Signature value bytes.
    pub signature: Vec<u8>,
    /// Signature algorithm OID in dotted form.
    pub signature_algorithm_oid: String,
    /// DER-encoded signature algorithm parameters, if present.
    pub signature_algorithm_parameters: Option<Vec<u8>>,
}

/// Extracts the raw DER-encoded `TBSCertificate` TLV slice directly from a
/// DER `Certificate` without re-encoding, preserving the exact signed bytes.
fn raw_tbs_der(der: &[u8]) -> Result<&[u8], der::Error> {
    let mut reader = SliceReader::new(der)?;
    let header = Header::decode(&mut reader)?;
    header.tag().assert_eq(Tag::Sequence)?;
    reader.read_nested(header.length(), |seq| {
        let tbs = seq.tlv_bytes()?;
        let _ = seq.read_slice(seq.remaining_len())?;
        Ok(tbs)
    })
}

/// Extracts the signed TBS bytes and signature algorithm from a certificate.
///
/// # Errors
///
/// Returns an error when the certificate or its signature fields cannot be decoded.
pub fn signature_parts(der: &[u8]) -> Result<SignatureParts, Error> {
    let certificate = parse_der_certificate(der)?;
    let tbs_der = raw_tbs_der(der)?.to_vec();
    let algorithm = certificate.signature_algorithm();
    let parameters = algorithm
        .parameters
        .as_ref()
        .map(der::Encode::to_der)
        .transpose()?;
    Ok(SignatureParts {
        tbs_der,
        signature: certificate.signature().raw_bytes().to_vec(),
        signature_algorithm_oid: algorithm.oid.to_string(),
        signature_algorithm_parameters: parameters,
    })
}

/// Subject-DN fallback mode for host and email matching.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(crate = "thinpack_ops::serde", rename_all = "lowercase")]
pub enum SubjectMode {
    /// Check the subject DN only when no corresponding SAN entries are present.
    #[default]
    Default,
    /// Always check the subject DN.
    Always,
    /// Never check the subject DN.
    Never,
}

/// Matching options mirroring OpenSSL's `X509_CHECK_FLAG_*` bits.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(crate = "thinpack_ops::serde", rename_all = "camelCase")]
pub struct CheckFlags {
    /// Subject-DN fallback behavior.
    pub subject: SubjectMode,
    /// Bitmask of OpenSSL-style host checking flags.
    pub options: u8,
}

impl CheckFlags {
    const NO_WILDCARDS: u8 = 1 << 0;
    const NO_PARTIAL_WILDCARDS: u8 = 1 << 1;
    const MULTI_LABEL_WILDCARDS: u8 = 1 << 2;
    const SINGLE_LABEL_SUBDOMAINS: u8 = 1 << 3;

    const fn has(self, flag: u8) -> bool {
        self.options & flag != 0
    }
}

fn equal_nocase(pattern: &[u8], subject: &[u8], flags: CheckFlags) -> bool {
    if subject.len() > 1 && subject[0] == b'.' && pattern.len() > subject.len() {
        let skip = pattern.len() - subject.len();
        if flags.has(CheckFlags::SINGLE_LABEL_SUBDOMAINS) && pattern[..skip].contains(&b'.') {
            return false;
        }
        return pattern[skip..].eq_ignore_ascii_case(subject);
    }
    pattern.eq_ignore_ascii_case(subject)
}

fn equal_email(pattern: &[u8], subject: &[u8]) -> bool {
    if pattern.len() != subject.len() {
        return false;
    }
    let mut index = pattern.len();
    while index > 0 {
        index -= 1;
        if pattern[index] == b'@' || subject[index] == b'@' {
            return pattern[index..].eq_ignore_ascii_case(&subject[index..])
                && pattern[..index] == subject[..index];
        }
    }
    pattern == subject
}

fn valid_star(pattern: &[u8], flags: CheckFlags) -> Option<usize> {
    const LABEL_START: u8 = 1 << 0;
    const LABEL_HYPHEN: u8 = 1 << 1;
    const LABEL_IDNA: u8 = 1 << 2;
    let mut state = LABEL_START;
    let mut dots = 0usize;
    let mut star = None;
    for (index, &byte) in pattern.iter().enumerate() {
        match byte {
            b'*' => {
                let at_start = state & LABEL_START != 0;
                let at_end = index == pattern.len() - 1 || pattern[index + 1] == b'.';
                if star.is_some() || state & LABEL_IDNA != 0 || dots != 0 {
                    return None;
                }
                if flags.has(CheckFlags::NO_PARTIAL_WILDCARDS) && (!at_start || !at_end) {
                    return None;
                }
                if !at_start && !at_end {
                    return None;
                }
                star = Some(index);
                state &= !LABEL_START;
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => {
                if state & LABEL_START != 0
                    && pattern.len() - index >= 4
                    && pattern[index..].starts_with(b"xn--")
                {
                    state |= LABEL_IDNA;
                }
                state &= !(LABEL_HYPHEN | LABEL_START);
            }
            b'.' => {
                if state & (LABEL_HYPHEN | LABEL_START) != 0 {
                    return None;
                }
                state = LABEL_START;
                dots += 1;
            }
            b'-' => {
                if state & LABEL_START != 0 {
                    return None;
                }
                state |= LABEL_HYPHEN;
            }
            _ => return None,
        }
    }
    if state & (LABEL_START | LABEL_HYPHEN) != 0 || dots < 2 {
        return None;
    }
    star
}

fn wildcard_match(pattern: &[u8], star: usize, subject: &[u8], flags: CheckFlags) -> bool {
    let prefix = &pattern[..star];
    let suffix = &pattern[star + 1..];
    if subject.len() < prefix.len() + suffix.len()
        || !subject[..prefix.len()].eq_ignore_ascii_case(prefix)
        || !subject[subject.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
    {
        return false;
    }
    let wildcard_start = prefix.len();
    let wildcard_end = subject.len() - suffix.len();
    let mut allow_multi = false;
    let mut allow_idna = false;
    if prefix.is_empty() && suffix.starts_with(b".") {
        if wildcard_start == wildcard_end {
            return false;
        }
        allow_idna = true;
        allow_multi = flags.has(CheckFlags::MULTI_LABEL_WILDCARDS);
    }
    if !allow_idna && subject.len() >= 4 && subject.starts_with(b"xn--") {
        return false;
    }
    if wildcard_end == wildcard_start + 1 && subject[wildcard_start] == b'*' {
        return true;
    }
    subject[wildcard_start..wildcard_end]
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-' || (allow_multi && *byte == b'.'))
}

fn host_matches(pattern: &str, subject: &str, flags: CheckFlags) -> bool {
    let pattern = pattern.as_bytes();
    let subject = subject.as_bytes();
    let dot_subdomains = subject.len() > 1 && subject[0] == b'.';
    if !flags.has(CheckFlags::NO_WILDCARDS)
        && !dot_subdomains
        && let Some(star) = valid_star(pattern, flags)
    {
        return wildcard_match(pattern, star, subject, flags);
    }
    equal_nocase(pattern, subject, flags)
}

/// Checks a host name against the certificate's DNS names and subject CN.
///
/// # Errors
///
/// Returns an error when the certificate cannot be decoded.
pub fn check_host(der: &[u8], name: &str, flags: CheckFlags) -> Result<Option<String>, Error> {
    let certificate = parse_der_certificate(der)?;
    let tbs = certificate.tbs_certificate();
    let mut san_present = false;
    if let Ok(Some((_, names))) = tbs.get_extension::<SubjectAltName>() {
        for entry in &names.0 {
            if let GeneralName::DnsName(pattern) = entry {
                san_present = true;
                if host_matches(pattern.as_str(), name, flags) {
                    return Ok(Some(pattern.as_str().to_owned()));
                }
            }
        }
    }
    if (san_present && flags.subject != SubjectMode::Always) || flags.subject == SubjectMode::Never
    {
        return Ok(None);
    }
    for common_name in collect_subject_values(tbs.subject(), OID_CN) {
        if host_matches(&common_name, name, flags) {
            return Ok(Some(common_name));
        }
    }
    Ok(None)
}

/// Checks an email address against the certificate's email SANs and subject
/// `emailAddress` attributes.
///
/// # Errors
///
/// Returns an error when the certificate cannot be decoded.
pub fn check_email(der: &[u8], email: &str, flags: CheckFlags) -> Result<bool, Error> {
    let certificate = parse_der_certificate(der)?;
    let tbs = certificate.tbs_certificate();
    let mut san_present = false;
    if let Ok(Some((_, names))) = tbs.get_extension::<SubjectAltName>() {
        for entry in &names.0 {
            if let GeneralName::Rfc822Name(pattern) = entry {
                san_present = true;
                if equal_email(pattern.as_str().as_bytes(), email.as_bytes()) {
                    return Ok(true);
                }
            }
        }
    }
    if (san_present && flags.subject != SubjectMode::Always) || flags.subject == SubjectMode::Never
    {
        return Ok(false);
    }
    Ok(collect_subject_values(tbs.subject(), OID_EMAIL_ADDRESS)
        .iter()
        .any(|pattern| equal_email(pattern.as_bytes(), email.as_bytes())))
}

/// Outcome of checking an IP address against a certificate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckIpResult {
    /// The certificate contains a matching `iPAddress` SAN entry.
    Match,
    /// No SAN entry matched.
    NoMatch,
    /// The input is not a valid IPv4 or IPv6 address.
    InvalidName,
}

/// Checks an IPv4 or IPv6 address against the certificate's IP SAN entries.
///
/// # Errors
///
/// Returns an error when the certificate cannot be decoded.
pub fn check_ip(der: &[u8], ip: &str) -> Result<CheckIpResult, Error> {
    if ip.contains('\0') || ip.contains('%') {
        return Ok(CheckIpResult::InvalidName);
    }
    let Ok(address) = ip.parse::<IpAddr>() else {
        return Ok(CheckIpResult::InvalidName);
    };
    let mut expected_buf = [0u8; 16];
    let expected: &[u8] = match address {
        IpAddr::V4(v4) => {
            expected_buf[..4].copy_from_slice(&v4.octets());
            &expected_buf[..4]
        }
        IpAddr::V6(v6) => {
            expected_buf.copy_from_slice(&v6.octets());
            &expected_buf
        }
    };
    let certificate = parse_der_certificate(der)?;
    if let Ok(Some((_, names))) = certificate
        .tbs_certificate()
        .get_extension::<SubjectAltName>()
    {
        for entry in &names.0 {
            if let GeneralName::IpAddress(bytes) = entry
                && bytes.as_bytes() == expected
            {
                return Ok(CheckIpResult::Match);
            }
        }
    }
    Ok(CheckIpResult::NoMatch)
}

/// Checks whether `other` could have issued this certificate by comparing
/// names, authority/subject key identifiers, and the issuer key usage.
///
/// # Errors
///
/// Returns an error when either certificate cannot be decoded.
pub fn check_issued(der: &[u8], other_der: &[u8]) -> Result<bool, Error> {
    let certificate = parse_der_certificate(der)?;
    let other = parse_der_certificate(other_der)?;
    let tbs = certificate.tbs_certificate();
    let other_tbs = other.tbs_certificate();
    if tbs.issuer() != other_tbs.subject() {
        return Ok(false);
    }
    let authority_key_id = tbs
        .get_extension::<AuthorityKeyIdentifier>()
        .ok()
        .flatten()
        .and_then(|(_, extension)| extension.key_identifier)
        .map(|id| id.as_bytes().to_vec());
    if let Some(authority_key_id) = authority_key_id {
        let subject_key_id = other_tbs
            .get_extension::<SubjectKeyIdentifier>()
            .ok()
            .flatten()
            .map(|(_, extension)| extension.0.as_bytes().to_vec());
        if subject_key_id.as_deref() != Some(authority_key_id.as_slice()) {
            return Ok(false);
        }
    }
    if let Ok(Some((_, key_usage))) = other_tbs.get_extension::<KeyUsage>()
        && !key_usage.key_cert_sign()
    {
        return Ok(false);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use der::Encode as _;

    use super::{
        CheckFlags, CheckIpResult, SubjectMode, check_email, check_host, check_ip, check_issued,
        decode_pem_certificate, encode_pem, parse_certificate, parse_certificate_input,
        signature_parts,
    };

    const SERVER_PEM: &[u8] = include_bytes!("../../../../tests/fixtures/tls/server.pem");
    const CA_PEM: &[u8] = include_bytes!("../../../../tests/fixtures/tls/ca.pem");

    #[test]
    fn parses_node_compatible_certificate_fields() {
        let server = parse_certificate_input(SERVER_PEM).expect("server certificate");
        assert_eq!(server.subject_text, "CN=127.0.0.1");
        assert_eq!(server.issuer_text, "CN=thinpack-test-ca");
        assert_eq!(server.valid_from, "Nov 16 18:04:29 2026 GMT");
        assert_eq!(server.valid_to, "Nov 13 18:04:29 2036 GMT");
        assert_eq!(
            server.serial_number,
            "5F2D1FA907589EFAC296D4520AC006FEED1A569D"
        );
        assert_eq!(
            server.fingerprint,
            "CA:98:97:63:96:4A:31:36:2E:B9:24:FB:51:54:74:F2:27:F2:A4:4E"
        );
        assert_eq!(
            server.subject_alt_name.as_deref(),
            Some("DNS:localhost, IP Address:127.0.0.1")
        );
        assert_eq!(server.ext_key_usage, ["1.3.6.1.5.5.7.3.1"]);
        assert_eq!(server.bits, Some(2048));
        assert_eq!(server.exponent.as_deref(), Some("0x10001"));
        assert_eq!(
            server.signature_algorithm.as_deref(),
            Some("sha256WithRSAEncryption")
        );
        assert_eq!(server.signature_algorithm_oid, "1.2.840.113549.1.1.11");
        assert_ne!(server.spki.len(), 0);
    }

    #[test]
    fn checks_host_email_ip_and_issuer() {
        let server_der = decode_pem(SERVER_PEM);
        let ca_der = decode_pem(CA_PEM);
        let server = parse_certificate(&server_der).expect("server certificate");
        let ca = parse_certificate(&ca_der).expect("ca certificate");
        let default = CheckFlags {
            subject: SubjectMode::Default,
            options: 0,
        };
        assert_eq!(
            check_host(&server_der, "localhost", default).expect("host"),
            Some("localhost".to_owned())
        );
        assert_eq!(
            check_host(&server_der, "127.0.0.1", default).expect("host"),
            None
        );
        assert_eq!(
            check_host(
                &server_der,
                "127.0.0.1",
                CheckFlags {
                    subject: SubjectMode::Always,
                    options: 0,
                }
            )
            .expect("host"),
            Some("127.0.0.1".to_owned())
        );
        assert_eq!(
            check_host(
                &server_der,
                "localhost",
                CheckFlags {
                    subject: SubjectMode::Never,
                    options: 0,
                }
            )
            .expect("host"),
            Some("localhost".to_owned())
        );
        assert!(!check_email(&server_der, "admin@example.com", default).expect("email"));
        assert_eq!(
            check_ip(&server_der, "127.0.0.1").expect("ip"),
            CheckIpResult::Match
        );
        assert_eq!(
            check_ip(&server_der, "127.0.0.2").expect("ip"),
            CheckIpResult::NoMatch
        );
        assert_eq!(
            check_ip(&server_der, "[::]").expect("ip"),
            CheckIpResult::InvalidName
        );
        assert!(check_issued(&server_der, &ca_der).expect("issued"));
        assert!(check_issued(&ca_der, &ca_der).expect("self issued"));
        assert!(!check_issued(&ca_der, &server_der).expect("not issued"));
        assert_ne!(server.spki.len(), 0);
        assert_ne!(ca.spki.len(), 0);
    }

    #[test]
    fn signature_parts_and_der_errors() {
        let server_der = decode_pem(SERVER_PEM);
        let parts = signature_parts(&server_der).expect("signature parts");
        assert_eq!(parts.signature_algorithm_oid, "1.2.840.113549.1.1.11");
        assert_ne!(parts.tbs_der.len(), 0);
        assert_eq!(parts.signature.len(), 256);
        let reencoded_tbs = super::parse_der_certificate(&server_der)
            .expect("der cert")
            .tbs_certificate()
            .to_der()
            .expect("tbs der");
        assert_eq!(parts.tbs_der, reencoded_tbs);
        let mut with_trailing = server_der.clone();
        with_trailing.extend_from_slice(&[0xde, 0xad]);
        assert_eq!(
            signature_parts(&with_trailing)
                .expect("trailing bytes")
                .tbs_der,
            reencoded_tbs
        );
        assert!(parse_certificate(b"not a certificate").is_err());
        assert!(
            parse_certificate_input(
                b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n"
            )
            .is_err()
        );

        let pem = super::encode_pem(&server_der);
        assert!(pem.starts_with("-----BEGIN CERTIFICATE-----\n"));
        assert!(pem.ends_with("-----END CERTIFICATE-----"));
        assert_eq!(pem.lines().nth(1).map(str::len), Some(72));
        assert!(pem.lines().all(|line| line.len() <= 72));
    }

    #[test]
    fn accepts_pem_base64_with_any_line_width() {
        let der = decode_pem(SERVER_PEM);
        let encoded: String = encode_pem(&der)
            .lines()
            .filter(|line| !line.starts_with("-----"))
            .collect();
        for width in [64, 72, 76, 80] {
            let mut pem = String::from("-----BEGIN CERTIFICATE-----\r\n");
            for line in encoded.as_bytes().chunks(width) {
                pem.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
                pem.push_str("\r\n");
            }
            pem.push_str("-----END CERTIFICATE-----\n");
            let certificate = parse_certificate_input(pem.as_bytes()).expect("parsed certificate");
            assert_eq!(&*certificate.raw, der.as_slice());
        }
    }

    fn decode_pem(input: &[u8]) -> Vec<u8> {
        decode_pem_certificate(input)
            .expect("pem")
            .expect("certificate block")
    }
}
