//! Elliptic-curve key material over the `RustCrypto` curve crates.
//!
//! Only the key formats live here: signatures stay with ring, which already parses the PKCS#8
//! documents this module emits.

use der::Decode as _;
use der::Encode as _;
use der::asn1::ObjectIdentifier;
use getrandom::{SysRng, rand_core::UnwrapErr};
use p256::elliptic_curve::Generate as _;
use p256::elliptic_curve::sec1::ToSec1Point as _;
use p256::pkcs8::AssociatedOid as _;
use pkcs8::EncodePrivateKey as _;
use spki::EncodePublicKey as _;
use thinpack_ops::JsErrorBox;

use super::invalid_key;

pub(super) const ALGORITHM_OID: ObjectIdentifier = sec1::ALGORITHM_OID;

const P256_OID: ObjectIdentifier = p256::NistP256::OID;
const P384_OID: ObjectIdentifier = p384::NistP384::OID;
const P521_OID: ObjectIdentifier = p521::NistP521::OID;
const SECP256K1_OID: ObjectIdentifier = k256::Secp256k1::OID;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Curve {
    P256,
    P384,
    P521,
    Secp256k1,
}

impl Curve {
    pub(super) fn from_name(name: &str) -> Option<Self> {
        match name {
            "P-256" | "prime256v1" | "secp256r1" => Some(Self::P256),
            "P-384" | "secp384r1" => Some(Self::P384),
            "P-521" | "secp521r1" => Some(Self::P521),
            "secp256k1" => Some(Self::Secp256k1),
            _ => None,
        }
    }

    /// The name Node reports in `asymmetricKeyDetails.namedCurve`; these are OpenSSL's short
    /// names, not the JWK spelling.
    pub(super) const fn key_name(self) -> &'static str {
        match self {
            Self::P256 => "prime256v1",
            Self::P384 => "secp384r1",
            Self::P521 => "secp521r1",
            Self::Secp256k1 => "secp256k1",
        }
    }

    pub(super) fn from_jwk_name(name: &str) -> Option<Self> {
        match name {
            "P-256" => Some(Self::P256),
            "P-384" => Some(Self::P384),
            "P-521" => Some(Self::P521),
            "secp256k1" => Some(Self::Secp256k1),
            _ => None,
        }
    }

    pub(super) const fn jwk_name(self) -> &'static str {
        match self {
            Self::P256 => "P-256",
            Self::P384 => "P-384",
            Self::P521 => "P-521",
            Self::Secp256k1 => "secp256k1",
        }
    }

    const fn oid(self) -> ObjectIdentifier {
        match self {
            Self::P256 => P256_OID,
            Self::P384 => P384_OID,
            Self::P521 => P521_OID,
            Self::Secp256k1 => SECP256K1_OID,
        }
    }

    pub(super) const fn from_oid(oid: ObjectIdentifier) -> Option<Self> {
        match oid {
            P256_OID => Some(Self::P256),
            P384_OID => Some(Self::P384),
            P521_OID => Some(Self::P521),
            SECP256K1_OID => Some(Self::Secp256k1),
            _ => None,
        }
    }
}

pub(super) enum Private {
    P256(p256::SecretKey),
    P384(p384::SecretKey),
    P521(p521::SecretKey),
    Secp256k1(k256::SecretKey),
}

pub(super) enum Public {
    P256(p256::PublicKey),
    P384(p384::PublicKey),
    P521(p521::PublicKey),
    Secp256k1(k256::PublicKey),
}

macro_rules! dispatch_private {
    ($key:expr, |$inner:ident| $body:expr) => {
        match $key {
            Private::P256($inner) => $body,
            Private::P384($inner) => $body,
            Private::P521($inner) => $body,
            Private::Secp256k1($inner) => $body,
        }
    };
}

macro_rules! dispatch_public {
    ($key:expr, |$inner:ident| $body:expr) => {
        match $key {
            Public::P256($inner) => $body,
            Public::P384($inner) => $body,
            Public::P521($inner) => $body,
            Public::Secp256k1($inner) => $body,
        }
    };
}

pub(super) fn generate(curve: Curve) -> Private {
    let mut rng = UnwrapErr(SysRng);
    match curve {
        Curve::P256 => Private::P256(p256::SecretKey::generate_from_rng(&mut rng)),
        Curve::P384 => Private::P384(p384::SecretKey::generate_from_rng(&mut rng)),
        Curve::P521 => Private::P521(p521::SecretKey::generate_from_rng(&mut rng)),
        Curve::Secp256k1 => Private::Secp256k1(k256::SecretKey::generate_from_rng(&mut rng)),
    }
}

