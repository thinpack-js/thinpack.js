//! RSA key material: PKCS#1 and PKCS#8, SPKI, JWK components and generation.
//!
//! RSA-PSS parameters are parsed and emitted directly against RFC 8017 Appendix A.2.3 using
//! `u32` salt lengths (`pkcs1::RsaPssParams` limits `salt_len` to `u8`, which truncates valid
//! OpenSSL/Node salt lengths > 255) rather than normalized to `rsaEncryption`.

use std::fmt::Display;

use der::asn1::{Any, AnyRef, BitString, ContextSpecificRef, ObjectIdentifier, OctetString};
use der::{
    DecodeValue, Encode as _, EncodeValue, Header, Length, Reader, Sequence, TagMode, TagNumber,
    Tagged as _, Writer,
};
use getrandom::SysRng;
use pkcs1::{DecodeRsaPrivateKey, EncodeRsaPrivateKey, EncodeRsaPublicKey, RsaPublicKeyRef};
use rsa::pkcs8::{
    EncodePrivateKey as _, PrivateKeyInfoOwned, der::Decode as _, spki::EncodePublicKey as _,
};
use rsa::traits::{PrivateKeyParts, PublicKeyParts};
use rsa::{BoxedUint, PrivateKey, PublicKey};
use spki::{
    AlgorithmIdentifier, AlgorithmIdentifierOwned, AlgorithmIdentifierRef,
    SubjectPublicKeyInfoOwned, SubjectPublicKeyInfoRef,
};
use thinpack_ops::JsErrorBox;

use super::super::ShaDigest;
use super::invalid_key;

pub(super) const RSA_ENCRYPTION: ObjectIdentifier = pkcs1::ALGORITHM_OID;
pub(super) const RSA_PSS: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.10");

const OID_SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.14.3.2.26");
const OID_SHA224: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.4");
const OID_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1");
const OID_SHA384: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.2");
const OID_SHA512: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.3");
const OID_MGF1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.8");
const PSS_DEFAULT_SALT_LEN: u32 = 20;

const SHA1_ALGORITHM_ID: AlgorithmIdentifierRef<'static> = AlgorithmIdentifierRef {
    oid: OID_SHA1,
    parameters: Some(AnyRef::NULL),
};

const MGF1_SHA1_ALGORITHM_ID: AlgorithmIdentifier<AlgorithmIdentifierRef<'static>> =
    AlgorithmIdentifier {
        oid: OID_MGF1,
        parameters: Some(SHA1_ALGORITHM_ID),
    };

#[derive(Clone, Copy, Debug)]
pub(in crate::ops) struct PssRestrictions {
    pub(in crate::ops) hash: Option<ShaDigest>,
    pub(in crate::ops) mgf1_hash: Option<ShaDigest>,
    pub(in crate::ops) salt_len: u32,
}

/// RFC 8017 Appendix A.2.3 `RSASSA-PSS-params` with full `u32` salt length support.
struct RsaPssParamsAsn1<'a> {
    hash: AlgorithmIdentifierRef<'a>,
    mask_gen: AlgorithmIdentifier<AlgorithmIdentifierRef<'a>>,
    salt_len: u32,
    trailer_field: pkcs1::TrailerField,
}

