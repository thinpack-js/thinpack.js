//! Elliptic-curve key material over the `RustCrypto` curve crates.
//!
//! Only the key formats live here: signatures stay with ring, which already parses the PKCS#8
//! documents this module emits. Named curves use the curve crates' encoders; explicit
//! parameters (`paramEncoding: 'explicit'`, Node.js `lib/internal/crypto/keygen.js`) use the
//! RFC 5480 / SEC 1 `SpecifiedECDomain` ASN.1 structure through the `der` crate with the standard
//! NIST/SEC curve parameters.

use der::asn1::{
    Any, AnyRef, BitString, BitStringRef, ContextSpecific, ContextSpecificRef, ObjectIdentifier,
    OctetString, OctetStringRef, UintRef,
};
use der::{
    Decode as _, DecodeValue, Encode as _, EncodeValue, Header, Length, Reader, Sequence, Tag,
    TagMode, TagNumber, Tagged as _, Writer,
};
use getrandom::{SysRng, rand_core::UnwrapErr};
use p256::elliptic_curve::Generate as _;
use p256::elliptic_curve::sec1::ToSec1Point as _;
use p256::pkcs8::AssociatedOid as _;
use pkcs8::{EncodePrivateKey as _, PrivateKeyInfoOwned};
use spki::{AlgorithmIdentifierOwned, EncodePublicKey as _, SubjectPublicKeyInfoOwned};
use thinpack_ops::JsErrorBox;

use super::invalid_key;

pub(super) const ALGORITHM_OID: ObjectIdentifier = sec1::ALGORITHM_OID;

const P256_OID: ObjectIdentifier = p256::NistP256::OID;
const P384_OID: ObjectIdentifier = p384::NistP384::OID;
const P521_OID: ObjectIdentifier = p521::NistP521::OID;
const SECP256K1_OID: ObjectIdentifier = k256::Secp256k1::OID;
const PRIME_FIELD_OID: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.1.1");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

    pub(super) fn from_oid(oid: ObjectIdentifier) -> Option<Self> {
        const TABLE: &[(ObjectIdentifier, Curve)] = &[
            (P256_OID, Curve::P256),
            (P384_OID, Curve::P384),
            (P521_OID, Curve::P521),
            (SECP256K1_OID, Curve::Secp256k1),
        ];
        let target = oid.as_bytes();
        TABLE
            .iter()
            .find_map(|(candidate, curve)| (candidate.as_bytes() == target).then_some(*curve))
    }
}

/// The X9.62 domain parameters for each curve, in big-endian bytes. Field elements are fixed
/// width (including leading zero bytes); `base` is the uncompressed SEC1 generator point.
struct ExplicitParameters {
    p: &'static [u8],
    a: &'static [u8],
    b: &'static [u8],
    seed: Option<&'static [u8]>,
    base: &'static [u8],
    n: &'static [u8],
}

