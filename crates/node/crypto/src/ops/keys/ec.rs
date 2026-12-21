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

/// The X9.62 domain parameters for each curve, in big-endian hex. Field elements are fixed
/// width (including leading zero bytes); integers are encoded by `der_integer_hex`.
struct ExplicitParameters {
    p: &'static str,
    a: &'static str,
    b: &'static str,
    seed: Option<&'static str>,
    gx: &'static str,
    gy: &'static str,
    n: &'static str,
}

const fn explicit_parameters(curve: Curve) -> ExplicitParameters {
    match curve {
        Curve::P256 => ExplicitParameters {
            p: "ffffffff00000001000000000000000000000000ffffffffffffffffffffffff",
            a: "ffffffff00000001000000000000000000000000fffffffffffffffffffffffc",
            b: "5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b",
            seed: Some("c49d360886e704936a6678e1139d26b7819f7e90"),
            gx: "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296",
            gy: "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5",
            n: "ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551",
        },
        Curve::P384 => ExplicitParameters {
            p: "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeffffffff0000000000000000ffffffff",
            a: "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeffffffff0000000000000000fffffffc",
            b: "b3312fa7e23ee7e4988e056be3f82d19181d9c6efe8141120314088f5013875ac656398d8a2ed19d2a85c8edd3ec2aef",
            seed: Some("a335926aa319a27a1d00896a6773a4827acdac73"),
            gx: "aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a385502f25dbf55296c3a545e3872760ab7",
            gy: "3617de4a96262c6f5d9e98bf9292dc29f8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f",
            n: "ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf581a0db248b0a77aecec196accc52973",
        },
        Curve::P521 => ExplicitParameters {
            p: "01ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
            a: "01fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffc",
            b: "0051953eb9618e1c9a1f929a21a0b68540eea2da725b99b315f3b8b489918ef109e156193951ec7e937b1652c0bd3bb1bf073573df883d2c34f1ef451fd46b503f00",
            seed: Some("d09e8800291cb85396cc6717393284aaa0da64ba"),
            gx: "00c6858e06b70404e9cd9e3ecb662395b4429c648139053fb521f828af606b4d3dbaa14b5e77efe75928fe1dc127a2ffa8de3348b3c1856a429bf97e7e31c2e5bd66",
            gy: "011839296a789a3bc0045c8a5fb42c7d1bd998f54449579b446817afbd17273e662c97ee72995ef42640c550b9013fad0761353c7086a272c24088be94769fd16650",
            n: "01fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffa51868783bf2f966b7fcc0148f709a5d03bb5c9b8899c47aebb6fb71e91386409",
        },
        Curve::Secp256k1 => ExplicitParameters {
            p: "fffffffffffffffffffffffffffffffffffffffffffffffffffffffefffffc2f",
            a: "0000000000000000000000000000000000000000000000000000000000000000",
            b: "0000000000000000000000000000000000000000000000000000000000000007",
            seed: None,
            gx: "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
            gy: "483ada7726a3c4655da4fbfc0e1108a8fd17b448a68554199c47d08ffb10d4b8",
            n: "fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141",
        },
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
    let prime = decode_hex(params.p)?;
    let a = decode_hex(params.a)?;
    let b = decode_hex(params.b)?;
    let gx = decode_hex(params.gx)?;
    let gy = decode_hex(params.gy)?;
    let order = decode_hex(params.n)?;
    let seed = params.seed.map(decode_hex).transpose()?;
    let mut base = Vec::with_capacity(1 + gx.len() + gy.len());
    base.push(4);
    base.extend_from_slice(&gx);
    base.extend_from_slice(&gy);
    let domain = EcDomainEncoder {
        field: EcFieldId {
            prime: UintRef::new(&prime).map_err(invalid_key)?,
        },
        curve: EcCurveEncoder {
            a: &a,
            b: &b,
            seed: seed.as_deref(),
        },
        base: &base,
        order: UintRef::new(&order).map_err(invalid_key)?,
    };
    domain.to_der().map_err(invalid_key)
}

#[cfg(test)]
fn curve_from_explicit(der: &[u8]) -> Result<Curve, JsErrorBox> {
    let domain = EcDomainRef::from_der(der).map_err(|_| invalid_key("unsupported EC curve"))?;
    curve_from_domain(&domain)
}

fn curve_from_domain(domain: &EcDomainRef<'_>) -> Result<Curve, JsErrorBox> {
    let invalid = || invalid_key("unsupported EC curve");
    let field = domain.field.prime.as_bytes();
    let order = domain.order.as_bytes();
    let a = domain.curve.a.as_bytes();
    let b = domain.curve.b.as_bytes();
    let base = domain.base.as_bytes();
    let _ = domain.curve.seed;
    for curve in [Curve::P256, Curve::P384, Curve::P521, Curve::Secp256k1] {
        let params = explicit_parameters(curve);
        let expected_p = decode_hex(params.p).map_err(|_| invalid())?;
        let expected_n = decode_hex(params.n).map_err(|_| invalid())?;
        let expected_a = decode_hex(params.a).map_err(|_| invalid())?;
        let expected_b = decode_hex(params.b).map_err(|_| invalid())?;
        let gx = decode_hex(params.gx).map_err(|_| invalid())?;
        let gy = decode_hex(params.gy).map_err(|_| invalid())?;
        let mut expected_base = Vec::with_capacity(1 + gx.len() + gy.len());
        expected_base.push(4);
        expected_base.extend_from_slice(&gx);
        expected_base.extend_from_slice(&gy);
        if field == UintRef::new(&expected_p).map_err(|_| invalid())?.as_bytes()
            && order == UintRef::new(&expected_n).map_err(|_| invalid())?.as_bytes()
            && a == expected_a
            && b == expected_b
            && base == expected_base
        {
            return Ok(curve);
        }
    }
    Err(invalid())
}

fn decode_hex(hex: &str) -> Result<Vec<u8>, JsErrorBox> {
    let bytes = hex.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err(invalid_key("invalid hex constant"));
    }
    let nibble = |byte: u8| -> Result<u8, JsErrorBox> {
        match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            b'A'..=b'F' => Ok(byte - b'A' + 10),
            _ => Err(invalid_key("invalid hex constant")),
        }
    };
    let mut output = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        output.push((nibble(pair[0])? << 4) | nibble(pair[1])?);
    }
    Ok(output)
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
