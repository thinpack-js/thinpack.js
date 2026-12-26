//! Node's `KeyObject` surface over `RustCrypto` key material.
//!
//! Private keys are stored as PKCS#8 DER and public keys as SPKI DER, the same contract the
//! previous OpenSSL implementation used: the signing ops hand those bytes to ring, and the JS
//! side only ever sees the normalized DER plus the asymmetric-key metadata.
//!
//! RSA, EC, Ed25519 and X25519 are implemented; DSA, DH, Ed448 and X448 are not available in
//! this build and report `ERR_CRYPTO_OPERATION_FAILED` instead of pulling a second crypto
//! library in.

use std::fmt::Display;

use der::asn1::ObjectIdentifier;
use thinpack_ops::serde::ser::SerializeStruct as _;
use thinpack_ops::serde::{Deserialize, Serialize, Serializer};
use thinpack_ops::{JsBuffer, JsErrorBox, op2};

use super::{ShaDigest, blocking, invalid_digest};

mod ec;
mod jwk;
mod okp;
mod pem;
mod rsa;

pub(super) use rsa::{PssRestrictions, parse_pss_restrictions};

/// Flat wire representation for `op_crypto_generate_key_pair*` to avoid serde's
/// internally-tagged `Content` buffering deserializer.
#[derive(Deserialize)]
#[serde(crate = "thinpack_ops::serde", rename_all = "camelCase")]
struct KeyGenerationInput {
    r#type: String,
    #[serde(default)]
    bits: Option<u32>,
    #[serde(default)]
    exponent: Option<u32>,
    #[serde(default)]
    hash_algorithm: Option<String>,
    #[serde(default)]
    mgf1_hash_algorithm: Option<String>,
    #[serde(default)]
    salt_length: Option<u32>,
    #[serde(default)]
    curve: Option<String>,
    #[serde(default)]
    explicit: Option<bool>,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    prime: Option<Vec<u8>>,
    #[serde(default)]
    generator: Option<u32>,
}

enum KeyGeneration {
    Rsa {
        bits: u32,
        exponent: u32,
    },
    RsaPss {
        bits: u32,
        exponent: u32,
        hash_algorithm: Option<String>,
        mgf1_hash_algorithm: Option<String>,
        salt_length: Option<u32>,
    },
    Dsa {
        bits: u32,
    },
    Ec {
        curve: String,
        explicit: bool,
    },
    Ed25519,
    Ed448,
    X25519,
    X448,
    Dh {
        group: Option<String>,
        bits: Option<u32>,
        prime: Option<Vec<u8>>,
        generator: u32,
    },
}

impl TryFrom<KeyGenerationInput> for KeyGeneration {
    type Error = JsErrorBox;

    fn try_from(input: KeyGenerationInput) -> Result<Self, Self::Error> {
        let missing = |field: &str| JsErrorBox::type_error(format!("missing field `{field}`"));
        match input.r#type.as_str() {
            "rsa" => Ok(Self::Rsa {
                bits: input.bits.ok_or_else(|| missing("bits"))?,
                exponent: input.exponent.ok_or_else(|| missing("exponent"))?,
            }),
            "rsa-pss" => Ok(Self::RsaPss {
                bits: input.bits.ok_or_else(|| missing("bits"))?,
                exponent: input.exponent.ok_or_else(|| missing("exponent"))?,
                hash_algorithm: input.hash_algorithm,
                mgf1_hash_algorithm: input.mgf1_hash_algorithm,
                salt_length: input.salt_length,
            }),
            "dsa" => Ok(Self::Dsa {
                bits: input.bits.ok_or_else(|| missing("bits"))?,
            }),
            "ec" => Ok(Self::Ec {
                curve: input.curve.ok_or_else(|| missing("curve"))?,
                explicit: input.explicit.ok_or_else(|| missing("explicit"))?,
            }),
            "ed25519" => Ok(Self::Ed25519),
            "ed448" => Ok(Self::Ed448),
            "x25519" => Ok(Self::X25519),
            "x448" => Ok(Self::X448),
            "dh" => Ok(Self::Dh {
                group: input.group,
                bits: input.bits,
                prime: input.prime,
                generator: input.generator.ok_or_else(|| missing("generator"))?,
            }),
            other => Err(JsErrorBox::type_error(format!("unknown variant `{other}`"))),
        }
    }
}

#[derive(Clone, Copy)]
enum KeyKind {
    Rsa,
    RsaPss,
    Ec,
    Ed25519,
    X25519,
}

impl KeyKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Rsa => "rsa",
            Self::RsaPss => "rsa-pss",
            Self::Ec => "ec",
            Self::Ed25519 => "ed25519",
            Self::X25519 => "x25519",
        }
    }

    fn from_algorithm_oid(oid: &ObjectIdentifier) -> Option<Self> {
        const TABLE: &[(ObjectIdentifier, KeyKind)] = &[
            (rsa::RSA_ENCRYPTION, KeyKind::Rsa),
            (rsa::RSA_PSS, KeyKind::RsaPss),
            (ec::ALGORITHM_OID, KeyKind::Ec),
            (okp::ED25519, KeyKind::Ed25519),
            (okp::X25519, KeyKind::X25519),
        ];
        let target = oid.as_bytes();
        TABLE
            .iter()
            .find_map(|(candidate, kind)| (candidate.as_bytes() == target).then_some(*kind))
    }
}