impl RsaPssParamsAsn1<'_> {
    const fn from_restrictions(hash: ShaDigest, mgf1_hash: ShaDigest, salt_len: u32) -> Self {
        Self {
            hash: AlgorithmIdentifierRef {
                oid: digest_oid(hash),
                parameters: Some(AnyRef::NULL),
            },
            mask_gen: AlgorithmIdentifier {
                oid: OID_MGF1,
                parameters: Some(AlgorithmIdentifierRef {
                    oid: digest_oid(mgf1_hash),
                    parameters: Some(AnyRef::NULL),
                }),
            },
            salt_len,
            trailer_field: pkcs1::TrailerField::BC,
        }
    }

    fn cs_hash(&self) -> Option<ContextSpecificRef<'_, AlgorithmIdentifierRef<'_>>> {
        (self.hash != SHA1_ALGORITHM_ID).then_some(ContextSpecificRef {
            tag_number: TagNumber(0),
            tag_mode: TagMode::Explicit,
            value: &self.hash,
        })
    }

    fn cs_mask_gen(
        &self,
    ) -> Option<ContextSpecificRef<'_, AlgorithmIdentifier<AlgorithmIdentifierRef<'_>>>> {
        (self.mask_gen != MGF1_SHA1_ALGORITHM_ID).then_some(ContextSpecificRef {
            tag_number: TagNumber(1),
            tag_mode: TagMode::Explicit,
            value: &self.mask_gen,
        })
    }

    const fn cs_salt_len(&self) -> Option<ContextSpecificRef<'_, u32>> {
        if self.salt_len == PSS_DEFAULT_SALT_LEN {
            None
        } else {
            Some(ContextSpecificRef {
                tag_number: TagNumber(2),
                tag_mode: TagMode::Explicit,
                value: &self.salt_len,
            })
        }
    }

    fn cs_trailer_field(&self) -> Option<ContextSpecificRef<'_, pkcs1::TrailerField>> {
        (self.trailer_field != pkcs1::TrailerField::BC).then_some(ContextSpecificRef {
            tag_number: TagNumber(3),
            tag_mode: TagMode::Explicit,
            value: &self.trailer_field,
        })
    }
}

impl<'a> DecodeValue<'a> for RsaPssParamsAsn1<'a> {
    type Error = der::Error;

    fn decode_value<R: Reader<'a>>(reader: &mut R, _header: Header) -> der::Result<Self> {
        Ok(Self {
            hash: reader
                .context_specific(TagNumber(0), TagMode::Explicit)?
                .unwrap_or(SHA1_ALGORITHM_ID),
            mask_gen: reader
                .context_specific(TagNumber(1), TagMode::Explicit)?
                .unwrap_or(MGF1_SHA1_ALGORITHM_ID),
            salt_len: reader
                .context_specific(TagNumber(2), TagMode::Explicit)?
                .unwrap_or(PSS_DEFAULT_SALT_LEN),
            trailer_field: reader
                .context_specific(TagNumber(3), TagMode::Explicit)?
                .unwrap_or_default(),
        })
    }
}

impl EncodeValue for RsaPssParamsAsn1<'_> {
    fn value_len(&self) -> der::Result<Length> {
        self.cs_hash().encoded_len()?
            + self.cs_mask_gen().encoded_len()?
            + self.cs_salt_len().encoded_len()?
            + self.cs_trailer_field().encoded_len()?
    }

    fn encode_value(&self, writer: &mut impl Writer) -> der::Result<()> {
        self.cs_hash().encode(writer)?;
        self.cs_mask_gen().encode(writer)?;
        self.cs_salt_len().encode(writer)?;
        self.cs_trailer_field().encode(writer)?;
        Ok(())
    }
}

impl<'a> Sequence<'a> for RsaPssParamsAsn1<'a> {}

const fn digest_oid(digest: ShaDigest) -> ObjectIdentifier {
    match digest {
        ShaDigest::Sha1 => OID_SHA1,
        ShaDigest::Sha224 => OID_SHA224,
        ShaDigest::Sha256 => OID_SHA256,
        ShaDigest::Sha384 => OID_SHA384,
        ShaDigest::Sha512 => OID_SHA512,
    }
}

fn digest_from_oid(oid: ObjectIdentifier) -> Option<ShaDigest> {
    const TABLE: &[(ObjectIdentifier, ShaDigest)] = &[
        (OID_SHA1, ShaDigest::Sha1),
        (OID_SHA224, ShaDigest::Sha224),
        (OID_SHA256, ShaDigest::Sha256),
        (OID_SHA384, ShaDigest::Sha384),
        (OID_SHA512, ShaDigest::Sha512),
    ];
    let target = oid.as_bytes();
    TABLE
        .iter()
        .find_map(|(candidate, digest)| (candidate.as_bytes() == target).then_some(*digest))
}

fn encode_pss_params(
    hash: ShaDigest,
    mgf1_hash: ShaDigest,
    salt_len: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    RsaPssParamsAsn1::from_restrictions(hash, mgf1_hash, salt_len)
        .to_der()
        .map_err(invalid_key)
}