const P256_PARAMS: ExplicitParameters = ExplicitParameters {
    p: &[
        0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff,
    ],
    a: &[
        0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xfc,
    ],
    b: &[
        0x5a, 0xc6, 0x35, 0xd8, 0xaa, 0x3a, 0x93, 0xe7, 0xb3, 0xeb, 0xbd, 0x55, 0x76, 0x98, 0x86,
        0xbc, 0x65, 0x1d, 0x06, 0xb0, 0xcc, 0x53, 0xb0, 0xf6, 0x3b, 0xce, 0x3c, 0x3e, 0x27, 0xd2,
        0x60, 0x4b,
    ],
    seed: Some(&[
        0xc4, 0x9d, 0x36, 0x08, 0x86, 0xe7, 0x04, 0x93, 0x6a, 0x66, 0x78, 0xe1, 0x13, 0x9d, 0x26,
        0xb7, 0x81, 0x9f, 0x7e, 0x90,
    ]),
    base: &[
        0x04, 0x6b, 0x17, 0xd1, 0xf2, 0xe1, 0x2c, 0x42, 0x47, 0xf8, 0xbc, 0xe6, 0xe5, 0x63, 0xa4,
        0x40, 0xf2, 0x77, 0x03, 0x7d, 0x81, 0x2d, 0xeb, 0x33, 0xa0, 0xf4, 0xa1, 0x39, 0x45, 0xd8,
        0x98, 0xc2, 0x96, 0x4f, 0xe3, 0x42, 0xe2, 0xfe, 0x1a, 0x7f, 0x9b, 0x8e, 0xe7, 0xeb, 0x4a,
        0x7c, 0x0f, 0x9e, 0x16, 0x2b, 0xce, 0x33, 0x57, 0x6b, 0x31, 0x5e, 0xce, 0xcb, 0xb6, 0x40,
        0x68, 0x37, 0xbf, 0x51, 0xf5,
    ],
    n: &[
        0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xbc, 0xe6, 0xfa, 0xad, 0xa7, 0x17, 0x9e, 0x84, 0xf3, 0xb9, 0xca, 0xc2, 0xfc, 0x63,
        0x25, 0x51,
    ],
};

const P384_PARAMS: ExplicitParameters = ExplicitParameters {
    p: &[
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xfe, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff,
        0xff, 0xff, 0xff,
    ],
    a: &[
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xfe, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff,
        0xff, 0xff, 0xfc,
    ],
    b: &[
        0xb3, 0x31, 0x2f, 0xa7, 0xe2, 0x3e, 0xe7, 0xe4, 0x98, 0x8e, 0x05, 0x6b, 0xe3, 0xf8, 0x2d,
        0x19, 0x18, 0x1d, 0x9c, 0x6e, 0xfe, 0x81, 0x41, 0x12, 0x03, 0x14, 0x08, 0x8f, 0x50, 0x13,
        0x87, 0x5a, 0xc6, 0x56, 0x39, 0x8d, 0x8a, 0x2e, 0xd1, 0x9d, 0x2a, 0x85, 0xc8, 0xed, 0xd3,
        0xec, 0x2a, 0xef,
    ],
    seed: Some(&[
        0xa3, 0x35, 0x92, 0x6a, 0xa3, 0x19, 0xa2, 0x7a, 0x1d, 0x00, 0x89, 0x6a, 0x67, 0x73, 0xa4,
        0x82, 0x7a, 0xcd, 0xac, 0x73,
    ]),
    base: &[
        0x04, 0xaa, 0x87, 0xca, 0x22, 0xbe, 0x8b, 0x05, 0x37, 0x8e, 0xb1, 0xc7, 0x1e, 0xf3, 0x20,
        0xad, 0x74, 0x6e, 0x1d, 0x3b, 0x62, 0x8b, 0xa7, 0x9b, 0x98, 0x59, 0xf7, 0x41, 0xe0, 0x82,
        0x54, 0x2a, 0x38, 0x55, 0x02, 0xf2, 0x5d, 0xbf, 0x55, 0x29, 0x6c, 0x3a, 0x54, 0x5e, 0x38,
        0x72, 0x76, 0x0a, 0xb7, 0x36, 0x17, 0xde, 0x4a, 0x96, 0x26, 0x2c, 0x6f, 0x5d, 0x9e, 0x98,
        0xbf, 0x92, 0x92, 0xdc, 0x29, 0xf8, 0xf4, 0x1d, 0xbd, 0x28, 0x9a, 0x14, 0x7c, 0xe9, 0xda,
        0x31, 0x13, 0xb5, 0xf0, 0xb8, 0xc0, 0x0a, 0x60, 0xb1, 0xce, 0x1d, 0x7e, 0x81, 0x9d, 0x7a,
        0x43, 0x1d, 0x7c, 0x90, 0xea, 0x0e, 0x5f,
    ],
    n: &[
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xc7, 0x63, 0x4d, 0x81, 0xf4, 0x37,
        0x2d, 0xdf, 0x58, 0x1a, 0x0d, 0xb2, 0x48, 0xb0, 0xa7, 0x7a, 0xec, 0xec, 0x19, 0x6a, 0xcc,
        0xc5, 0x29, 0x73,
    ],
};