enum PrivateKey {
    Rsa(rsa::Private),
    Ec { key: ec::Private, explicit: bool },
    Ed25519(ed25519_dalek::SigningKey),
    X25519(x25519_dalek::StaticSecret),
}

enum PublicKey {
    Rsa(rsa::Public),
    Ec { key: ec::Public, explicit: bool },
    Ed25519(ed25519_dalek::VerifyingKey),
    X25519(x25519_dalek::PublicKey),
}

impl PrivateKey {
    const fn kind(&self) -> KeyKind {
        match self {
            Self::Rsa(key) if key.pss.is_some() => KeyKind::RsaPss,
            Self::Rsa(_) => KeyKind::Rsa,
            Self::Ec { .. } => KeyKind::Ec,
            Self::Ed25519(_) => KeyKind::Ed25519,
            Self::X25519(_) => KeyKind::X25519,
        }
    }

    fn details(&self) -> KeyDetails {
        match self {
            Self::Rsa(key) => KeyDetails::rsa(&key.key, key.pss.as_deref()),
            Self::Ec { key, .. } => KeyDetails::ec(ec::curve(key)),
            Self::Ed25519(_) | Self::X25519(_) => KeyDetails::default(),
        }
    }

    fn to_pkcs8_der(&self) -> Result<Vec<u8>, JsErrorBox> {
        match self {
            Self::Rsa(key) => rsa::pkcs8_der(key),
            Self::Ec { key, explicit } => ec::pkcs8_der(key, *explicit),
            Self::Ed25519(key) => okp::ed25519_private_der(key),
            Self::X25519(key) => okp::x25519_private_der(key),
        }
    }

    fn to_public(&self) -> PublicKey {
        match self {
            Self::Rsa(key) => PublicKey::Rsa(rsa::Public {
                key: key.key.to_public_key(),
                pss: key.pss.clone(),
            }),
            Self::Ec { key, explicit } => PublicKey::Ec {
                key: ec::public_key(key),
                explicit: *explicit,
            },
            Self::Ed25519(key) => PublicKey::Ed25519(key.verifying_key()),
            Self::X25519(key) => PublicKey::X25519(x25519_dalek::PublicKey::from(key)),
        }
    }
}

impl PublicKey {
    const fn kind(&self) -> KeyKind {
        match self {
            Self::Rsa(key) if key.pss.is_some() => KeyKind::RsaPss,
            Self::Rsa(_) => KeyKind::Rsa,
            Self::Ec { .. } => KeyKind::Ec,
            Self::Ed25519(_) => KeyKind::Ed25519,
            Self::X25519(_) => KeyKind::X25519,
        }
    }

    fn details(&self) -> KeyDetails {
        match self {
            Self::Rsa(key) => KeyDetails::rsa(&key.key, key.pss.as_deref()),
            Self::Ec { key, .. } => KeyDetails::ec(ec::public_curve(key)),
            Self::Ed25519(_) | Self::X25519(_) => KeyDetails::default(),
        }
    }

    fn to_spki_der(&self) -> Result<Vec<u8>, JsErrorBox> {
        match self {
            Self::Rsa(key) => rsa::spki_der(key),
            Self::Ec { key, explicit } => ec::spki_der(key, *explicit),
            Self::Ed25519(key) => okp::ed25519_public_der(key),
            Self::X25519(key) => okp::x25519_public_der(key),
        }
    }
}

struct KeyData {
    der: JsBuffer,
    kind: &'static str,
    details: KeyDetails,
}

impl Serialize for KeyData {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("KeyData", 8)?;
        state.serialize_field("der", &self.der)?;
        state.serialize_field("kind", self.kind)?;
        if let Some(value) = self.details.named_curve {
            state.serialize_field("namedCurve", value)?;
        }
        if let Some(value) = self.details.modulus_length {
            state.serialize_field("modulusLength", &value)?;
        }
        if let Some(value) = &self.details.public_exponent {
            state.serialize_field("publicExponent", value)?;
        }
        if let Some(value) = self.details.hash_algorithm {
            state.serialize_field("hashAlgorithm", value)?;
        }
        if let Some(value) = self.details.mgf1_hash_algorithm {
            state.serialize_field("mgf1HashAlgorithm", value)?;
        }
        if let Some(value) = self.details.salt_length {
            state.serialize_field("saltLength", &value)?;
        }
        state.end()
    }
}

#[derive(Default)]
struct KeyDetails {
    named_curve: Option<&'static str>,
    modulus_length: Option<u32>,
    public_exponent: Option<JsBuffer>,
    hash_algorithm: Option<&'static str>,
    mgf1_hash_algorithm: Option<&'static str>,
    salt_length: Option<u32>,
}