/// The largest modulus the JWK path accepts; Node leaves this to OpenSSL, and a bound keeps
/// a hostile JWK from turning into an unbounded allocation.
const MAX_MODULUS_BITS: u16 = 16_384;

pub(super) struct Private {
    pub(super) key: PrivateKey,
    /// `None` for rsaEncryption; `Some(params)` for id-RSASSA-PSS, where an empty vector means
    /// the `AlgorithmIdentifier` carried no parameters at all.
    pub(super) pss: Option<Vec<u8>>,
}

pub(super) struct Public {
    pub(super) key: PublicKey,
    pub(super) pss: Option<Vec<u8>>,
}

pub(super) fn generate(
    bits: u32,
    exponent: u32,
    pss: bool,
    pss_params: Option<(ShaDigest, ShaDigest, u32)>,
) -> Result<Private, JsErrorBox> {
    let bits = usize::try_from(bits)
        .map_err(|_| JsErrorBox::coded("ERR_OUT_OF_RANGE", "invalid modulus length"))?;
    let exponent = BoxedUint::from(exponent);
    let key = PrivateKey::new_with_exp(&mut SysRng, bits, exponent)
        .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_KEYGEN_FAILED", error))?;
    let pss = if pss {
        Some(match pss_params {
            Some((hash, mgf1_hash, salt_len)) => encode_pss_params(hash, mgf1_hash, salt_len)?,
            None => Vec::new(),
        })
    } else {
        None
    };
    finish(key, pss)
}

/// Parse an unencrypted PKCS#8 `PrivateKeyInfo` whose algorithm OID is `rsaEncryption` or
/// `id-RSASSA-PSS`, preserving the PSS parameters verbatim for export.
pub(super) fn parse_pkcs8_info(
    info: &pkcs8::PrivateKeyInfoRef<'_>,
    pss: bool,
) -> Result<Private, JsErrorBox> {
    let key = PrivateKey::from_pkcs1_der(info.private_key.as_bytes()).map_err(invalid_key)?;
    let pss = if pss {
        Some(pss_parameters(info.algorithm.parameters)?)
    } else {
        None
    };
    finish(key, pss)
}

pub(super) fn parse_pkcs1_private(der: &[u8]) -> Option<Private> {
    PrivateKey::from_pkcs1_der(der)
        .ok()
        .and_then(|key| finish(key, None).ok())
}

pub(super) fn parse_spki_info(
    info: &SubjectPublicKeyInfoRef<'_>,
    pss: bool,
) -> Result<Public, JsErrorBox> {
    let key = decode_public_der(info.subject_public_key.raw_bytes())?;
    let pss = if pss {
        Some(pss_parameters(info.algorithm.parameters)?)
    } else {
        None
    };
    Ok(Public { key, pss })
}

fn pss_parameters(parameters: Option<AnyRef<'_>>) -> Result<Vec<u8>, JsErrorBox> {
    match parameters {
        None => Ok(Vec::new()),
        Some(parameters) if parameters.tag() == der::Tag::Sequence => {
            let der = parameters.to_der().map_err(invalid_key)?;
            RsaPssParamsAsn1::from_der(der.as_slice()).map_err(invalid_key)?;
            Ok(der)
        }
        Some(_) => Err(invalid_key("invalid RSA-PSS parameters")),
    }
}

pub(in crate::ops) fn parse_pss_restrictions(parameters: &[u8]) -> Option<PssRestrictions> {
    let params = RsaPssParamsAsn1::from_der(parameters).ok()?;
    let hash = digest_from_oid(params.hash.oid);
    let mgf1_hash = (params.mask_gen.oid == OID_MGF1)
        .then_some(params.mask_gen.parameters)
        .flatten()
        .and_then(|algorithm| digest_from_oid(algorithm.oid));
    Some(PssRestrictions {
        hash,
        mgf1_hash,
        salt_len: params.salt_len,
    })
}