const P521_PARAMS: ExplicitParameters = ExplicitParameters {
    p: &[
        0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    ],
    a: &[
        0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xfc,
    ],
    b: &[
        0x00, 0x51, 0x95, 0x3e, 0xb9, 0x61, 0x8e, 0x1c, 0x9a, 0x1f, 0x92, 0x9a, 0x21, 0xa0, 0xb6,
        0x85, 0x40, 0xee, 0xa2, 0xda, 0x72, 0x5b, 0x99, 0xb3, 0x15, 0xf3, 0xb8, 0xb4, 0x89, 0x91,
        0x8e, 0xf1, 0x09, 0xe1, 0x56, 0x19, 0x39, 0x51, 0xec, 0x7e, 0x93, 0x7b, 0x16, 0x52, 0xc0,
        0xbd, 0x3b, 0xb1, 0xbf, 0x07, 0x35, 0x73, 0xdf, 0x88, 0x3d, 0x2c, 0x34, 0xf1, 0xef, 0x45,
        0x1f, 0xd4, 0x6b, 0x50, 0x3f, 0x00,
    ],
    seed: Some(&[
        0xd0, 0x9e, 0x88, 0x00, 0x29, 0x1c, 0xb8, 0x53, 0x96, 0xcc, 0x67, 0x17, 0x39, 0x32, 0x84,
        0xaa, 0xa0, 0xda, 0x64, 0xba,
    ]),
    base: &[
        0x04, 0x00, 0xc6, 0x85, 0x8e, 0x06, 0xb7, 0x04, 0x04, 0xe9, 0xcd, 0x9e, 0x3e, 0xcb, 0x66,
        0x23, 0x95, 0xb4, 0x42, 0x9c, 0x64, 0x81, 0x39, 0x05, 0x3f, 0xb5, 0x21, 0xf8, 0x28, 0xaf,
        0x60, 0x6b, 0x4d, 0x3d, 0xba, 0xa1, 0x4b, 0x5e, 0x77, 0xef, 0xe7, 0x59, 0x28, 0xfe, 0x1d,
        0xc1, 0x27, 0xa2, 0xff, 0xa8, 0xde, 0x33, 0x48, 0xb3, 0xc1, 0x85, 0x6a, 0x42, 0x9b, 0xf9,
        0x7e, 0x7e, 0x31, 0xc2, 0xe5, 0xbd, 0x66, 0x01, 0x18, 0x39, 0x29, 0x6a, 0x78, 0x9a, 0x3b,
        0xc0, 0x04, 0x5c, 0x8a, 0x5f, 0xb4, 0x2c, 0x7d, 0x1b, 0xd9, 0x98, 0xf5, 0x44, 0x49, 0x57,
        0x9b, 0x44, 0x68, 0x17, 0xaf, 0xbd, 0x17, 0x27, 0x3e, 0x66, 0x2c, 0x97, 0xee, 0x72, 0x99,
        0x5e, 0xf4, 0x26, 0x40, 0xc5, 0x50, 0xb9, 0x01, 0x3f, 0xad, 0x07, 0x61, 0x35, 0x3c, 0x70,
        0x86, 0xa2, 0x72, 0xc2, 0x40, 0x88, 0xbe, 0x94, 0x76, 0x9f, 0xd1, 0x66, 0x50,
    ],
    n: &[
        0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xfa, 0x51, 0x86, 0x87, 0x83, 0xbf, 0x2f, 0x96, 0x6b, 0x7f, 0xcc, 0x01,
        0x48, 0xf7, 0x09, 0xa5, 0xd0, 0x3b, 0xb5, 0xc9, 0xb8, 0x89, 0x9c, 0x47, 0xae, 0xbb, 0x6f,
        0xb7, 0x1e, 0x91, 0x38, 0x64, 0x09,
    ],
};