impl KeyDetails {
    fn rsa(key: &impl ::rsa::traits::PublicKeyParts, pss: Option<&[u8]>) -> Self {
        let mut details = Self {
            modulus_length: Some(rsa::modulus_length(key)),
            public_exponent: Some(rsa::public_exponent(key).into()),
            ..Self::default()
        };
        if let Some(parameters) = pss.filter(|parameters| !parameters.is_empty())
            && let Some((hash, mgf_hash, salt_length)) = rsa::pss_details(parameters)
        {
            details.hash_algorithm = hash;
            details.mgf1_hash_algorithm = mgf_hash;
            details.salt_length = Some(salt_length);
        }
        details
    }

    const fn ec(curve: ec::Curve) -> Self {
        Self {
            named_curve: Some(curve.key_name()),
            modulus_length: None,
            public_exponent: None,
            hash_algorithm: None,
            mgf1_hash_algorithm: None,
            salt_length: None,
        }
    }
}

impl KeyData {
    fn from_private(key: &PrivateKey) -> Result<Self, JsErrorBox> {
        Ok(Self {
            der: key.to_pkcs8_der()?.into(),
            kind: key.kind().as_str(),
            details: key.details(),
        })
    }

    fn from_public(key: &PublicKey) -> Result<Self, JsErrorBox> {
        Ok(Self {
            der: key.to_spki_der()?.into(),
            kind: key.kind().as_str(),
            details: key.details(),
        })
    }
}

#[derive(Serialize)]
#[serde(crate = "thinpack_ops::serde", rename_all = "camelCase")]
struct KeyPair {
    public_key: KeyData,
    private_key: KeyData,
}

fn generate(generation: KeyGeneration) -> Result<PrivateKey, JsErrorBox> {
    match generation {
        KeyGeneration::Rsa { bits, exponent } => {
            Ok(PrivateKey::Rsa(rsa::generate(bits, exponent, false, None)?))
        }
        KeyGeneration::RsaPss {
            bits,
            exponent,
            hash_algorithm,
            mgf1_hash_algorithm,
            salt_length,
        } => {
            let params = if hash_algorithm.is_some()
                || mgf1_hash_algorithm.is_some()
                || salt_length.is_some()
            {
                let hash = match hash_algorithm.as_deref() {
                    Some(name) => ShaDigest::parse(name).ok_or_else(|| invalid_digest(name))?,
                    None => ShaDigest::Sha1,
                };
                let mgf1_hash = match mgf1_hash_algorithm.as_deref() {
                    Some(name) => ShaDigest::parse(name).ok_or_else(|| invalid_digest(name))?,
                    None => hash,
                };
                let salt_len = salt_length.unwrap_or_else(|| {
                    u32::try_from(hash.digest_len()).expect("digest length fits in u32")
                });
                Some((hash, mgf1_hash, salt_len))
            } else {
                None
            };
            Ok(PrivateKey::Rsa(rsa::generate(
                bits, exponent, true, params,
            )?))
        }
        KeyGeneration::Ec { curve, explicit } => {
            let curve = ec::Curve::from_name(&curve).ok_or_else(|| {
                JsErrorBox::coded(
                    "ERR_CRYPTO_INVALID_CURVE",
                    format!("Invalid EC curve name: {curve}"),
                )
            })?;
            Ok(PrivateKey::Ec {
                key: ec::generate(curve),
                explicit,
            })
        }
        KeyGeneration::Ed25519 => Ok(PrivateKey::Ed25519(okp::generate_ed25519())),
        KeyGeneration::X25519 => Ok(PrivateKey::X25519(okp::generate_x25519())),
        // The RustCrypto curve/key crates that would cover these are either pre-release or
        // missing the ASN.1 wrappers Node needs; linking OpenSSL for them would give back the
        // 3.8 MiB this module just removed. Record them as gaps instead.
        KeyGeneration::Dsa { bits } => {
            let _ = bits;
            Err(unsupported("dsa"))
        }
        KeyGeneration::Ed448 => Err(unsupported("ed448")),
        KeyGeneration::X448 => Err(unsupported("x448")),
        KeyGeneration::Dh {
            group,
            bits,
            prime,
            generator,
        } => {
            let _ = (group, bits, prime, generator);
            Err(unsupported("dh"))
        }
    }
}

fn unsupported(name: &str) -> JsErrorBox {
    JsErrorBox::coded(
        "ERR_CRYPTO_OPERATION_FAILED",
        format!("{name} keys are not supported by this runtime"),
    )
}

fn generate_key_pair(generation: KeyGeneration) -> Result<KeyPair, JsErrorBox> {
    let key = generate(generation)?;
    let public = key.to_public();
    Ok(KeyPair {
        public_key: KeyData::from_public(&public)?,
        private_key: KeyData::from_private(&key)?,
    })
}

#[op2]
#[serde]
pub(super) fn op_crypto_generate_key_pair(
    #[serde] generation: KeyGenerationInput,
) -> Result<KeyPair, JsErrorBox> {
    generate_key_pair(KeyGeneration::try_from(generation)?)
}

#[op2(async(lazy))]
#[serde]
pub(super) async fn op_crypto_generate_key_pair_async(
    #[serde] generation: KeyGenerationInput,
) -> Result<KeyPair, JsErrorBox> {
    let generation = KeyGeneration::try_from(generation)?;
    blocking(move || generate_key_pair(generation)).await
}