pub(super) fn parse_pkcs8_info(info: pkcs8::PrivateKeyInfoRef<'_>) -> Result<Private, JsErrorBox> {
    let oid = info.algorithm.parameters_oid().map_err(invalid_key)?;
    let curve = Curve::from_oid(oid).ok_or_else(|| invalid_key("unsupported EC curve"))?;
    match curve {
        Curve::P256 => p256::SecretKey::try_from(info).map(Private::P256),
        Curve::P384 => p384::SecretKey::try_from(info).map(Private::P384),
        Curve::P521 => p521::SecretKey::try_from(info).map(Private::P521),
        Curve::Secp256k1 => k256::SecretKey::try_from(info).map(Private::Secp256k1),
    }
    .map_err(invalid_key)
}

pub(super) fn parse_spki_info(
    info: &spki::SubjectPublicKeyInfoRef<'_>,
) -> Result<Public, JsErrorBox> {
    let oid = info.algorithm.parameters_oid().map_err(invalid_key)?;
    let curve = Curve::from_oid(oid).ok_or_else(|| invalid_key("unsupported EC curve"))?;
    match curve {
        Curve::P256 => p256::PublicKey::try_from(info).map(Public::P256),
        Curve::P384 => p384::PublicKey::try_from(info).map(Public::P384),
        Curve::P521 => p521::PublicKey::try_from(info).map(Public::P521),
        Curve::Secp256k1 => k256::PublicKey::try_from(info).map(Public::Secp256k1),
    }
    .map_err(invalid_key)
}

pub(super) fn parse_sec1(der: &[u8]) -> Option<Private> {
    let key = sec1::EcPrivateKey::from_der(der).ok()?;
    let curve = match &key.parameters {
        Some(sec1::EcParameters::NamedCurve(oid)) => Curve::from_oid(*oid)?,
        // Legacy keys may omit the curve parameters; the embedded public key still names the
        // curve, and a key without either is rejected rather than guessed.
        _ => return infer_curve(key.private_key, key.public_key),
    };
    parse_secret_key(
        curve,
        key.private_key,
        key.public_key,
        |message| invalid_key(message),
        "SEC1 public key does not match its private key",
    )
    .ok()
}

fn infer_curve(private: &[u8], public: Option<&[u8]>) -> Option<Private> {
    let public = public?;
    [Curve::P256, Curve::P384, Curve::P521, Curve::Secp256k1]
        .into_iter()
        .find_map(|curve| {
            parse_secret_key(
                curve,
                private,
                Some(public),
                |message| invalid_key(message),
                "SEC1 public key does not match its private key",
            )
            .ok()
        })
}

fn parse_secret_key(
    curve: Curve,
    private: &[u8],
    expected_public: Option<&[u8]>,
    make_error: fn(&str) -> JsErrorBox,
    mismatch_message: &str,
) -> Result<Private, JsErrorBox> {
    let key = match curve {
        Curve::P256 => p256::SecretKey::from_slice(private).map(Private::P256),
        Curve::P384 => p384::SecretKey::from_slice(private).map(Private::P384),
        Curve::P521 => p521::SecretKey::from_slice(private).map(Private::P521),
        Curve::Secp256k1 => k256::SecretKey::from_slice(private).map(Private::Secp256k1),
    }
    .map_err(|error| make_error(&error.to_string()))?;
    if let Some(expected) = expected_public
        && with_public_point(&public_key(&key), |actual| actual != expected)
    {
        return Err(make_error(mismatch_message));
    }
    Ok(key)
}

pub(super) const fn curve(key: &Private) -> Curve {
    match key {
        Private::P256(_) => Curve::P256,
        Private::P384(_) => Curve::P384,
        Private::P521(_) => Curve::P521,
        Private::Secp256k1(_) => Curve::Secp256k1,
    }
}

pub(super) const fn public_curve(key: &Public) -> Curve {
    match key {
        Public::P256(_) => Curve::P256,
        Public::P384(_) => Curve::P384,
        Public::P521(_) => Curve::P521,
        Public::Secp256k1(_) => Curve::Secp256k1,
    }
}

pub(super) fn public_key(key: &Private) -> Public {
    match key {
        Private::P256(key) => Public::P256(key.public_key()),
        Private::P384(key) => Public::P384(key.public_key()),
        Private::P521(key) => Public::P521(key.public_key()),
        Private::Secp256k1(key) => Public::Secp256k1(key.public_key()),
    }
}