const SECP256K1_PARAMS: ExplicitParameters = ExplicitParameters {
    p: &[
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xff, 0xff,
        0xfc, 0x2f,
    ],
    a: &[
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00,
    ],
    b: &[
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x07,
    ],
    seed: None,
    base: &[
        0x04, 0x79, 0xbe, 0x66, 0x7e, 0xf9, 0xdc, 0xbb, 0xac, 0x55, 0xa0, 0x62, 0x95, 0xce, 0x87,
        0x0b, 0x07, 0x02, 0x9b, 0xfc, 0xdb, 0x2d, 0xce, 0x28, 0xd9, 0x59, 0xf2, 0x81, 0x5b, 0x16,
        0xf8, 0x17, 0x98, 0x48, 0x3a, 0xda, 0x77, 0x26, 0xa3, 0xc4, 0x65, 0x5d, 0xa4, 0xfb, 0xfc,
        0x0e, 0x11, 0x08, 0xa8, 0xfd, 0x17, 0xb4, 0x48, 0xa6, 0x85, 0x54, 0x19, 0x9c, 0x47, 0xd0,
        0x8f, 0xfb, 0x10, 0xd4, 0xb8,
    ],
    n: &[
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xfe, 0xba, 0xae, 0xdc, 0xe6, 0xaf, 0x48, 0xa0, 0x3b, 0xbf, 0xd2, 0x5e, 0x8c, 0xd0, 0x36,
        0x41, 0x41,
    ],
};