fn parse_private_pkcs8(der: &[u8]) -> Result<PrivateKey, JsErrorBox> {
    let info = pkcs8::PrivateKeyInfoRef::try_from(der).map_err(invalid_key)?;
    match KeyKind::from_algorithm_oid(&info.algorithm.oid) {
        Some(KeyKind::Rsa) => rsa::parse_pkcs8_info(&info, false).map(PrivateKey::Rsa),
        Some(KeyKind::RsaPss) => rsa::parse_pkcs8_info(&info, true).map(PrivateKey::Rsa),
        Some(KeyKind::Ec) => {
            let (key, explicit) = ec::parse_pkcs8_info(info)?;
            Ok(PrivateKey::Ec { key, explicit })
        }
        Some(KeyKind::Ed25519) => okp::ed25519_parse_private_info(&info).map(PrivateKey::Ed25519),
        Some(KeyKind::X25519) => okp::x25519_parse_private_info(&info).map(PrivateKey::X25519),
        None => Err(invalid_key("unsupported private key")),
    }
}

fn parse_private_der(der: &[u8], passphrase: &[u8]) -> Result<PrivateKey, JsErrorBox> {
    if let Ok(key) = parse_private_pkcs8(der) {
        return Ok(key);
    }
    if let Some(key) = rsa::parse_pkcs1_private(der) {
        return Ok(PrivateKey::Rsa(key));
    }
    if let Some((key, explicit)) = ec::parse_sec1(der) {
        return Ok(PrivateKey::Ec { key, explicit });
    }
    parse_private_pkcs8(&pem::decrypt_pkcs8(der, passphrase)?)
}

fn read_private(
    format: &str,
    encoding: &str,
    key: &[u8],
    passphrase: &[u8],
) -> Result<PrivateKey, JsErrorBox> {
    if format == "pem" {
        let block = pem::pem_block(key)?;
        let label = block.label.as_str();
        let der = if block.has_dek_info() {
            if !matches!(label, "RSA PRIVATE KEY" | "EC PRIVATE KEY") {
                return Err(invalid_key(format!(
                    "encrypted PEM is not supported for `{label}`"
                )));
            }
            pem::decrypt_legacy(&block, passphrase)?
        } else {
            block.der
        };
        return match label {
            "PRIVATE KEY" => parse_private_pkcs8(&der),
            "ENCRYPTED PRIVATE KEY" => parse_private_pkcs8(&pem::decrypt_pkcs8(&der, passphrase)?),
            "RSA PRIVATE KEY" => rsa::parse_pkcs1_private(&der)
                .map(PrivateKey::Rsa)
                .ok_or_else(|| invalid_key("invalid RSA private key")),
            "EC PRIVATE KEY" => ec::parse_sec1(&der)
                .map(|(key, explicit)| PrivateKey::Ec { key, explicit })
                .ok_or_else(|| invalid_key("invalid EC private key")),
            other => Err(invalid_key(format!(
                "unsupported private key PEM label `{other}`"
            ))),
        };
    }

    match encoding {
        "pkcs8" => {
            if let Ok(key) = parse_private_pkcs8(key) {
                Ok(key)
            } else {
                parse_private_pkcs8(&pem::decrypt_pkcs8(key, passphrase)?)
            }
        }
        "pkcs1" => rsa::parse_pkcs1_private(key)
            .map(PrivateKey::Rsa)
            .ok_or_else(|| invalid_key("invalid RSA private key")),
        "sec1" => ec::parse_sec1(key)
            .map(|(key, explicit)| PrivateKey::Ec { key, explicit })
            .ok_or_else(|| invalid_key("invalid EC private key")),
        _ => parse_private_der(key, passphrase),
    }
}

fn parse_public_spki(der: &[u8]) -> Result<PublicKey, JsErrorBox> {
    let info = spki::SubjectPublicKeyInfoRef::try_from(der).map_err(invalid_key)?;
    match KeyKind::from_algorithm_oid(&info.algorithm.oid) {
        Some(KeyKind::Rsa) => rsa::parse_spki_info(&info, false).map(PublicKey::Rsa),
        Some(KeyKind::RsaPss) => rsa::parse_spki_info(&info, true).map(PublicKey::Rsa),
        Some(KeyKind::Ec) => {
            let (key, explicit) = ec::parse_spki_info(&info)?;
            Ok(PublicKey::Ec { key, explicit })
        }
        Some(KeyKind::Ed25519) => okp::ed25519_parse_public_info(&info).map(PublicKey::Ed25519),
        Some(KeyKind::X25519) => okp::x25519_parse_public_info(&info).map(PublicKey::X25519),
        None => Err(invalid_key("unsupported public key")),
    }
}

fn parse_public_der(der: &[u8]) -> Result<PublicKey, JsErrorBox> {
    if let Ok(key) = parse_public_spki(der) {
        return Ok(key);
    }
    if let Some(key) = rsa::parse_pkcs1_public(der) {
        return Ok(PublicKey::Rsa(key));
    }
    parse_certificate(der)
}

