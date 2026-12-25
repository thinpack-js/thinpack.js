use blake2::{Blake2b512, Blake2s256};
use hmac::digest::{Digest, common::BlockSizeUser};
use hmac::{KeyInit as _, Mac as _, SimpleHmac};
use md5::Md5;
use ring::{digest, hmac as ring_hmac};
use sha2::Sha224;
use thinpack_engine::ResourceId;
use thinpack_ops::{JsErrorBox, OpState, op2};

use super::{ASYNC_INLINE_LIMIT, ShaDigest, blocking, invalid_digest};

fn digest_algorithm(digest: ShaDigest) -> Option<&'static digest::Algorithm> {
    Some(match digest {
        ShaDigest::Sha1 => &digest::SHA1_FOR_LEGACY_USE_ONLY,
        ShaDigest::Sha224 => return None,
        ShaDigest::Sha256 => &digest::SHA256,
        ShaDigest::Sha384 => &digest::SHA384,
        ShaDigest::Sha512 => &digest::SHA512,
    })
}

fn hmac_algorithm(digest: ShaDigest) -> Option<ring_hmac::Algorithm> {
    Some(match digest {
        ShaDigest::Sha1 => ring_hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
        ShaDigest::Sha224 => return None,
        ShaDigest::Sha256 => ring_hmac::HMAC_SHA256,
        ShaDigest::Sha384 => ring_hmac::HMAC_SHA384,
        ShaDigest::Sha512 => ring_hmac::HMAC_SHA512,
    })
}

const fn is_blake2b512(name: &str) -> bool {
    name.eq_ignore_ascii_case("blake2b512") || name.eq_ignore_ascii_case("blake2b-512")
}

const fn is_blake2s256(name: &str) -> bool {
    name.eq_ignore_ascii_case("blake2s256") || name.eq_ignore_ascii_case("blake2s-256")
}

const fn parse_sha(name: &str) -> Option<ShaDigest> {
    if name.eq_ignore_ascii_case("rsa-sha224") {
        Some(ShaDigest::Sha224)
    } else {
        ShaDigest::parse(name)
    }
}

pub(super) fn hash_into(name: &str, data: &[u8], out: &mut [u8; 64]) -> Result<usize, JsErrorBox> {
    if name.eq_ignore_ascii_case("md5") {
        let bytes = Md5::digest(data);
        out[..bytes.len()].copy_from_slice(&bytes);
        return Ok(bytes.len());
    }
    if is_blake2b512(name) {
        let bytes = Blake2b512::digest(data);
        out[..bytes.len()].copy_from_slice(&bytes);
        return Ok(bytes.len());
    }
    if is_blake2s256(name) {
        let bytes = Blake2s256::digest(data);
        out[..bytes.len()].copy_from_slice(&bytes);
        return Ok(bytes.len());
    }
    let sha = parse_sha(name).ok_or_else(|| invalid_digest(name))?;
    let Some(algorithm) = digest_algorithm(sha) else {
        let bytes = Sha224::digest(data);
        out[..bytes.len()].copy_from_slice(&bytes);
        return Ok(bytes.len());
    };
    let digest = digest::digest(algorithm, data);
    let slice = digest.as_ref();
    out[..slice.len()].copy_from_slice(slice);
    Ok(slice.len())
}

pub(super) fn hash(name: &str, data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let mut out = [0u8; 64];
    let len = hash_into(name, data, &mut out)?;
    Ok(out[..len].to_vec())
}

fn new_simple_hmac<D>(key: &[u8]) -> SimpleHmac<D>
where
    D: Digest + BlockSizeUser,
{
    SimpleHmac::<D>::new_from_slice(key).expect("HMAC accepts keys of any length")
}