const fn explicit_parameters(curve: Curve) -> ExplicitParameters {
    match curve {
        Curve::P256 => P256_PARAMS,
        Curve::P384 => P384_PARAMS,
        Curve::P521 => P521_PARAMS,
        Curve::Secp256k1 => SECP256K1_PARAMS,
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

/// Decode the `ECParameters` field of an `AlgorithmIdentifier`. Returns the curve and whether the
/// parameters were an explicit X9.62 domain parameter sequence rather than a named-curve OID.
pub(super) fn parse_algorithm_parameters(
    parameters: Option<AnyRef<'_>>,
) -> Result<(Curve, bool), JsErrorBox> {
    let params = parameters.ok_or_else(|| invalid_key("unsupported EC curve"))?;
    match params.tag() {
        Tag::ObjectIdentifier => {
            let oid = params
                .decode_as::<ObjectIdentifier>()
                .map_err(invalid_key)?;
            let curve = Curve::from_oid(oid).ok_or_else(|| invalid_key("unsupported EC curve"))?;
            Ok((curve, false))
        }
        Tag::Sequence => {
            let domain = params
                .decode_as::<EcDomainRef<'_>>()
                .map_err(|_| invalid_key("unsupported EC curve"))?;
            Ok((curve_from_domain(&domain)?, true))
        }
        _ => Err(invalid_key("unsupported EC curve")),
    }
}

pub(super) fn parse_pkcs8_info(
    info: pkcs8::PrivateKeyInfoRef<'_>,
) -> Result<(Private, bool), JsErrorBox> {
    let (curve, explicit) = parse_algorithm_parameters(info.algorithm.parameters)?;
    if explicit {
        let key = Sec1PrivateKeyRef::from_der(info.private_key.as_bytes()).map_err(invalid_key)?;
        let key = parse_secret_key(
            curve,
            key.private_key.as_bytes(),
            key.public_key.and_then(|bits| bits.as_bytes()),
            |message| invalid_key(message),
            "SEC1 public key does not match its private key",
        )?;
        return Ok((key, true));
    }
    let key = match curve {
        Curve::P256 => p256::SecretKey::try_from(info).map(Private::P256),
        Curve::P384 => p384::SecretKey::try_from(info).map(Private::P384),
        Curve::P521 => p521::SecretKey::try_from(info).map(Private::P521),
        Curve::Secp256k1 => k256::SecretKey::try_from(info).map(Private::Secp256k1),
    }
    .map_err(invalid_key)?;
    Ok((key, false))
}

pub(super) fn parse_spki_info(
    info: &spki::SubjectPublicKeyInfoRef<'_>,
) -> Result<(Public, bool), JsErrorBox> {
    let (curve, explicit) = parse_algorithm_parameters(info.algorithm.parameters)?;
    if explicit {
        let point = info.subject_public_key.raw_bytes();
        let key = match curve {
            Curve::P256 => p256::PublicKey::from_sec1_bytes(point).map(Public::P256),
            Curve::P384 => p384::PublicKey::from_sec1_bytes(point).map(Public::P384),
            Curve::P521 => p521::PublicKey::from_sec1_bytes(point).map(Public::P521),
            Curve::Secp256k1 => k256::PublicKey::from_sec1_bytes(point).map(Public::Secp256k1),
        }
        .map_err(|error| invalid_key(error.to_string()))?;
        return Ok((key, true));
    }
    let key = match curve {
        Curve::P256 => p256::PublicKey::try_from(info).map(Public::P256),
        Curve::P384 => p384::PublicKey::try_from(info).map(Public::P384),
        Curve::P521 => p521::PublicKey::try_from(info).map(Public::P521),
        Curve::Secp256k1 => k256::PublicKey::try_from(info).map(Public::Secp256k1),
    }
    .map_err(invalid_key)?;
    Ok((key, false))
}

enum EcParametersChoice<'a> {
    Named(ObjectIdentifier),
    Explicit(EcDomainRef<'a>),
}

/// SEC1 `ECPrivateKey` decoded through DER, including explicit curve parameters.
struct Sec1PrivateKeyRef<'a> {
    private_key: &'a OctetStringRef,
    parameters: Option<EcParametersChoice<'a>>,
    public_key: Option<BitStringRef<'a>>,
}

impl<'a> DecodeValue<'a> for Sec1PrivateKeyRef<'a> {
    type Error = der::Error;

    fn decode_value<R: Reader<'a>>(reader: &mut R, _header: Header) -> der::Result<Self> {
        let version = u8::decode(reader)?;
        if version != 1 {
            return Err(reader.error(Tag::Integer.value_error()));
        }
        let private_key: &'a OctetStringRef = reader.decode()?;
        let parameters = ContextSpecific::<AnyRef<'a>>::decode_explicit(reader, TagNumber(0))?
            .map(|field| {
                if field.value.tag() == Tag::Sequence {
                    field
                        .value
                        .decode_as::<EcDomainRef<'a>>()
                        .map(EcParametersChoice::Explicit)
                } else {
                    field
                        .value
                        .decode_as::<ObjectIdentifier>()
                        .map(EcParametersChoice::Named)
                }
            })
            .transpose()?;
        let public_key =
            reader.context_specific::<BitStringRef<'a>>(TagNumber(1), TagMode::Explicit)?;
        Ok(Self {
            private_key,
            parameters,
            public_key,
        })
    }
}

impl<'a> Sequence<'a> for Sec1PrivateKeyRef<'a> {}

struct Sec1ExplicitEncoder<'a> {
    private_key: &'a [u8],
    parameters: Any,
    public_key: &'a [u8],
}