fn read_public(format: &str, encoding: &str, key: &[u8]) -> Result<PublicKey, JsErrorBox> {
    if format == "pem" {
        let block = pem::pem_block(key)?;
        if block.has_dek_info() {
            return Err(invalid_key("encrypted public key PEM is not supported"));
        }
        let label = block.label.as_str();
        let der = block.der;
        return match label {
            "PUBLIC KEY" => parse_public_spki(&der),
            "RSA PUBLIC KEY" => rsa::parse_pkcs1_public(&der)
                .map(PublicKey::Rsa)
                .ok_or_else(|| invalid_key("invalid RSA public key")),
            "CERTIFICATE" => parse_certificate(&der),
            other => Err(invalid_key(format!(
                "unsupported public key PEM label `{other}`"
            ))),
        };
    }

    match encoding {
        "pkcs1" => rsa::parse_pkcs1_public(key)
            .map(PublicKey::Rsa)
            .ok_or_else(|| invalid_key("invalid RSA public key")),
        "spki" => parse_public_spki(key),
        _ => parse_public_der(key),
    }
}

fn parse_certificate(der: &[u8]) -> Result<PublicKey, JsErrorBox> {
    let spki = thinpack_node_x509::certificate_spki_der(der).map_err(invalid_key)?;
    parse_public_spki(&spki)
}

/// RSA encryption/decryption ops only need the key material and whether the key carries PSS
/// restrictions, which OpenSSL refuses for these operations.
pub(super) fn rsa_private_key(der: &[u8]) -> Result<(::rsa::PrivateKey, bool), JsErrorBox> {
    match parse_private_pkcs8(der)? {
        PrivateKey::Rsa(key) => Ok((key.key, key.pss.is_some())),
        _ => Err(JsErrorBox::coded(
            "ERR_CRYPTO_OPERATION_FAILED",
            "RSA operation requires an RSA key",
        )),
    }
}

pub(super) fn rsa_public_key(der: &[u8]) -> Result<(::rsa::PublicKey, bool), JsErrorBox> {
    match parse_public_spki(der)? {
        PublicKey::Rsa(key) => Ok((key.key, key.pss.is_some())),
        _ => Err(JsErrorBox::coded(
            "ERR_CRYPTO_OPERATION_FAILED",
            "RSA operation requires an RSA key",
        )),
    }
}

pub(super) fn rsa_private_key_pss(
    der: &[u8],
) -> Result<(::rsa::PrivateKey, Option<rsa::PssRestrictions>), JsErrorBox> {
    match parse_private_pkcs8(der)? {
        PrivateKey::Rsa(key) => {
            let restrictions = key
                .pss
                .as_deref()
                .filter(|bytes| !bytes.is_empty())
                .and_then(rsa::parse_pss_restrictions);
            Ok((key.key, restrictions))
        }
        _ => Err(JsErrorBox::coded(
            "ERR_CRYPTO_OPERATION_FAILED",
            "RSA operation requires an RSA key",
        )),
    }
}

pub(super) fn rsa_public_key_pss(
    der: &[u8],
) -> Result<(::rsa::PublicKey, Option<rsa::PssRestrictions>), JsErrorBox> {
    match parse_public_spki(der)? {
        PublicKey::Rsa(key) => {
            let restrictions = key
                .pss
                .as_deref()
                .filter(|bytes| !bytes.is_empty())
                .and_then(rsa::parse_pss_restrictions);
            Ok((key.key, restrictions))
        }
        _ => Err(JsErrorBox::coded(
            "ERR_CRYPTO_OPERATION_FAILED",
            "RSA operation requires an RSA key",
        )),
    }
}

pub(super) fn rsa_pkcs1_public_key(der: &[u8]) -> Result<::rsa::PublicKey, JsErrorBox> {
    rsa::parse_pkcs1_public(der)
        .map(|key| key.key)
        .ok_or_else(|| invalid_key("invalid RSA public key"))
}

#[op2]
#[serde]
pub(super) fn op_crypto_import_key(
    #[string] kind: &str,
    #[string] format: &str,
    #[string] encoding: &str,
    #[buffer] key: &[u8],
    #[buffer] passphrase: &[u8],
) -> Result<KeyData, JsErrorBox> {
    import_key(kind, format, encoding, key, passphrase)
}

#[op2(async(lazy))]
#[serde]
pub(super) async fn op_crypto_import_key_async(
    #[string] kind: String,
    #[string] encoding: String,
    #[buffer(copy)] key: Vec<u8>,
) -> Result<KeyData, JsErrorBox> {
    blocking(move || import_key(&kind, "der", &encoding, &key, &[])).await
}

fn import_key(
    kind: &str,
    format: &str,
    encoding: &str,
    key: &[u8],
    passphrase: &[u8],
) -> Result<KeyData, JsErrorBox> {
    if kind == "private" {
        return KeyData::from_private(&read_private(format, encoding, key, passphrase)?);
    }

    if format == "pem" || !matches!(encoding, "pkcs8" | "sec1") {
        match read_public(format, encoding, key) {
            Ok(public) => return KeyData::from_public(&public),
            Err(error) if format == "der" && encoding == "spki" => return Err(error),
            Err(_) => {}
        }
    }
    let private = read_private(format, encoding, key, passphrase)?;
    KeyData::from_public(&private.to_public())
}