/// Digest names matching OpenSSL's `asymmetricKeyDetails` reporting.
pub(super) fn pss_details(
    parameters: &[u8],
) -> Option<(Option<&'static str>, Option<&'static str>, u32)> {
    let restrictions = parse_pss_restrictions(parameters)?;
    Some((
        restrictions.hash.map(ShaDigest::as_str),
        restrictions.mgf1_hash.map(ShaDigest::as_str),
        restrictions.salt_len,
    ))
}

pub(super) fn parse_pkcs1_public(der: &[u8]) -> Option<Public> {
    decode_public_der(der)
        .ok()
        .map(|key| Public { key, pss: None })
}

/// Decode the PKCS#1 `RSAPublicKey` by hand: `PublicKey::from_pkcs1_der` goes through
/// `PublicKey::new`, which caps the modulus at 4096 bits, while the private and JWK paths
/// accept larger keys.
fn decode_public_der(der: &[u8]) -> Result<PublicKey, JsErrorBox> {
    let key = RsaPublicKeyRef::from_der(der).map_err(invalid_key)?;
    PublicKey::new_with_size_limits(
        BoxedUint::from_be_slice_vartime(key.modulus.as_bytes()),
        BoxedUint::from_be_slice_vartime(key.public_exponent.as_bytes()),
        PublicKey::MIN_SIZE..=usize::from(MAX_MODULUS_BITS),
    )
    .map_err(invalid_key)
}

fn finish(mut key: PrivateKey, pss: Option<Vec<u8>>) -> Result<Private, JsErrorBox> {
    key.validate()
        .and_then(|()| key.precompute())
        .map_err(invalid_key)?;
    Ok(Private { key, pss })
}

fn pss_any(parameters: Option<&[u8]>) -> Result<Option<Any>, JsErrorBox> {
    match parameters {
        Some(bytes) if !bytes.is_empty() => Any::from_der(bytes).map(Some).map_err(invalid_key),
        _ => Ok(None),
    }
}

pub(super) fn pkcs8_der(key: &Private) -> Result<Vec<u8>, JsErrorBox> {
    if key.pss.is_some() {
        let inner = pkcs1_private_der(&key.key)?;
        let info = PrivateKeyInfoOwned::new(
            AlgorithmIdentifierOwned {
                oid: RSA_PSS,
                parameters: pss_any(key.pss.as_deref())?,
            },
            OctetString::new(inner).map_err(invalid_key)?,
        );
        return info.to_der().map_err(invalid_key);
    }
    key.key
        .to_pkcs8_der()
        .map(|document| document.as_bytes().to_vec())
        .map_err(invalid_key)
}

pub(super) fn spki_der(key: &Public) -> Result<Vec<u8>, JsErrorBox> {
    if key.pss.is_some() {
        let inner = pkcs1_public_der(&key.key)?;
        let info = SubjectPublicKeyInfoOwned {
            algorithm: AlgorithmIdentifierOwned {
                oid: RSA_PSS,
                parameters: pss_any(key.pss.as_deref())?,
            },
            subject_public_key: BitString::from_bytes(&inner).map_err(invalid_key)?,
        };
        return info.to_der().map_err(invalid_key);
    }
    key.key
        .to_public_key_der()
        .map(|document| document.as_bytes().to_vec())
        .map_err(invalid_key)
}

/// Rewrite an id-RSASSA-PSS `PrivateKeyInfo` to the rsaEncryption form ring's parser requires.
pub(super) fn ring_pkcs8_der(info: &pkcs8::PrivateKeyInfoRef<'_>) -> Result<Vec<u8>, JsErrorBox> {
    let document = PrivateKeyInfoOwned::new(
        AlgorithmIdentifierOwned {
            oid: RSA_ENCRYPTION,
            parameters: Some(Any::from_der(&[0x05, 0x00]).map_err(invalid_key)?),
        },
        OctetString::new(info.private_key.as_bytes().to_vec()).map_err(invalid_key)?,
    );
    document.to_der().map_err(invalid_key)
}

pub(super) fn pkcs1_private_der(key: &PrivateKey) -> Result<Vec<u8>, JsErrorBox> {
    key.to_pkcs1_der()
        .map(|document| document.as_bytes().to_vec())
        .map_err(invalid_key)
}