impl EncodeValue for Sec1ExplicitEncoder<'_> {
    fn value_len(&self) -> der::Result<Length> {
        let version = 1u8.encoded_len()?;
        let private = OctetStringRef::new(self.private_key)?.encoded_len()?;
        let parameters = ContextSpecificRef {
            tag_number: TagNumber(0),
            tag_mode: TagMode::Explicit,
            value: &self.parameters,
        }
        .encoded_len()?;
        let public = BitStringRef::new(0, self.public_key)?;
        let public = ContextSpecificRef {
            tag_number: TagNumber(1),
            tag_mode: TagMode::Explicit,
            value: &public,
        }
        .encoded_len()?;
        version + private + parameters + public
    }

    fn encode_value(&self, writer: &mut impl Writer) -> der::Result<()> {
        1u8.encode(writer)?;
        OctetStringRef::new(self.private_key)?.encode(writer)?;
        ContextSpecificRef {
            tag_number: TagNumber(0),
            tag_mode: TagMode::Explicit,
            value: &self.parameters,
        }
        .encode(writer)?;
        let public = BitStringRef::new(0, self.public_key)?;
        ContextSpecificRef {
            tag_number: TagNumber(1),
            tag_mode: TagMode::Explicit,
            value: &public,
        }
        .encode(writer)?;
        Ok(())
    }
}

impl<'a> Sequence<'a> for Sec1ExplicitEncoder<'a> {}

pub(super) fn parse_sec1(der: &[u8]) -> Option<(Private, bool)> {
    let key = Sec1PrivateKeyRef::from_der(der).ok()?;
    let private = key.private_key.as_bytes();
    let public = key.public_key.and_then(|bits| bits.as_bytes());
    let (curve, explicit) = match key.parameters {
        Some(EcParametersChoice::Named(oid)) => (Curve::from_oid(oid)?, false),
        Some(EcParametersChoice::Explicit(domain)) => (curve_from_domain(&domain).ok()?, true),
        // Legacy keys may omit the curve parameters; the embedded public key still names the
        // curve, and a key without either is rejected rather than guessed.
        None => return infer_curve(private, public).map(|key| (key, false)),
    };
    parse_secret_key(
        curve,
        private,
        public,
        |message| invalid_key(message),
        "SEC1 public key does not match its private key",
    )
    .ok()
    .map(|key| (key, explicit))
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

pub(super) fn pkcs8_der(key: &Private, explicit: bool) -> Result<Vec<u8>, JsErrorBox> {
    if explicit {
        let public = public_key(key);
        let inner = with_secret_bytes(key, |private| {
            with_public_point(&public, |public| {
                sec1::EcPrivateKey {
                    private_key: private,
                    parameters: None,
                    public_key: Some(public),
                }
                .to_der()
            })
        })
        .map_err(invalid_key)?;
        let info = PrivateKeyInfoOwned::new(
            AlgorithmIdentifierOwned {
                oid: ALGORITHM_OID,
                parameters: explicit_parameters_any(curve(key))?,
            },
            OctetString::new(inner).map_err(invalid_key)?,
        );
        return info.to_der().map_err(invalid_key);
    }
    let document = dispatch_private!(key, |inner| inner.to_pkcs8_der()).map_err(invalid_key)?;
    Ok(document.as_bytes().to_vec())
}

pub(super) fn sec1_der(key: &Private, explicit: bool) -> Result<Vec<u8>, JsErrorBox> {
    // `SecretKey::to_sec1_der` writes no curve parameters; OpenSSL (and Node) need the curve in
    // the ECPrivateKey, so the wrapper is built here.
    let public = public_key(key);
    with_secret_bytes(key, |private| {
        with_public_point(&public, |public| {
            if explicit {
                let parameters =
                    Any::from_der(&encode_explicit_parameters(curve(key))?).map_err(invalid_key)?;
                return Sec1ExplicitEncoder {
                    private_key: private,
                    parameters,
                    public_key: public,
                }
                .to_der()
                .map_err(invalid_key);
            }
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

pub(super) fn spki_der(key: &Public, explicit: bool) -> Result<Vec<u8>, JsErrorBox> {
    if explicit {
        let point = with_public_point(key, <[u8]>::to_vec);
        let info = SubjectPublicKeyInfoOwned {
            algorithm: AlgorithmIdentifierOwned {
                oid: ALGORITHM_OID,
                parameters: explicit_parameters_any(public_curve(key))?,
            },
            subject_public_key: BitString::from_bytes(&point).map_err(invalid_key)?,
        };
        return info.to_der().map_err(invalid_key);
    }
    let document = dispatch_public!(key, |inner| inner.to_public_key_der()).map_err(invalid_key)?;
    Ok(document.as_bytes().to_vec())
}

fn explicit_parameters_any(curve: Curve) -> Result<Option<Any>, JsErrorBox> {
    let encoded = encode_explicit_parameters(curve)?;
    Any::from_der(&encoded).map(Some).map_err(invalid_key)
}

/// X9.62 `FieldID` (RFC 5480 / SEC 1) for a prime field.
struct EcFieldId<'a> {
    prime: UintRef<'a>,
}

impl<'a> DecodeValue<'a> for EcFieldId<'a> {
    type Error = der::Error;

    fn decode_value<R: Reader<'a>>(reader: &mut R, _header: Header) -> der::Result<Self> {
        let oid = ObjectIdentifier::decode(reader)?;
        if oid != PRIME_FIELD_OID {
            return Err(reader.error(Tag::ObjectIdentifier.value_error()));
        }
        Ok(Self {
            prime: UintRef::decode(reader)?,
        })
    }
}

impl EncodeValue for EcFieldId<'_> {
    fn value_len(&self) -> der::Result<Length> {
        let oid = PRIME_FIELD_OID.encoded_len()?;
        let prime = self.prime.encoded_len()?;
        oid + prime
    }

    fn encode_value(&self, writer: &mut impl Writer) -> der::Result<()> {
        PRIME_FIELD_OID.encode(writer)?;
        self.prime.encode(writer)
    }
}

impl<'a> Sequence<'a> for EcFieldId<'a> {}

/// X9.62 `Curve` fields for decoding explicit parameters.
struct EcCurveRef<'a> {
    a: &'a OctetStringRef,
    b: &'a OctetStringRef,
    seed: Option<BitStringRef<'a>>,
}

impl<'a> DecodeValue<'a> for EcCurveRef<'a> {
    type Error = der::Error;

    fn decode_value<R: Reader<'a>>(reader: &mut R, _header: Header) -> der::Result<Self> {
        let a: &'a OctetStringRef = reader.decode()?;
        let b: &'a OctetStringRef = reader.decode()?;
        let seed = Option::<BitStringRef<'a>>::decode(reader)?;
        Ok(Self { a, b, seed })
    }
}