#[op2]
#[serde]
#[expect(
    clippy::needless_pass_by_value,
    reason = "#[op2] #[serde] parameters are owned"
)]
pub(super) fn op_crypto_import_jwk(
    #[string] kind: &str,
    #[serde] jwk: jwk::Jwk,
) -> Result<KeyData, JsErrorBox> {
    jwk::import(&jwk, kind == "private")
}

#[op2(async(lazy))]
#[serde]
pub(super) async fn op_crypto_import_jwk_async(
    #[string] kind: String,
    #[serde] jwk: jwk::Jwk,
) -> Result<KeyData, JsErrorBox> {
    let as_private = kind == "private";
    blocking(move || jwk::import(&jwk, as_private)).await
}

#[op2]
#[serde]
pub(super) fn op_crypto_export_jwk(
    #[string] kind: &str,
    #[buffer] der: &[u8],
) -> Result<jwk::Jwk, JsErrorBox> {
    if kind == "private" {
        jwk::export_private(&parse_private_pkcs8(der)?)
    } else {
        Ok(jwk::export_public(&parse_public_spki(der)?))
    }
}

/// Validates that a stored PKCS#8 DER buffer uses one of our canonical non-PSS algorithm OIDs
/// so PKCS#8 export can skip decoding and re-encoding key material (notably RSA CRT precompute).
fn is_canonical_private_pkcs8(der: &[u8]) -> Result<bool, JsErrorBox> {
    let info = pkcs8::PrivateKeyInfoRef::try_from(der).map_err(invalid_key)?;
    match KeyKind::from_algorithm_oid(&info.algorithm.oid) {
        Some(KeyKind::Rsa | KeyKind::RsaPss) => Ok(true),
        Some(KeyKind::Ed25519 | KeyKind::X25519) => {
            if info.algorithm.parameters.is_some() {
                Err(invalid_key("unsupported private key"))
            } else {
                Ok(true)
            }
        }
        Some(KeyKind::Ec) => {
            ec::parse_algorithm_parameters(info.algorithm.parameters)?;
            Ok(true)
        }
        None => Err(invalid_key("unsupported private key")),
    }
}

fn is_canonical_public_spki(der: &[u8]) -> Result<bool, JsErrorBox> {
    let info = spki::SubjectPublicKeyInfoRef::try_from(der).map_err(invalid_key)?;
    match KeyKind::from_algorithm_oid(&info.algorithm.oid) {
        Some(KeyKind::Rsa | KeyKind::RsaPss | KeyKind::Ed25519 | KeyKind::X25519) => Ok(true),
        Some(KeyKind::Ec) => {
            ec::parse_algorithm_parameters(info.algorithm.parameters)?;
            Ok(true)
        }
        None => Err(invalid_key("unsupported public key")),
    }
}

#[op2]
#[buffer]
pub(super) fn op_crypto_export_key(
    #[string] kind: &str,
    #[string] format: &str,
    #[string] encoding: &str,
    #[buffer] der: &[u8],
    #[string] cipher: &str,
    #[buffer] passphrase: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    export_key(kind, format, encoding, der, cipher, passphrase)
}

fn export_key(
    kind: &str,
    format: &str,
    encoding: &str,
    der: &[u8],
    cipher: &str,
    passphrase: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    let cipher = pem::parse_cipher(cipher)?;
    if kind == "private" {
        if matches!(encoding, "" | "pkcs8") && is_canonical_private_pkcs8(der)? {
            return export_pkcs8(format, der, cipher, passphrase);
        }
        export_private(
            &parse_private_pkcs8(der)?,
            format,
            encoding,
            cipher,
            passphrase,
        )
    } else {
        if encoding != "pkcs1" && is_canonical_public_spki(der)? {
            return pem::encode(format, "PUBLIC KEY", der);
        }
        export_public(&parse_public_spki(der)?, format, encoding)
    }
}

fn export_pkcs8(
    format: &str,
    der: &[u8],
    cipher: Option<pem::Cipher>,
    passphrase: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    match cipher {
        Some(cipher) => {
            let encrypted = pem::encrypted_pkcs8(der, cipher, passphrase)?;
            pem::encode(format, "ENCRYPTED PRIVATE KEY", &encrypted)
        }
        None => pem::encode(format, "PRIVATE KEY", der),
    }
}

fn export_private(
    key: &PrivateKey,
    format: &str,
    encoding: &str,
    cipher: Option<pem::Cipher>,
    passphrase: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    match encoding {
        "" | "pkcs8" => export_pkcs8(format, &key.to_pkcs8_der()?, cipher, passphrase),
        "pkcs1" => {
            let PrivateKey::Rsa(key) = key else {
                return Err(invalid_key("pkcs1 is only valid for RSA private keys"));
            };
            let der = rsa::pkcs1_private_der(&key.key)?;
            if let Some(cipher) = cipher {
                return pem::encrypt_legacy(format, "RSA PRIVATE KEY", &der, cipher, passphrase);
            }
            pem::encode(format, "RSA PRIVATE KEY", &der)
        }
        "sec1" => {
            let PrivateKey::Ec { key, explicit } = key else {
                return Err(invalid_key("sec1 is only valid for EC private keys"));
            };
            if let Some(cipher) = cipher {
                let der = ec::sec1_der(key, *explicit)?;
                return pem::encrypt_legacy(format, "EC PRIVATE KEY", &der, cipher, passphrase);
            }
            pem::encode(format, "EC PRIVATE KEY", &ec::sec1_der(key, *explicit)?)
        }
        other => Err(invalid_key(format!(
            "unsupported private key encoding `{other}`"
        ))),
    }
}