pub(super) fn pkcs1_public_der(key: &PublicKey) -> Result<Vec<u8>, JsErrorBox> {
    key.to_pkcs1_der()
        .map(|document| document.as_bytes().to_vec())
        .map_err(invalid_key)
}

pub(super) fn modulus_length(key: &impl PublicKeyParts) -> u32 {
    key.n().bit_width()
}

pub(super) fn public_exponent(key: &impl PublicKeyParts) -> Vec<u8> {
    key.e().to_be_bytes_trimmed_vartime().into_vec()
}

pub(super) fn public_numbers(key: &impl PublicKeyParts) -> (Vec<u8>, Vec<u8>) {
    (
        key.n().to_be_bytes_trimmed_vartime().into_vec(),
        public_exponent(key),
    )
}

pub(super) struct PrivateNumbers {
    pub(super) n: Vec<u8>,
    pub(super) e: Vec<u8>,
    pub(super) d: Vec<u8>,
    pub(super) p: Vec<u8>,
    pub(super) q: Vec<u8>,
    pub(super) dp: Vec<u8>,
    pub(super) dq: Vec<u8>,
    pub(super) qi: Vec<u8>,
}

pub(super) fn private_numbers(key: &PrivateKey) -> Result<PrivateNumbers, JsErrorBox> {
    let [p, q] = key.primes() else {
        return Err(invalid_jwk("multi-prime RSA keys are not supported"));
    };
    let dp = key
        .dp()
        .ok_or_else(|| invalid_jwk("RSA key is missing its CRT parameters"))?;
    let dq = key
        .dq()
        .ok_or_else(|| invalid_jwk("RSA key is missing its CRT parameters"))?;
    let qi = key
        .qinv()
        .ok_or_else(|| invalid_jwk("RSA key is missing its CRT parameters"))?
        .retrieve();
    Ok(PrivateNumbers {
        n: key.n().to_be_bytes_trimmed_vartime().into_vec(),
        e: key.e().to_be_bytes_trimmed_vartime().into_vec(),
        d: key.d().to_be_bytes_trimmed_vartime().into_vec(),
        p: p.to_be_bytes_trimmed_vartime().into_vec(),
        q: q.to_be_bytes_trimmed_vartime().into_vec(),
        dp: dp.to_be_bytes_trimmed_vartime().into_vec(),
        dq: dq.to_be_bytes_trimmed_vartime().into_vec(),
        qi: qi.to_be_bytes_trimmed_vartime().into_vec(),
    })
}

pub(super) fn from_jwk_private(
    modulus: &[u8],
    exponent: &[u8],
    private_exponent: &[u8],
    prime1: &[u8],
    prime2: &[u8],
) -> Result<Private, JsErrorBox> {
    let modulus = BoxedUint::from_be_slice_vartime(modulus);
    if modulus.bit_width() > u32::from(MAX_MODULUS_BITS) {
        return Err(invalid_jwk("RSA modulus is too large"));
    }
    let key = PrivateKey::from_components(
        modulus,
        BoxedUint::from_be_slice_vartime(exponent),
        BoxedUint::from_be_slice_vartime(private_exponent),
        vec![
            BoxedUint::from_be_slice_vartime(prime1),
            BoxedUint::from_be_slice_vartime(prime2),
        ],
    )
    .map_err(invalid_jwk)?;
    finish(key, None)
}

pub(super) fn from_jwk_public(modulus: &[u8], exponent: &[u8]) -> Result<Public, JsErrorBox> {
    let key = PublicKey::new_with_size_limits(
        BoxedUint::from_be_slice_vartime(modulus),
        BoxedUint::from_be_slice_vartime(exponent),
        PublicKey::MIN_SIZE..=usize::from(MAX_MODULUS_BITS),
    )
    .map_err(invalid_jwk)?;
    Ok(Public { key, pss: None })
}

fn invalid_jwk(error: impl Display) -> JsErrorBox {
    JsErrorBox::coded("ERR_CRYPTO_INVALID_JWK", error)
}