impl<'a> Sequence<'a> for EcCurveRef<'a> {}

struct EcCurveEncoder<'a> {
    a: &'a [u8],
    b: &'a [u8],
    seed: Option<&'a [u8]>,
}

impl EncodeValue for EcCurveEncoder<'_> {
    fn value_len(&self) -> der::Result<Length> {
        let a = OctetStringRef::new(self.a)?.encoded_len()?;
        let b = OctetStringRef::new(self.b)?.encoded_len()?;
        let seed = match self.seed {
            Some(seed) => BitStringRef::new(0, seed)?.encoded_len()?,
            None => Length::ZERO,
        };
        a + b + seed
    }

    fn encode_value(&self, writer: &mut impl Writer) -> der::Result<()> {
        OctetStringRef::new(self.a)?.encode(writer)?;
        OctetStringRef::new(self.b)?.encode(writer)?;
        if let Some(seed) = self.seed {
            BitStringRef::new(0, seed)?.encode(writer)?;
        }
        Ok(())
    }
}

impl<'a> Sequence<'a> for EcCurveEncoder<'a> {}

/// X9.62 `SpecifiedECDomain` for decoding explicit parameters.
struct EcDomainRef<'a> {
    field: EcFieldId<'a>,
    curve: EcCurveRef<'a>,
    base: &'a OctetStringRef,
    order: UintRef<'a>,
}