fn export_public(key: &PublicKey, format: &str, encoding: &str) -> Result<Vec<u8>, JsErrorBox> {
    match encoding {
        "pkcs1" => {
            let PublicKey::Rsa(key) = key else {
                return Err(invalid_key("pkcs1 is only valid for RSA public keys"));
            };
            pem::encode(format, "RSA PUBLIC KEY", &rsa::pkcs1_public_der(&key.key)?)
        }
        _ => pem::encode(format, "PUBLIC KEY", &key.to_spki_der()?),
    }
}

/// PKCS#8 keys that ring's parser cannot read directly (PSS algorithm identifiers and explicit
/// EC parameters) are rewritten to the equivalent canonical form before signing.
pub(super) fn normalize_private_key_der(der: &[u8]) -> Result<Option<Vec<u8>>, JsErrorBox> {
    let info = pkcs8::PrivateKeyInfoRef::try_from(der).map_err(invalid_key)?;
    if info.algorithm.oid == rsa::RSA_PSS {
        rsa::ring_pkcs8_der(&info).map(Some)
    } else if info.algorithm.oid == ec::ALGORITHM_OID {
        let (_, explicit) = ec::parse_algorithm_parameters(info.algorithm.parameters)?;
        if !explicit {
            return Ok(None);
        }
        let (key, _) = ec::parse_pkcs8_info(info)?;
        ec::pkcs8_der(&key, false).map(Some)
    } else {
        Ok(None)
    }
}

fn derive_secret(private: &[u8], public: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let private = parse_private_pkcs8(private)?;
    let public = parse_public_spki(public)?;
    match (&private, &public) {
        (PrivateKey::X25519(private), PublicKey::X25519(public)) => {
            let shared = private.diffie_hellman(public);
            if !shared.was_contributory() {
                return Err(JsErrorBox::coded(
                    "ERR_CRYPTO_OPERATION_FAILED",
                    "Invalid X25519 public key",
                ));
            }
            Ok(shared.to_bytes().to_vec())
        }
        (
            PrivateKey::Ec {
                key: private,
                explicit: _,
            },
            PublicKey::Ec {
                key: public,
                explicit: _,
            },
        ) => ec::diffie_hellman(private, public),
        _ => Err(JsErrorBox::coded(
            "ERR_CRYPTO_INCOMPATIBLE_KEY",
            "Incompatible key types for Diffie-Hellman",
        )),
    }
}