fn hmac_digest<D>(key: &[u8], data: &[u8]) -> Vec<u8>
where
    D: Digest + BlockSizeUser,
{
    let mut mac = new_simple_hmac::<D>(key);
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

pub(super) fn hmac(name: &str, key: &[u8], data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    if name.eq_ignore_ascii_case("md5") {
        return Ok(hmac_digest::<Md5>(key, data));
    }
    if is_blake2b512(name) {
        return Ok(hmac_digest::<Blake2b512>(key, data));
    }
    if is_blake2s256(name) {
        return Ok(hmac_digest::<Blake2s256>(key, data));
    }
    let sha = parse_sha(name).ok_or_else(|| invalid_digest(name))?;
    let Some(algorithm) = hmac_algorithm(sha) else {
        return Ok(hmac_digest::<Sha224>(key, data));
    };
    let key = ring_hmac::Key::new(algorithm, key);
    Ok(ring_hmac::sign(&key, data).as_ref().to_vec())
}

const SIGN_BUFFER_LIMIT: usize = 128 * 1024;

#[derive(Clone)]
struct BufferedSign {
    algorithm: &'static digest::Algorithm,
    data: Vec<u8>,
}

pub(super) enum SignInput {
    Buffered {
        algorithm: &'static digest::Algorithm,
        data: Vec<u8>,
    },
    Digest(Vec<u8>),
}

#[derive(Clone)]
enum DigestState {
    SignBuffered(Box<BufferedSign>),
    HashRing(Box<digest::Context>),
    HashMd5(Box<Md5>),
    HashSha224(Box<Sha224>),
    HashBlake2b512(Box<Blake2b512>),
    HashBlake2s256(Box<Blake2s256>),
    HmacRing(Box<ring_hmac::Context>),
    HmacMd5(Box<SimpleHmac<Md5>>),
    HmacSha224(Box<SimpleHmac<Sha224>>),
    HmacBlake2b512(Box<SimpleHmac<Blake2b512>>),
    HmacBlake2s256(Box<SimpleHmac<Blake2s256>>),
}

impl DigestState {
    fn new_hash(name: &str) -> Result<Self, JsErrorBox> {
        if name.eq_ignore_ascii_case("md5") {
            return Ok(Self::HashMd5(Box::new(Md5::new())));
        }
        if is_blake2b512(name) {
            return Ok(Self::HashBlake2b512(Box::new(Blake2b512::new())));
        }
        if is_blake2s256(name) {
            return Ok(Self::HashBlake2s256(Box::new(Blake2s256::new())));
        }
        let digest = parse_sha(name).ok_or_else(|| invalid_digest(name))?;
        if digest == ShaDigest::Sha224 {
            return Ok(Self::HashSha224(Box::new(Sha224::new())));
        }
        let algorithm = digest_algorithm(digest).ok_or_else(|| invalid_digest(name))?;
        Ok(Self::HashRing(Box::new(digest::Context::new(algorithm))))
    }

    fn new_sign(name: &str) -> Result<Self, JsErrorBox> {
        if let Some(digest @ (ShaDigest::Sha256 | ShaDigest::Sha384 | ShaDigest::Sha512)) =
            parse_sha(name)
        {
            let algorithm = digest_algorithm(digest).ok_or_else(|| invalid_digest(name))?;
            return Ok(Self::SignBuffered(Box::new(BufferedSign {
                algorithm,
                data: Vec::new(),
            })));
        }
        Self::new_hash(name)
    }

    fn new_hmac(name: &str, key: &[u8]) -> Result<Self, JsErrorBox> {
        if name.eq_ignore_ascii_case("md5") {
            return Ok(Self::HmacMd5(Box::new(new_simple_hmac::<Md5>(key))));
        }
        if is_blake2b512(name) {
            return Ok(Self::HmacBlake2b512(Box::new(
                new_simple_hmac::<Blake2b512>(key),
            )));
        }
        if is_blake2s256(name) {
            return Ok(Self::HmacBlake2s256(Box::new(
                new_simple_hmac::<Blake2s256>(key),
            )));
        }
        let digest = parse_sha(name).ok_or_else(|| invalid_digest(name))?;
        if digest == ShaDigest::Sha224 {
            return Ok(Self::HmacSha224(Box::new(new_simple_hmac::<Sha224>(key))));
        }
        let algorithm = hmac_algorithm(digest).ok_or_else(|| invalid_digest(name))?;
        let key = ring_hmac::Key::new(algorithm, key);
        Ok(Self::HmacRing(Box::new(ring_hmac::Context::with_key(&key))))
    }

    fn update(&mut self, data: &[u8]) {
        match self {
            Self::SignBuffered(buffered) => {
                if buffered.data.len().saturating_add(data.len()) <= SIGN_BUFFER_LIMIT {
                    buffered.data.extend_from_slice(data);
                } else {
                    let mut context = Box::new(digest::Context::new(buffered.algorithm));
                    context.update(&buffered.data);
                    context.update(data);
                    *self = Self::HashRing(context);
                }
            }
            Self::HashRing(context) => context.update(data),
            Self::HashMd5(context) => context.update(data),
            Self::HashSha224(context) => context.update(data),
            Self::HashBlake2b512(context) => context.update(data),
            Self::HashBlake2s256(context) => context.update(data),
            Self::HmacRing(context) => context.update(data),
            Self::HmacMd5(context) => context.update(data),
            Self::HmacSha224(context) => context.update(data),
            Self::HmacBlake2b512(context) => context.update(data),
            Self::HmacBlake2s256(context) => context.update(data),
        }
    }

    fn finalize(self) -> Vec<u8> {
        match self {
            Self::SignBuffered(buffered) => digest::digest(buffered.algorithm, &buffered.data)
                .as_ref()
                .to_vec(),
            Self::HashRing(context) => (*context).finish().as_ref().to_vec(),
            Self::HashMd5(context) => (*context).finalize().to_vec(),
            Self::HashSha224(context) => (*context).finalize().to_vec(),
            Self::HashBlake2b512(context) => (*context).finalize().to_vec(),
            Self::HashBlake2s256(context) => (*context).finalize().to_vec(),
            Self::HmacRing(context) => (*context).sign().as_ref().to_vec(),
            Self::HmacMd5(context) => (*context).finalize().into_bytes().to_vec(),
            Self::HmacSha224(context) => (*context).finalize().into_bytes().to_vec(),
            Self::HmacBlake2b512(context) => (*context).finalize().into_bytes().to_vec(),
            Self::HmacBlake2s256(context) => (*context).finalize().into_bytes().to_vec(),
        }
    }
}

fn hash_finalized() -> JsErrorBox {
    JsErrorBox::coded("ERR_CRYPTO_HASH_FINALIZED", "Digest already called")
}

#[op2]
#[buffer]
pub(super) fn op_crypto_hash(
    #[string] name: &str,
    #[buffer] data: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    hash(name, data)
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_crypto_hash_async(
    #[string] name: String,
    #[buffer(copy)] data: Vec<u8>,
) -> Result<Vec<u8>, JsErrorBox> {
    if data.len() <= ASYNC_INLINE_LIMIT {
        return hash(&name, &data);
    }
    blocking(move || hash(&name, &data)).await
}

#[op2]
pub(super) fn op_crypto_hash_create(
    state: &mut OpState,
    #[string] name: &str,
) -> Result<u32, JsErrorBox> {
    Ok(state.insert_resource(DigestState::new_hash(name)?).0)
}

#[op2]
pub(super) fn op_crypto_sign_create(
    state: &mut OpState,
    #[string] name: &str,
) -> Result<u32, JsErrorBox> {
    Ok(state.insert_resource(DigestState::new_sign(name)?).0)
}

#[op2]
pub(super) fn op_crypto_hmac_create(
    state: &mut OpState,
    #[string] name: &str,
    #[buffer] key: &[u8],
) -> Result<u32, JsErrorBox> {
    Ok(state.insert_resource(DigestState::new_hmac(name, key)?).0)
}

#[op2]
pub(super) fn op_crypto_hash_update(
    state: &mut OpState,
    #[smi] id: u32,
    #[buffer] data: &[u8],
) -> Result<(), JsErrorBox> {
    let digest = state
        .get_resource_mut::<DigestState>(ResourceId(id))
        .ok_or_else(|| JsErrorBox::coded("ERR_CRYPTO_HASH_UPDATE_FAILED", "Hash update failed"))?;
    digest.update(data);
    Ok(())
}

pub(super) fn take_digest(state: &mut OpState, id: u32) -> Result<Vec<u8>, JsErrorBox> {
    let digest = state
        .take_resource::<DigestState>(ResourceId(id))
        .ok_or_else(hash_finalized)?;
    Ok(digest.finalize())
}

pub(super) fn take_sign_input(state: &mut OpState, id: u32) -> Result<SignInput, JsErrorBox> {
    let digest = state
        .take_resource::<DigestState>(ResourceId(id))
        .ok_or_else(hash_finalized)?;
    Ok(match digest {
        DigestState::SignBuffered(buffered) => SignInput::Buffered {
            algorithm: buffered.algorithm,
            data: buffered.data,
        },
        other => SignInput::Digest(other.finalize()),
    })
}

#[op2]
#[buffer]
pub(super) fn op_crypto_hash_digest(
    state: &mut OpState,
    #[smi] id: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    take_digest(state, id)
}

#[op2]
pub(super) fn op_crypto_hash_copy(state: &mut OpState, #[smi] id: u32) -> Result<u32, JsErrorBox> {
    let copy = state
        .get_resource::<DigestState>(ResourceId(id))
        .ok_or_else(hash_finalized)?
        .clone();
    Ok(state.insert_resource(copy).0)
}

#[op2]
pub(super) fn op_crypto_hash_drop(state: &mut OpState, #[smi] id: u32) {
    let _ = state.remove_resource(ResourceId(id));
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_crypto_hmac_async(
    #[string] name: String,
    #[buffer(copy)] key: Vec<u8>,
    #[buffer(copy)] data: Vec<u8>,
) -> Result<Vec<u8>, JsErrorBox> {
    if data.len() <= ASYNC_INLINE_LIMIT {
        return hmac(&name, &key, &data);
    }
    blocking(move || hmac(&name, &key, &data)).await
}

#[cfg(test)]
mod tests {
    use super::super::hex;
    use super::{hash, hmac};

    #[test]
    fn hmac_md5_matches_rfc2202_vector() {
        // RFC 2202 test case 2: key = "Jefe", data = "what do ya want for nothing?"
        let mac = hmac("md5", b"Jefe", b"what do ya want for nothing?").expect("hmac md5");
        assert_eq!(
            mac,
            [
                0x75, 0x0c, 0x78, 0x3e, 0x6a, 0xb0, 0xb5, 0x03, 0xea, 0xa8, 0x6e, 0x31, 0x0a, 0x5d,
                0xb7, 0x38,
            ]
        );
    }

    #[test]
    fn hash_accepts_mixed_case_names() {
        let a = hash("SHA-256", b"abc").expect("SHA-256");
        let b = hash("sha256", b"abc").expect("sha256");
        assert_eq!(a, b);
        assert_eq!(a.len(), 32);
    }

    #[test]
    fn blake2b512_matches_rfc7693_and_node_vectors() {
        assert_eq!(
            hex(&hash("blake2b512", b"").expect("blake2b512")),
            "786a02f742015903c6c6fd852552d272912f4740e15847618a86e217f71f5419\
             d25e1031afee585313896444934eb04b903a685b1448b755d56f701afe9be2ce"
        );
        assert_eq!(
            hex(&hash("blake2b512", b"abc").expect("blake2b512")),
            "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d\
             17d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
        );
        assert_eq!(
            hex(&hash("blake2b512", &[b'a'; 128]).expect("blake2b512")),
            "fc6c71f688f43ea7d60817478808f3cac753e61571865c95adbc2d9122c943a7\
             6b92c2cb1047ef3fe7bf6e436ec1d0a99a9e5b216780bf7fed9d7ca91d3a8f3b"
        );
        assert_eq!(
            hex(&hash("blake2b512", &[b'a'; 129]).expect("blake2b512")),
            "55e6e0eb418149a8af92fd9ddc99254781b2f522a131b4f4d984404b71a00e11\
             67b8124d5dcddd4c6977b299392335d6edd303da6d344d74bbef2d38101b232b"
        );
    }

    #[test]
    fn blake2s256_matches_rfc7693_and_node_vectors() {
        assert_eq!(
            hex(&hash("blake2s256", b"").expect("blake2s256")),
            "69217a3079908094e11121d042354a7c1f55b6482ca1a51e1b250dfd1ed0eef9"
        );
        assert_eq!(
            hex(&hash("blake2s256", b"abc").expect("blake2s256")),
            "508c5e8c327c14e2e1a72ba34eeb452f37458b209ed63a294d999b4c86675982"
        );
        assert_eq!(
            hex(&hash("blake2s256", &[b'a'; 64]).expect("blake2s256")),
            "651d2f5f20952eacaea2fba2f2af2bcd633e511ea2d2e4c9ae2ac0d9ffb7b252"
        );
        assert_eq!(
            hex(&hash("blake2s256", &[b'a'; 65]).expect("blake2s256")),
            "045f8ae18932119bd051ac7ba5c73db59892055fad5c32f82d79a6543d92a497"
        );
        assert_eq!(
            hex(&hash("blake2s256", &[b'a'; 128]).expect("blake2s256")),
            "3ac477e27353f9019b81694afe60c8049403784f91a58288428ea318bfa82809"
        );
        assert_eq!(
            hex(&hash("blake2s256", &[b'a'; 129]).expect("blake2s256")),
            "94f03f8feba7e07dd91153d178bb2d254e8cfd445024a77071f9329200d9517c"
        );
        assert_eq!(
            hash("BLAKE2S256", b"abc").expect("BLAKE2S256"),
            hash("blake2s256", b"abc").expect("blake2s256")
        );
        assert_eq!(
            hmac("blake2s-256", b"key", b"abc").expect("blake2s-256 hmac"),
            hmac("blake2s256", b"key", b"abc").expect("blake2s256 hmac")
        );
    }

    #[test]
    fn sha224_hash_and_hmac_match_node_vectors() {
        assert_eq!(
            hex(&hash("sha224", b"abc").expect("sha224")),
            "23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7"
        );
        assert_eq!(
            hex(&hash("SHA-224", b"abc").expect("SHA-224")),
            "23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7"
        );
        assert_eq!(
            hex(&hash("RSA-SHA224", b"abc").expect("RSA-SHA224")),
            "23097d223405d8228642a477bda255b32aadbce4bda0b3f7e36c9da7"
        );
        assert_eq!(
            hex(&hmac("sha224", b"key", b"abc").expect("hmac sha224")),
            "f524670b7e34f31467de0aa96593861cf65117d414fb2d86158d760e"
        );
    }

    #[test]
    fn sign_state_buffers_up_to_limit_and_spills_to_streaming_digest() {
        use super::{DigestState, SIGN_BUFFER_LIMIT, SignInput, take_sign_input};
        use thinpack_ops::OpState;

        let mut state = OpState::default();
        let exact_payload = vec![0x3cu8; SIGN_BUFFER_LIMIT];
        let buffered_id = state
            .insert_resource(DigestState::new_sign("sha256").expect("sign sha256"))
            .0;
        for chunk in exact_payload.chunks(4096) {
            state
                .get_resource_mut::<DigestState>(thinpack_engine::ResourceId(buffered_id))
                .expect("live sign state")
                .update(chunk);
        }
        match take_sign_input(&mut state, buffered_id).expect("buffered input") {
            SignInput::Buffered { data, .. } => assert_eq!(data, exact_payload),
            SignInput::Digest(_) => panic!("exact limit payload should stay buffered"),
        }

        let mut oversized = exact_payload;
        oversized.push(0x99);
        let spilled_id = state
            .insert_resource(DigestState::new_sign("sha256").expect("sign sha256"))
            .0;
        for chunk in oversized.chunks(4096) {
            state
                .get_resource_mut::<DigestState>(thinpack_engine::ResourceId(spilled_id))
                .expect("live sign state")
                .update(chunk);
        }
        match take_sign_input(&mut state, spilled_id).expect("spilled input") {
            SignInput::Digest(digest) => {
                assert_eq!(digest, hash("sha256", &oversized).expect("one-shot sha256"));
            }
            SignInput::Buffered { .. } => panic!("payload over limit should spill to digest"),
        }
    }
}