impl<'a> DecodeValue<'a> for EcDomainRef<'a> {
    type Error = der::Error;

    fn decode_value<R: Reader<'a>>(reader: &mut R, _header: Header) -> der::Result<Self> {
        let version = u8::decode(reader)?;
        if version != 1 {
            return Err(reader.error(Tag::Integer.value_error()));
        }
        let field = EcFieldId::decode(reader)?;
        let curve = EcCurveRef::decode(reader)?;
        let base: &'a OctetStringRef = reader.decode()?;
        let order = UintRef::decode(reader)?;
        // Optional cofactor and hash algorithm; both are decoded so trailing data is rejected.
        let _cofactor = Option::<UintRef<'a>>::decode(reader)?;
        let _hash = Option::<AnyRef<'a>>::decode(reader)?;
        Ok(Self {
            field,
            curve,
            base,
            order,
        })
    }
}

impl<'a> Sequence<'a> for EcDomainRef<'a> {}

struct EcDomainEncoder<'a> {
    field: EcFieldId<'a>,
    curve: EcCurveEncoder<'a>,
    base: &'a [u8],
    order: UintRef<'a>,
}

impl EncodeValue for EcDomainEncoder<'_> {
    fn value_len(&self) -> der::Result<Length> {
        let version = 1u8.encoded_len()?;
        let field = self.field.encoded_len()?;
        let curve = self.curve.encoded_len()?;
        let base = OctetStringRef::new(self.base)?.encoded_len()?;
        let order = self.order.encoded_len()?;
        let cofactor = 1u8.encoded_len()?;
        version + field + curve + base + order + cofactor
    }

    fn encode_value(&self, writer: &mut impl Writer) -> der::Result<()> {
        1u8.encode(writer)?;
        self.field.encode(writer)?;
        self.curve.encode(writer)?;
        OctetStringRef::new(self.base)?.encode(writer)?;
        self.order.encode(writer)?;
        1u8.encode(writer)?;
        Ok(())
    }
}

impl<'a> Sequence<'a> for EcDomainEncoder<'a> {}

fn encode_explicit_parameters(curve: Curve) -> Result<Vec<u8>, JsErrorBox> {
    let params = explicit_parameters(curve);
    let domain = EcDomainEncoder {
        field: EcFieldId {
            prime: UintRef::new(params.p).map_err(invalid_key)?,
        },
        curve: EcCurveEncoder {
            a: params.a,
            b: params.b,
            seed: params.seed,
        },
        base: params.base,
        order: UintRef::new(params.n).map_err(invalid_key)?,
    };
    domain.to_der().map_err(invalid_key)
}

#[cfg(test)]
fn curve_from_explicit(der: &[u8]) -> Result<Curve, JsErrorBox> {
    let domain = EcDomainRef::from_der(der).map_err(|_| invalid_key("unsupported EC curve"))?;
    curve_from_domain(&domain)
}

fn curve_from_domain(domain: &EcDomainRef<'_>) -> Result<Curve, JsErrorBox> {
    let field = domain.field.prime.as_bytes();
    let order = domain.order.as_bytes();
    let a = domain.curve.a.as_bytes();
    let b = domain.curve.b.as_bytes();
    let base = domain.base.as_bytes();
    let _ = domain.curve.seed;
    for curve in [Curve::P256, Curve::P384, Curve::P521, Curve::Secp256k1] {
        let params = explicit_parameters(curve);
        if field == params.p
            && order == params.n
            && a == params.a
            && b == params.b
            && base == params.base
        {
            return Ok(curve);
        }
    }
    Err(invalid_key("unsupported EC curve"))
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

#[cfg(test)]
mod explicit_tests {
    use super::{Curve, curve_from_explicit, encode_explicit_parameters};

    #[test]
    fn explicit_parameters_roundtrip() {
        for curve in [Curve::P256, Curve::P384, Curve::P521, Curve::Secp256k1] {
            let encoded = encode_explicit_parameters(curve).expect("encode explicit parameters");
            let decoded = curve_from_explicit(&encoded).expect("decode explicit parameters");
            assert_eq!(decoded, curve);
        }
    }
}