#[op2]
#[buffer]
pub(super) fn op_crypto_diffie_hellman(
    #[buffer] private: &[u8],
    #[buffer] public: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    derive_secret(private, public)
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_crypto_diffie_hellman_async(
    #[buffer] private: JsBuffer,
    #[buffer] public: JsBuffer,
) -> Result<Vec<u8>, JsErrorBox> {
    let private = private.into_vec();
    let public = public.into_vec();
    blocking(move || derive_secret(&private, &public)).await
}

fn invalid_key(error: impl Display) -> JsErrorBox {
    JsErrorBox::coded("ERR_CRYPTO_INVALID_KEY", error)
}

#[cfg(test)]
pub(super) fn generate_rsa_pair_for_test(
    bits: u32,
    pss_params: Option<(ShaDigest, ShaDigest, u32)>,
) -> (Vec<u8>, Vec<u8>) {
    let key = rsa::generate(bits, 65537, pss_params.is_some(), pss_params).expect("generate rsa");
    let key = PrivateKey::Rsa(key);
    let public = key.to_public();
    (
        key.to_pkcs8_der().expect("pkcs8"),
        public.to_spki_der().expect("spki"),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        KeyGeneration, derive_secret, export_key, generate_key_pair, import_key, jwk,
        parse_private_pkcs8, parse_public_spki,
    };

    #[test]
    fn ec_ed25519_x25519_roundtrip_der_pem_encrypted_and_jwk() {
        for generation in [
            KeyGeneration::Ec {
                curve: "prime256v1".to_owned(),
                explicit: false,
            },
            KeyGeneration::Ec {
                curve: "P-384".to_owned(),
                explicit: false,
            },
            KeyGeneration::Ec {
                curve: "secp256k1".to_owned(),
                explicit: false,
            },
            KeyGeneration::Ed25519,
            KeyGeneration::X25519,
        ] {
            let pair = generate_key_pair(generation).expect("generate key pair");
            let priv_der = pair.private_key.der.as_ref();
            let pub_der = pair.public_key.der.as_ref();

            // Fast-path DER/PEM passthrough matches stored DER
            assert_eq!(
                export_key("private", "der", "pkcs8", priv_der, "", &[]).expect("export pkcs8 der"),
                priv_der
            );
            assert_eq!(
                export_key("public", "der", "spki", pub_der, "", &[]).expect("export spki der"),
                pub_der
            );

            // Encrypted PKCS#8 PEM roundtrip
            let enc_pem = export_key(
                "private",
                "pem",
                "pkcs8",
                priv_der,
                "AES-256-CBC",
                b"secret",
            )
            .expect("export encrypted pem");
            let reimported =
                import_key("private", "pem", "", &enc_pem, b"secret").expect("reimport encrypted");
            assert_eq!(reimported.der.as_ref(), priv_der);

            // JWK roundtrip (uses base64ct + zero-clone coordinates)
            let priv_jwk = jwk::export_private(&parse_private_pkcs8(priv_der).expect("parse priv"))
                .expect("export priv jwk");
            let imported_priv = jwk::import(&priv_jwk, true).expect("import priv jwk");
            assert_eq!(imported_priv.der.as_ref(), priv_der);

            let pub_jwk = jwk::export_public(&parse_public_spki(pub_der).expect("parse pub"));
            let imported_pub = jwk::import(&pub_jwk, false).expect("import pub jwk");
            assert_eq!(imported_pub.der.as_ref(), pub_der);
        }
    }

    #[test]
    fn diffie_hellman_ec_and_x25519() {
        for generation in [
            || KeyGeneration::Ec {
                curve: "P-256".to_owned(),
                explicit: false,
            },
            || KeyGeneration::X25519,
        ] {
            let alice = generate_key_pair(generation()).expect("alice");
            let bob = generate_key_pair(generation()).expect("bob");
            let ab = derive_secret(&alice.private_key.der, &bob.public_key.der).expect("ab");
            let ba = derive_secret(&bob.private_key.der, &alice.public_key.der).expect("ba");
            assert_eq!(ab, ba);
        }
    }

    #[test]
    fn export_key_rejects_invalid_der() {
        assert!(export_key("private", "der", "pkcs8", b"garbage", "", &[]).is_err());
        assert!(export_key("public", "der", "spki", b"garbage", "", &[]).is_err());
    }

    #[test]
    fn rsa_pss_parameters_roundtrip_including_large_salt() {
        let pair = generate_key_pair(KeyGeneration::RsaPss {
            bits: 1024,
            exponent: 65537,
            hash_algorithm: Some("sha256".to_owned()),
            mgf1_hash_algorithm: Some("sha384".to_owned()),
            salt_length: Some(20),
        })
        .expect("generate rsa-pss");
        assert_eq!(pair.private_key.kind, "rsa-pss");
        assert_eq!(pair.private_key.details.hash_algorithm, Some("sha256"));
        assert_eq!(pair.private_key.details.mgf1_hash_algorithm, Some("sha384"));
        assert_eq!(pair.private_key.details.salt_length, Some(20));

        let reimported_priv = import_key("private", "der", "pkcs8", &pair.private_key.der, &[])
            .expect("reimport priv");
        assert_eq!(reimported_priv.details.hash_algorithm, Some("sha256"));
        assert_eq!(reimported_priv.details.mgf1_hash_algorithm, Some("sha384"));
        assert_eq!(reimported_priv.details.salt_length, Some(20));

        let reimported_pub =
            import_key("public", "der", "spki", &pair.public_key.der, &[]).expect("reimport pub");
        assert_eq!(reimported_pub.details.hash_algorithm, Some("sha256"));
        assert_eq!(reimported_pub.details.mgf1_hash_algorithm, Some("sha384"));
        assert_eq!(reimported_pub.details.salt_length, Some(20));

        // All defaults must emit an empty RSASSA-PSS-params SEQUENCE (30 00) and still report details.
        let defaults = generate_key_pair(KeyGeneration::RsaPss {
            bits: 1024,
            exponent: 65537,
            hash_algorithm: Some("sha1".to_owned()),
            mgf1_hash_algorithm: Some("sha1".to_owned()),
            salt_length: Some(20),
        })
        .expect("generate default rsa-pss");
        assert_eq!(defaults.private_key.details.hash_algorithm, Some("sha1"));
        assert_eq!(
            defaults.private_key.details.mgf1_hash_algorithm,
            Some("sha1")
        );
        assert_eq!(defaults.private_key.details.salt_length, Some(20));
        let spki = spki::SubjectPublicKeyInfoRef::try_from(defaults.public_key.der.as_ref())
            .expect("parse spki");
        assert_eq!(
            der::Encode::to_der(&spki.algorithm.parameters.expect("params present"))
                .expect("encode params"),
            [0x30, 0x00]
        );

        // Salt length > 255 must round-trip cleanly without u8 truncation.
        let large_salt = generate_key_pair(KeyGeneration::RsaPss {
            bits: 1024,
            exponent: 65537,
            hash_algorithm: None,
            mgf1_hash_algorithm: None,
            salt_length: Some(300),
        })
        .expect("generate large salt rsa-pss");
        assert_eq!(large_salt.private_key.details.hash_algorithm, Some("sha1"));
        assert_eq!(
            large_salt.private_key.details.mgf1_hash_algorithm,
            Some("sha1")
        );
        assert_eq!(large_salt.private_key.details.salt_length, Some(300));
        let reimported_large = import_key("public", "der", "spki", &large_salt.public_key.der, &[])
            .expect("reimport large salt");
        assert_eq!(reimported_large.details.salt_length, Some(300));
    }
}