pub(super) fn pkcs8_der(key: &Private) -> Result<Vec<u8>, JsErrorBox> {
    let document = dispatch_private!(key, |inner| inner.to_pkcs8_der()).map_err(invalid_key)?;
    Ok(document.as_bytes().to_vec())
}

pub(super) fn sec1_der(key: &Private) -> Result<Vec<u8>, JsErrorBox> {
    // `SecretKey::to_sec1_der` writes no curve parameters; OpenSSL (and Node) need the named
    // curve in the ECPrivateKey, so the wrapper is built here.
    let public = public_key(key);
    with_secret_bytes(key, |private| {
        with_public_point(&public, |public| {
            sec1::EcPrivateKey {
                private_key: private,
                parameters: Some(sec1::EcParameters::NamedCurve(curve(key).oid())),
                public_key: Some(public),
            }
            .to_der()
            .map_err(invalid_key)
        })
    })
}

pub(super) fn spki_der(key: &Public) -> Result<Vec<u8>, JsErrorBox> {
    let document = dispatch_public!(key, |inner| inner.to_public_key_der()).map_err(invalid_key)?;
    Ok(document.as_bytes().to_vec())
}

pub(super) fn with_secret_bytes<R>(key: &Private, f: impl FnOnce(&[u8]) -> R) -> R {
    dispatch_private!(key, |inner| f(&inner.to_bytes()))
}

pub(super) fn with_public_point<R>(key: &Public, f: impl FnOnce(&[u8]) -> R) -> R {
    dispatch_public!(key, |inner| f(inner.to_sec1_point(false).as_bytes()))
}

pub(super) fn from_jwk_private(
    curve: Curve,
    x: &[u8],
    y: &[u8],
    d: &[u8],
) -> Result<Private, JsErrorBox> {
    let point = affine_point(curve, x, y)?;
    parse_secret_key(
        curve,
        d,
        Some(&point),
        invalid_jwk,
        "JWK public key does not match its private key",
    )
}

pub(super) fn from_jwk_public(curve: Curve, x: &[u8], y: &[u8]) -> Result<Public, JsErrorBox> {
    let point = affine_point(curve, x, y)?;
    match curve {
        Curve::P256 => p256::PublicKey::from_sec1_bytes(&point).map(Public::P256),
        Curve::P384 => p384::PublicKey::from_sec1_bytes(&point).map(Public::P384),
        Curve::P521 => p521::PublicKey::from_sec1_bytes(&point).map(Public::P521),
        Curve::Secp256k1 => k256::PublicKey::from_sec1_bytes(&point).map(Public::Secp256k1),
    }
    .map_err(|error| invalid_jwk(&error.to_string()))
}

/// The uncompressed SEC1 point (`0x04 || X || Y`) for a JWK pair.
fn affine_point(curve: Curve, x: &[u8], y: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let coordinate = match curve {
        Curve::P256 | Curve::Secp256k1 => 32,
        Curve::P384 => 48,
        Curve::P521 => 66,
    };
    if x.len() != coordinate || y.len() != coordinate {
        return Err(invalid_jwk("JWK EC coordinates have the wrong length"));
    }
    let mut point = Vec::with_capacity(1 + 2 * coordinate);
    point.push(0x04);
    point.extend_from_slice(x);
    point.extend_from_slice(y);
    Ok(point)
}

pub(super) fn diffie_hellman(private: &Private, public: &Public) -> Result<Vec<u8>, JsErrorBox> {
    use p256::elliptic_curve::ecdh::diffie_hellman;

    let secret = match (private, public) {
        (Private::P256(private), Public::P256(public)) => {
            diffie_hellman(private.to_nonzero_scalar(), public.as_affine())
                .raw_secret_bytes()
                .to_vec()
        }
        (Private::P384(private), Public::P384(public)) => {
            diffie_hellman(private.to_nonzero_scalar(), public.as_affine())
                .raw_secret_bytes()
                .to_vec()
        }
        (Private::P521(private), Public::P521(public)) => {
            diffie_hellman(private.to_nonzero_scalar(), public.as_affine())
                .raw_secret_bytes()
                .to_vec()
        }
        (Private::Secp256k1(private), Public::Secp256k1(public)) => {
            diffie_hellman(private.to_nonzero_scalar(), public.as_affine())
                .raw_secret_bytes()
                .to_vec()
        }
        _ => {
            return Err(JsErrorBox::coded(
                "ERR_CRYPTO_INCOMPATIBLE_KEY",
                "Incompatible key types for Diffie-Hellman",
            ));
        }
    };
    Ok(secret)
}

fn invalid_jwk(message: &str) -> JsErrorBox {
    JsErrorBox::coded("ERR_CRYPTO_INVALID_JWK", message)
}
