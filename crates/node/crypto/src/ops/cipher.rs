//! AES-CBC/CTR/GCM cipher operations.
//!
//! One-shot AES-128-GCM and AES-256-GCM (and single-chunk authenticated `Decipheriv` when the auth
//! tag is set before `update`) run directly on `ring::aead` (`BoringSSL` AES-NI/CLMUL assembly).
//! Streaming states follow Node's `CipherBase` update/final chunk semantics over `aes`, `cbc`,
//! `ctr`, `ghash`, and `block-padding` with batched multi-block processing.

use aes::cipher::block_padding::{NoPadding, Padding as _, Pkcs7};
use aes::cipher::{
    BlockCipherDecrypt, BlockCipherEncrypt, BlockModeDecrypt, BlockModeEncrypt, KeyInit, KeyIvInit,
    StreamCipher, StreamCipherSeek,
};
use ghash::GHash;
use ghash::universal_hash::UniversalHash;
use ring::aead::{self, Aad, LessSafeKey, UnboundKey};
use subtle::ConstantTimeEq as _;
use thinpack_engine::ResourceId;
use thinpack_ops::{JsErrorBox, OpState, op2};

use super::{ASYNC_INLINE_LIMIT, blocking};

pub(super) fn cipher_error(code: &str) -> JsErrorBox {
    JsErrorBox::coded(code, "invalid cipher parameters")
}

#[derive(Clone, Copy)]
enum CipherMode {
    Gcm,
    Cbc,
    Ctr,
}

fn parse_cipher_mode(algorithm: &str, key: &[u8]) -> Result<CipherMode, JsErrorBox> {
    let rest = algorithm
        .get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case("aes-"))
        .and_then(|_| algorithm.get(4..))
        .ok_or_else(|| cipher_error("ERR_CRYPTO_UNKNOWN_CIPHER"))?;
    let (bits, mode) = rest
        .split_once('-')
        .ok_or_else(|| cipher_error("ERR_CRYPTO_UNKNOWN_CIPHER"))?;
    let bits: usize = bits
        .parse()
        .map_err(|_| cipher_error("ERR_CRYPTO_UNKNOWN_CIPHER"))?;
    if key.len() != bits / 8 {
        return Err(cipher_error("ERR_CRYPTO_INVALID_KEYLEN"));
    }

    if mode.eq_ignore_ascii_case("gcm") {
        Ok(CipherMode::Gcm)
    } else if mode.eq_ignore_ascii_case("cbc") {
        Ok(CipherMode::Cbc)
    } else if mode.eq_ignore_ascii_case("ctr") {
        Ok(CipherMode::Ctr)
    } else {
        Err(cipher_error("ERR_CRYPTO_UNKNOWN_CIPHER"))
    }
}

fn ring_gcm_algorithm(key_len: usize) -> Option<&'static aead::Algorithm> {
    match key_len {
        16 => Some(&aead::AES_128_GCM),
        32 => Some(&aead::AES_256_GCM),
        _ => None,
    }
}

fn cipher_owned(
    algorithm: &str,
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    mut data: Vec<u8>,
    encrypt: bool,
    padding: bool,
) -> Result<Vec<u8>, JsErrorBox> {
    match parse_cipher_mode(algorithm, key)? {
        CipherMode::Gcm => {
            let iv_arr: [u8; 12] = iv
                .try_into()
                .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?;
            if let Some(alg) = ring_gcm_algorithm(key.len()) {
                let unbound = UnboundKey::new(alg, key)
                    .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_KEYLEN"))?;
                let less_safe = LessSafeKey::new(unbound);
                let nonce = aead::Nonce::assume_unique_for_key(iv_arr);
                if encrypt {
                    data.reserve_exact(16);
                    let tag = less_safe
                        .seal_in_place_separate_tag(nonce, Aad::from(aad), &mut data)
                        .map_err(|_| cipher_error("ERR_CRYPTO_BAD_DECRYPT"))?;
                    data.extend_from_slice(tag.as_ref());
                } else {
                    if data.len() < 16 {
                        return Err(cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"));
                    }
                    let plaintext_len = less_safe
                        .open_in_place(nonce, Aad::from(aad), &mut data)
                        .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"))?
                        .len();
                    data.truncate(plaintext_len);
                }
                Ok(data)
            } else {
                // AES-192-GCM (not exposed by `ring::aead`).
                let mut state = GcmState::new(key, &iv_arr, encrypt)?;
                if !aad.is_empty() {
                    state.set_aad(aad)?;
                }
                if encrypt {
                    let mut out = state.update(&data);
                    let tag = state.finalize()?;
                    out.extend_from_slice(&tag);
                    Ok(out)
                } else {
                    if data.len() < 16 {
                        return Err(cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"));
                    }
                    let split = data.len() - 16;
                    state.set_tag(&data[split..])?;
                    let out = state.update(&data[..split]);
                    let _ = state.finalize()?;
                    Ok(out)
                }
            }
        }
        CipherMode::Cbc => {
            if iv.len() != 16 {
                return Err(cipher_error("ERR_CRYPTO_INVALID_IVLEN"));
            }
            if encrypt {
                cbc_encrypt(key, iv, &data, padding)
            } else {
                cbc_decrypt(key, iv, &data, padding)
            }
        }
        CipherMode::Ctr => {
            if iv.len() != 16 {
                return Err(cipher_error("ERR_CRYPTO_INVALID_IVLEN"));
            }
            ctr_apply_in_place(key, iv, data)
        }
    }
}

pub(super) fn cbc_encrypt(
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    padding: bool,
) -> Result<Vec<u8>, JsErrorBox> {
    if !padding && !data.len().is_multiple_of(16) {
        return Err(cipher_error("ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH"));
    }
    macro_rules! run {
        ($cipher:ty) => {{
            let cipher = cbc::Encryptor::<$cipher>::new_from_slices(key, iv)
                .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?;
            if padding {
                cipher.encrypt_padded_vec::<Pkcs7>(data)
            } else {
                cipher.encrypt_padded_vec::<NoPadding>(data)
            }
        }};
    }
    let output = match key.len() {
        16 => run!(aes::Aes128),
        24 => run!(aes::Aes192),
        32 => run!(aes::Aes256),
        _ => return Err(cipher_error("ERR_CRYPTO_INVALID_KEYLEN")),
    };
    Ok(output)
}

pub(super) fn cbc_decrypt(
    key: &[u8],
    iv: &[u8],
    data: &[u8],
    padding: bool,
) -> Result<Vec<u8>, JsErrorBox> {
    macro_rules! run {
        ($cipher:ty) => {{
            let cipher = cbc::Decryptor::<$cipher>::new_from_slices(key, iv)
                .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?;
            let result = if padding {
                cipher.decrypt_padded_vec::<Pkcs7>(data)
            } else {
                cipher.decrypt_padded_vec::<NoPadding>(data)
            };
            result.map_err(|_| cipher_error("ERR_CRYPTO_BAD_DECRYPT"))?
        }};
    }
    let output = match key.len() {
        16 => run!(aes::Aes128),
        24 => run!(aes::Aes192),
        32 => run!(aes::Aes256),
        _ => return Err(cipher_error("ERR_CRYPTO_INVALID_KEYLEN")),
    };
    Ok(output)
}

fn ctr_apply_in_place(key: &[u8], iv: &[u8], mut output: Vec<u8>) -> Result<Vec<u8>, JsErrorBox> {
    macro_rules! run {
        ($cipher:ty) => {{
            let mut cipher = ctr::Ctr128BE::<$cipher>::new_from_slices(key, iv)
                .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?;
            cipher.apply_keystream(&mut output);
        }};
    }
    match key.len() {
        16 => run!(aes::Aes128),
        24 => run!(aes::Aes192),
        32 => run!(aes::Aes256),
        _ => return Err(cipher_error("ERR_CRYPTO_INVALID_KEYLEN")),
    }
    Ok(output)
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_crypto_cipher_async(
    #[string] algorithm: String,
    #[buffer(copy)] key: Vec<u8>,
    #[buffer(copy)] iv: Vec<u8>,
    #[buffer(copy)] aad: Vec<u8>,
    #[buffer(copy)] data: Vec<u8>,
    #[smi] encrypt: u32,
    #[smi] padding: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    if data.len() <= ASYNC_INLINE_LIMIT && aad.len() <= ASYNC_INLINE_LIMIT {
        return cipher_owned(
            &algorithm,
            &key,
            &iv,
            &aad,
            data,
            encrypt != 0,
            padding != 0,
        );
    }
    blocking(move || {
        cipher_owned(
            &algorithm,
            &key,
            &iv,
            &aad,
            data,
            encrypt != 0,
            padding != 0,
        )
    })
    .await
}

fn invalid_state(operation: &str) -> JsErrorBox {
    JsErrorBox::coded(
        "ERR_CRYPTO_INVALID_STATE",
        format!("Invalid state for operation {operation}"),
    )
}

fn state_invalid() -> JsErrorBox {
    JsErrorBox::coded("ERR_CRYPTO_INVALID_STATE", "Invalid state")
}

enum CipherState {
    Gcm(Box<GcmState>),
    CbcEncrypt(Box<CbcEncryptState>),
    CbcDecrypt(Box<CbcDecryptState>),
    Ctr(Box<CtrState>),
}

impl CipherState {
    fn update(&mut self, data: &[u8], padding: bool) -> Vec<u8> {
        match self {
            Self::Gcm(state) => state.update(data),
            Self::CbcEncrypt(state) => state.update(data),
            Self::CbcDecrypt(state) => state.update(data, padding),
            Self::Ctr(state) => state.update(data),
        }
    }

    fn set_aad(&mut self, aad: &[u8]) -> Result<(), JsErrorBox> {
        match self {
            Self::Gcm(state) => state.set_aad(aad),
            _ => Err(invalid_state("setAAD")),
        }
    }

    fn set_tag(&mut self, tag: &[u8]) -> Result<(), JsErrorBox> {
        match self {
            Self::Gcm(state) => state.set_tag(tag),
            _ => Err(invalid_state("setAuthTag")),
        }
    }

    fn finalize(self, padding: bool) -> Result<Vec<u8>, JsErrorBox> {
        match self {
            Self::Gcm(state) => (*state).finalize(),
            Self::CbcEncrypt(state) => (*state).finalize(padding),
            Self::CbcDecrypt(state) => (*state).finalize(padding),
            Self::Ctr(_) => Ok(Vec::new()),
        }
    }
}

#[op2]
pub(super) fn op_crypto_cipher_create(
    state: &mut OpState,
    #[string] algorithm: &str,
    #[buffer] key: &[u8],
    #[buffer] iv: &[u8],
    #[smi] encrypt: u32,
) -> Result<u32, JsErrorBox> {
    let mode = parse_cipher_mode(algorithm, key)?;
    let cipher = match mode {
        CipherMode::Gcm => {
            if iv.len() != 12 {
                return Err(cipher_error("ERR_CRYPTO_INVALID_IVLEN"));
            }
            CipherState::Gcm(Box::new(GcmState::new(key, iv, encrypt != 0)?))
        }
        CipherMode::Cbc => {
            if iv.len() != 16 {
                return Err(cipher_error("ERR_CRYPTO_INVALID_IVLEN"));
            }
            if encrypt != 0 {
                CipherState::CbcEncrypt(Box::new(CbcEncryptState::new(key, iv)?))
            } else {
                CipherState::CbcDecrypt(Box::new(CbcDecryptState::new(key, iv)?))
            }
        }
        CipherMode::Ctr => {
            if iv.len() != 16 {
                return Err(cipher_error("ERR_CRYPTO_INVALID_IVLEN"));
            }
            CipherState::Ctr(Box::new(CtrState::new(key, iv)?))
        }
    };
    Ok(state.insert_resource(cipher).0)
}

#[op2]
#[buffer]
pub(super) fn op_crypto_cipher_update(
    state: &mut OpState,
    #[smi] id: u32,
    #[buffer] data: &[u8],
    #[smi] padding: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let cipher = state
        .get_resource_mut::<CipherState>(ResourceId(id))
        .ok_or_else(state_invalid)?;
    Ok(cipher.update(data, padding != 0))
}

#[op2]
pub(super) fn op_crypto_cipher_set_aad(
    state: &mut OpState,
    #[smi] id: u32,
    #[buffer] aad: &[u8],
) -> Result<(), JsErrorBox> {
    let cipher = state
        .get_resource_mut::<CipherState>(ResourceId(id))
        .ok_or_else(state_invalid)?;
    cipher.set_aad(aad)
}

#[op2]
pub(super) fn op_crypto_cipher_set_tag(
    state: &mut OpState,
    #[smi] id: u32,
    #[buffer] tag: &[u8],
) -> Result<(), JsErrorBox> {
    let cipher = state
        .get_resource_mut::<CipherState>(ResourceId(id))
        .ok_or_else(state_invalid)?;
    cipher.set_tag(tag)
}

#[op2]
#[buffer]
pub(super) fn op_crypto_cipher_final(
    state: &mut OpState,
    #[smi] id: u32,
    #[smi] padding: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let cipher = state
        .take_resource::<CipherState>(ResourceId(id))
        .ok_or_else(state_invalid)?;
    cipher.finalize(padding != 0)
}

#[op2]
pub(super) fn op_crypto_cipher_destroy(state: &mut OpState, #[smi] id: u32) {
    let _ = state.remove_resource(ResourceId(id));
}

// Incremental GCM authenticator feeding aligned multi-block slices directly into
// `GHash::update` so `polyval` uses its 4-block parallel PCLMULQDQ path with zero
// intermediate `Vec` copies.
struct GHashAccum {
    ghash: GHash,
    pending: [u8; 16],
    pending_len: usize,
}

impl GHashAccum {
    fn new(h: &[u8; 16]) -> Self {
        let mut key = ghash::Key::default();
        key.copy_from_slice(h);
        Self {
            ghash: GHash::new(&key),
            pending: [0u8; 16],
            pending_len: 0,
        }
    }

    fn update_padded(&mut self, data: &[u8]) {
        self.ghash.update_padded(data);
    }

    fn update(&mut self, mut data: &[u8]) {
        if self.pending_len > 0 {
            let take = (16 - self.pending_len).min(data.len());
            self.pending[self.pending_len..self.pending_len + take].copy_from_slice(&data[..take]);
            self.pending_len += take;
            data = &data[take..];
            if self.pending_len == 16 {
                let block = ghash::Block::from(self.pending);
                self.ghash.update(&[block]);
                self.pending_len = 0;
            }
        }
        let (chunks, remainder) = data.as_chunks::<16>();
        if !chunks.is_empty() {
            self.ghash
                .update(ghash::Block::cast_slice_from_core(chunks));
        }
        if !remainder.is_empty() {
            self.pending[..remainder.len()].copy_from_slice(remainder);
            self.pending_len = remainder.len();
        }
    }

    fn finalize(mut self, aad_len: u64, ciphertext_len: u64) -> [u8; 16] {
        if self.pending_len > 0 {
            self.pending[self.pending_len..].fill(0);
            self.ghash.update(&[ghash::Block::from(self.pending)]);
        }
        let mut lengths = ghash::Block::default();
        lengths[..8].copy_from_slice(&aad_len.saturating_mul(8).to_be_bytes());
        lengths[8..].copy_from_slice(&ciphertext_len.saturating_mul(8).to_be_bytes());
        self.ghash.update(&[lengths]);
        let tag = self.ghash.finalize();
        let mut output = [0u8; 16];
        output.copy_from_slice(&tag);
        output
    }
}

enum GcmCtr {
    A128(ctr::Ctr32BE<aes::Aes128>),
    A192(ctr::Ctr32BE<aes::Aes192>),
    A256(ctr::Ctr32BE<aes::Aes256>),
}

impl GcmCtr {
    fn new(key: &[u8], iv: &[u8], mask: &mut [u8; 16]) -> Result<Self, JsErrorBox> {
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(iv);
        j0[15] = 1;
        let mut cipher = match key.len() {
            16 => Self::A128(
                ctr::Ctr32BE::new_from_slices(key, &j0)
                    .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_KEYLEN"))?,
            ),
            24 => Self::A192(
                ctr::Ctr32BE::new_from_slices(key, &j0)
                    .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_KEYLEN"))?,
            ),
            32 => Self::A256(
                ctr::Ctr32BE::new_from_slices(key, &j0)
                    .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_KEYLEN"))?,
            ),
            _ => return Err(cipher_error("ERR_CRYPTO_INVALID_KEYLEN")),
        };
        cipher.apply(mask);
        Ok(cipher)
    }

    fn apply(&mut self, data: &mut [u8]) {
        match self {
            Self::A128(cipher) => cipher.apply_keystream(data),
            Self::A192(cipher) => cipher.apply_keystream(data),
            Self::A256(cipher) => cipher.apply_keystream(data),
        }
    }

    fn seek(&mut self, byte_offset: usize) {
        match self {
            Self::A128(cipher) => cipher.seek(byte_offset),
            Self::A192(cipher) => cipher.seek(byte_offset),
            Self::A256(cipher) => cipher.seek(byte_offset),
        }
    }
}

struct StreamingGcm {
    ctr: GcmCtr,
    ghash: GHashAccum,
    mask: [u8; 16],
    ciphertext_len: u64,
    forced_invalid_tag: bool,
}

impl StreamingGcm {
    fn new(key: &[u8], iv: &[u8; 12], aad: &[u8]) -> Self {
        let mut h = [0u8; 16];
        aes_encrypt_block(key, &mut h).expect("GCM key length validated at creation");
        let mut mask = [0u8; 16];
        let ctr = GcmCtr::new(key, iv, &mut mask).expect("GCM key/iv validated at creation");
        let mut ghash = GHashAccum::new(&h);
        if !aad.is_empty() {
            ghash.update_padded(aad);
        }
        Self {
            ctr,
            ghash,
            mask,
            ciphertext_len: 0,
            forced_invalid_tag: false,
        }
    }
}

enum GcmRuntime {
    Pending,
    RingVerified {
        processed_len: usize,
        verified_tag: [u8; 16],
    },
    Streaming(Box<StreamingGcm>),
}

struct GcmState {
    encrypt: bool,
    key: [u8; 32],
    key_len: u8,
    iv: [u8; 12],
    aad: Vec<u8>,
    tag: Option<[u8; 16]>,
    started: bool,
    runtime: GcmRuntime,
}

impl GcmState {
    fn new(key: &[u8], iv: &[u8], encrypt: bool) -> Result<Self, JsErrorBox> {
        if !matches!(key.len(), 16 | 24 | 32) {
            return Err(cipher_error("ERR_CRYPTO_INVALID_KEYLEN"));
        }
        let iv_arr: [u8; 12] = iv
            .try_into()
            .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?;
        let mut key_buf = [0u8; 32];
        key_buf[..key.len()].copy_from_slice(key);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "AES key length is validated to be 16, 24, or 32"
        )]
        let key_len = key.len() as u8;
        Ok(Self {
            encrypt,
            key: key_buf,
            key_len,
            iv: iv_arr,
            aad: Vec::new(),
            tag: None,
            started: false,
            runtime: GcmRuntime::Pending,
        })
    }

    fn key_bytes(&self) -> &[u8] {
        &self.key[..usize::from(self.key_len)]
    }

    fn set_aad(&mut self, aad: &[u8]) -> Result<(), JsErrorBox> {
        if self.started {
            return Err(invalid_state("setAAD"));
        }
        self.aad.extend_from_slice(aad);
        Ok(())
    }

    fn set_tag(&mut self, tag: &[u8]) -> Result<(), JsErrorBox> {
        if self.encrypt || tag.len() != 16 {
            return Err(JsErrorBox::coded(
                "ERR_CRYPTO_INVALID_AUTH_TAG",
                format!("Invalid authentication tag length: {}", tag.len()),
            ));
        }
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(tag);
        self.tag = Some(bytes);
        Ok(())
    }

    fn ensure_streaming(&mut self) -> &mut StreamingGcm {
        match self.runtime {
            GcmRuntime::Pending => {
                let streaming = StreamingGcm::new(self.key_bytes(), &self.iv, &self.aad);
                self.runtime = GcmRuntime::Streaming(Box::new(streaming));
            }
            GcmRuntime::RingVerified { processed_len, .. } => {
                let mut streaming = StreamingGcm::new(self.key_bytes(), &self.iv, &self.aad);
                streaming.ctr.seek(16 + processed_len);
                streaming.forced_invalid_tag = true;
                self.runtime = GcmRuntime::Streaming(Box::new(streaming));
            }
            GcmRuntime::Streaming(_) => {}
        }
        match &mut self.runtime {
            GcmRuntime::Streaming(streaming) => streaming,
            _ => unreachable!("runtime transitioned to Streaming"),
        }
    }

    fn update(&mut self, data: &[u8]) -> Vec<u8> {
        if data.is_empty() {
            self.started = true;
            return Vec::new();
        }
        if !self.started
            && !self.encrypt
            && let (Some(alg), Some(tag)) =
                (ring_gcm_algorithm(usize::from(self.key_len)), self.tag)
        {
            let unbound = UnboundKey::new(alg, self.key_bytes()).expect("valid AES key length");
            let less_safe = LessSafeKey::new(unbound);
            let nonce = aead::Nonce::assume_unique_for_key(self.iv);
            let mut buffer = Vec::with_capacity(data.len() + 16);
            buffer.extend_from_slice(data);
            buffer.extend_from_slice(&tag);
            if let Ok(plaintext) = less_safe.open_in_place(nonce, Aad::from(&self.aad), &mut buffer)
            {
                let len = plaintext.len();
                buffer.truncate(len);
                self.started = true;
                self.runtime = GcmRuntime::RingVerified {
                    processed_len: len,
                    verified_tag: tag,
                };
                return buffer;
            }
        }
        self.started = true;
        let encrypt = self.encrypt;
        let streaming = self.ensure_streaming();
        let mut output = data.to_vec();
        streaming.ctr.apply(&mut output);
        if encrypt {
            streaming.ghash.update(&output);
        } else {
            streaming.ghash.update(data);
        }
        streaming.ciphertext_len = streaming
            .ciphertext_len
            .saturating_add(u64::try_from(data.len()).expect("length fits in u64"));
        output
    }

    fn finalize(mut self) -> Result<Vec<u8>, JsErrorBox> {
        self.started = true;
        match self.runtime {
            GcmRuntime::RingVerified { verified_tag, .. } => {
                if self
                    .tag
                    .is_some_and(|tag| bool::from(tag.ct_eq(&verified_tag)))
                {
                    Ok(Vec::new())
                } else {
                    Err(cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"))
                }
            }
            GcmRuntime::Pending => {
                if let Some(alg) = ring_gcm_algorithm(usize::from(self.key_len)) {
                    let unbound =
                        UnboundKey::new(alg, self.key_bytes()).expect("valid AES key length");
                    let less_safe = LessSafeKey::new(unbound);
                    let nonce = aead::Nonce::assume_unique_for_key(self.iv);
                    if self.encrypt {
                        let mut empty = [];
                        let tag = less_safe
                            .seal_in_place_separate_tag(nonce, Aad::from(&self.aad), &mut empty)
                            .map_err(|_| cipher_error("ERR_CRYPTO_BAD_DECRYPT"))?;
                        return Ok(tag.as_ref().to_vec());
                    }
                    let mut expected = self
                        .tag
                        .ok_or_else(|| cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"))?;
                    less_safe
                        .open_in_place(nonce, Aad::from(&self.aad), &mut expected)
                        .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"))?;
                    return Ok(Vec::new());
                }
                let streaming = StreamingGcm::new(self.key_bytes(), &self.iv, &self.aad);
                finish_streaming_gcm(streaming, self.aad.len(), self.encrypt, self.tag)
            }
            GcmRuntime::Streaming(streaming) => {
                finish_streaming_gcm(*streaming, self.aad.len(), self.encrypt, self.tag)
            }
        }
    }
}

fn finish_streaming_gcm(
    streaming: StreamingGcm,
    aad_len: usize,
    encrypt: bool,
    expected_tag: Option<[u8; 16]>,
) -> Result<Vec<u8>, JsErrorBox> {
    if streaming.forced_invalid_tag {
        return Err(cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"));
    }
    let aad_len = u64::try_from(aad_len).expect("AAD length fits in u64");
    let mut tag = streaming.ghash.finalize(aad_len, streaming.ciphertext_len);
    for (byte, mask) in tag.iter_mut().zip(streaming.mask) {
        *byte ^= mask;
    }
    if encrypt {
        Ok(tag.to_vec())
    } else {
        let expected = expected_tag.ok_or_else(|| cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"))?;
        if !bool::from(tag.ct_eq(&expected)) {
            return Err(cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"));
        }
        Ok(Vec::new())
    }
}

fn aes_encrypt_block(key: &[u8], block: &mut [u8; 16]) -> Result<(), JsErrorBox> {
    macro_rules! run {
        ($cipher:ty) => {{
            let cipher = <$cipher>::new_from_slice(key)
                .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_KEYLEN"))?;
            let mut value = aes::cipher::Block::<$cipher>::default();
            value.copy_from_slice(block);
            cipher.encrypt_block(&mut value);
            block.copy_from_slice(&value);
        }};
    }
    match key.len() {
        16 => run!(aes::Aes128),
        24 => run!(aes::Aes192),
        32 => run!(aes::Aes256),
        _ => return Err(cipher_error("ERR_CRYPTO_INVALID_KEYLEN")),
    }
    Ok(())
}

enum CtrCipher {
    A128(ctr::Ctr128BE<aes::Aes128>),
    A192(ctr::Ctr128BE<aes::Aes192>),
    A256(ctr::Ctr128BE<aes::Aes256>),
}

struct CtrState {
    cipher: CtrCipher,
}

impl CtrState {
    fn new(key: &[u8], iv: &[u8]) -> Result<Self, JsErrorBox> {
        let cipher = match key.len() {
            16 => CtrCipher::A128(
                ctr::Ctr128BE::new_from_slices(key, iv)
                    .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?,
            ),
            24 => CtrCipher::A192(
                ctr::Ctr128BE::new_from_slices(key, iv)
                    .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?,
            ),
            32 => CtrCipher::A256(
                ctr::Ctr128BE::new_from_slices(key, iv)
                    .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?,
            ),
            _ => return Err(cipher_error("ERR_CRYPTO_INVALID_KEYLEN")),
        };
        Ok(Self { cipher })
    }

    fn update(&mut self, data: &[u8]) -> Vec<u8> {
        let mut output = data.to_vec();
        match &mut self.cipher {
            CtrCipher::A128(cipher) => cipher.apply_keystream(&mut output),
            CtrCipher::A192(cipher) => cipher.apply_keystream(&mut output),
            CtrCipher::A256(cipher) => cipher.apply_keystream(&mut output),
        }
        output
    }
}

fn cbc_encrypt_blocks<C>(cipher: &mut cbc::Encryptor<C>, data: &mut [u8])
where
    C: BlockCipherEncrypt<BlockSize = aes::cipher::consts::U16>,
    cbc::Encryptor<C>: BlockModeEncrypt<BlockSize = aes::cipher::consts::U16>,
{
    let chunks = data.as_chunks_mut::<16>().0;
    cipher.encrypt_blocks(aes::cipher::Array::cast_slice_from_core_mut(chunks));
}

fn cbc_decrypt_blocks<C>(cipher: &mut cbc::Decryptor<C>, data: &mut [u8])
where
    C: BlockCipherDecrypt<BlockSize = aes::cipher::consts::U16>,
    cbc::Decryptor<C>: BlockModeDecrypt<BlockSize = aes::cipher::consts::U16>,
{
    let chunks = data.as_chunks_mut::<16>().0;
    cipher.decrypt_blocks(aes::cipher::Array::cast_slice_from_core_mut(chunks));
}

enum CbcEncryptor {
    A128(cbc::Encryptor<aes::Aes128>),
    A192(cbc::Encryptor<aes::Aes192>),
    A256(cbc::Encryptor<aes::Aes256>),
}

impl CbcEncryptor {
    fn new(key: &[u8], iv: &[u8]) -> Result<Self, JsErrorBox> {
        Ok(match key.len() {
            16 => Self::A128(
                cbc::Encryptor::new_from_slices(key, iv)
                    .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?,
            ),
            24 => Self::A192(
                cbc::Encryptor::new_from_slices(key, iv)
                    .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?,
            ),
            32 => Self::A256(
                cbc::Encryptor::new_from_slices(key, iv)
                    .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?,
            ),
            _ => return Err(cipher_error("ERR_CRYPTO_INVALID_KEYLEN")),
        })
    }

    fn encrypt_blocks(&mut self, data: &mut [u8]) {
        match self {
            Self::A128(cipher) => cbc_encrypt_blocks(cipher, data),
            Self::A192(cipher) => cbc_encrypt_blocks(cipher, data),
            Self::A256(cipher) => cbc_encrypt_blocks(cipher, data),
        }
    }
}

struct CbcEncryptState {
    cipher: CbcEncryptor,
    pending: [u8; 16],
    pending_len: usize,
}

impl CbcEncryptState {
    fn new(key: &[u8], iv: &[u8]) -> Result<Self, JsErrorBox> {
        Ok(Self {
            cipher: CbcEncryptor::new(key, iv)?,
            pending: [0u8; 16],
            pending_len: 0,
        })
    }

    fn update(&mut self, data: &[u8]) -> Vec<u8> {
        let total = self.pending_len + data.len();
        let full = total / 16 * 16;
        if full == 0 {
            self.pending[self.pending_len..total].copy_from_slice(data);
            self.pending_len = total;
            return Vec::new();
        }
        let mut output = Vec::with_capacity(full);
        output.extend_from_slice(&self.pending[..self.pending_len]);
        let from_data = full - self.pending_len;
        output.extend_from_slice(&data[..from_data]);
        let rem = &data[from_data..];
        self.pending[..rem.len()].copy_from_slice(rem);
        self.pending_len = rem.len();
        self.cipher.encrypt_blocks(&mut output);
        output
    }

    fn finalize(mut self, padding: bool) -> Result<Vec<u8>, JsErrorBox> {
        if !padding {
            if self.pending_len != 0 {
                return Err(cipher_error("ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH"));
            }
            return Ok(Vec::new());
        }
        let mut block = aes::cipher::Block::<aes::Aes128>::default();
        block[..self.pending_len].copy_from_slice(&self.pending[..self.pending_len]);
        Pkcs7::pad(&mut block, self.pending_len);
        let mut output = block.to_vec();
        self.cipher.encrypt_blocks(&mut output);
        Ok(output)
    }
}

enum CbcDecryptor {
    A128(cbc::Decryptor<aes::Aes128>),
    A192(cbc::Decryptor<aes::Aes192>),
    A256(cbc::Decryptor<aes::Aes256>),
}

impl CbcDecryptor {
    fn new(key: &[u8], iv: &[u8]) -> Result<Self, JsErrorBox> {
        Ok(match key.len() {
            16 => Self::A128(
                cbc::Decryptor::new_from_slices(key, iv)
                    .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?,
            ),
            24 => Self::A192(
                cbc::Decryptor::new_from_slices(key, iv)
                    .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?,
            ),
            32 => Self::A256(
                cbc::Decryptor::new_from_slices(key, iv)
                    .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?,
            ),
            _ => return Err(cipher_error("ERR_CRYPTO_INVALID_KEYLEN")),
        })
    }

    fn decrypt_blocks(&mut self, data: &mut [u8]) {
        match self {
            Self::A128(cipher) => cbc_decrypt_blocks(cipher, data),
            Self::A192(cipher) => cbc_decrypt_blocks(cipher, data),
            Self::A256(cipher) => cbc_decrypt_blocks(cipher, data),
        }
    }
}

struct CbcDecryptState {
    cipher: CbcDecryptor,
    pending: [u8; 16],
    pending_len: usize,
}

impl CbcDecryptState {
    fn new(key: &[u8], iv: &[u8]) -> Result<Self, JsErrorBox> {
        Ok(Self {
            cipher: CbcDecryptor::new(key, iv)?,
            pending: [0u8; 16],
            pending_len: 0,
        })
    }

    fn update(&mut self, data: &[u8], padding: bool) -> Vec<u8> {
        let total = self.pending_len + data.len();
        let full = if padding && total.is_multiple_of(16) {
            total.saturating_sub(16)
        } else {
            total / 16 * 16
        };
        if full == 0 {
            self.pending[self.pending_len..total].copy_from_slice(data);
            self.pending_len = total;
            return Vec::new();
        }
        let mut output = Vec::with_capacity(full);
        output.extend_from_slice(&self.pending[..self.pending_len]);
        let from_data = full - self.pending_len;
        output.extend_from_slice(&data[..from_data]);
        let rem = &data[from_data..];
        self.pending[..rem.len()].copy_from_slice(rem);
        self.pending_len = rem.len();
        self.cipher.decrypt_blocks(&mut output);
        output
    }

    fn finalize(mut self, padding: bool) -> Result<Vec<u8>, JsErrorBox> {
        if !padding {
            if self.pending_len != 0 {
                return Err(cipher_error("ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH"));
            }
            return Ok(Vec::new());
        }
        if self.pending_len != 16 {
            return Err(cipher_error("ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH"));
        }
        let mut output = self.pending.to_vec();
        self.cipher.decrypt_blocks(&mut output);
        let mut block = aes::cipher::Block::<aes::Aes128>::default();
        block.copy_from_slice(&output);
        let unpadded = Pkcs7::unpad(&block).map_err(|_| cipher_error("ERR_CRYPTO_BAD_DECRYPT"))?;
        output.truncate(unpadded.len());
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::{GcmState, cipher_owned};

    #[test]
    fn gcm_and_ctr_roundtrip_owned() {
        let key = [0x42u8; 32];
        let iv12 = [0x11u8; 12];
        let iv16 = [0x22u8; 16];
        let aad = b"header";
        let plaintext = b"hello thinpack aes in-place";

        let ct_owned = cipher_owned(
            "AES-256-GCM",
            &key,
            &iv12,
            aad,
            plaintext.to_vec(),
            true,
            false,
        )
        .expect("gcm owned encrypt");
        let pt_owned = cipher_owned("aes-256-gcm", &key, &iv12, aad, ct_owned, false, false)
            .expect("gcm owned decrypt");
        assert_eq!(pt_owned, plaintext);

        let ctr_encrypted = cipher_owned(
            "aes-256-ctr",
            &key,
            &iv16,
            &[],
            plaintext.to_vec(),
            true,
            false,
        )
        .expect("ctr encrypt");
        let ctr_decrypted =
            cipher_owned("aes-256-ctr", &key, &iv16, &[], ctr_encrypted, false, false)
                .expect("ctr decrypt");
        assert_eq!(ctr_decrypted, plaintext);
    }

    #[test]
    fn cbc_encrypt_no_padding_rejects_unaligned_input_without_panicking() {
        let key = [0x11u8; 16];
        let iv = [0x22u8; 16];

        let owned_err = cipher_owned("aes-128-cbc", &key, &iv, &[], vec![1, 2, 3], true, false)
            .expect_err("unaligned owned buffer must return error");
        assert!(
            owned_err
                .to_string()
                .contains("ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH"),
            "unexpected error: {owned_err}"
        );

        let aligned = vec![0x33u8; 16];
        let ciphertext = cipher_owned("aes-128-cbc", &key, &iv, &[], aligned.clone(), true, false)
            .expect("aligned no-padding encrypt");
        let plaintext = cipher_owned("aes-128-cbc", &key, &iv, &[], ciphertext, false, false)
            .expect("aligned no-padding decrypt");
        assert_eq!(plaintext, aligned);
    }

    #[test]
    fn gcm_streaming_fast_path_chunked_and_tag_overwrite() {
        let key = [0x42u8; 32];
        let iv = [0x11u8; 12];
        let aad = b"auth-header-extra-bytes";
        let plaintext: Vec<u8> = (0..181_u8).collect();

        // Multi-chunk encrypt with unaligned chunk boundaries exercising batched GHASH.
        let mut enc = GcmState::new(&key, &iv, true).expect("enc");
        enc.set_aad(aad).expect("aad");
        let mut ct = Vec::new();
        for slice in [
            &plaintext[..1],
            &plaintext[1..18],
            &plaintext[18..81],
            &plaintext[81..],
        ] {
            ct.extend(enc.update(slice));
        }
        let tag = enc.finalize().expect("enc final");
        assert_eq!(tag.len(), 16);

        // One-shot decrypt with tag pre-set hits ring::aead fast path.
        let mut dec = GcmState::new(&key, &iv, false).expect("dec");
        dec.set_aad(aad).expect("aad");
        dec.set_tag(&tag).expect("tag");
        let pt = dec.update(&ct);
        assert_eq!(pt, plaintext);
        assert!(dec.finalize().is_ok());

        // Overwriting auth tag after ring fast-path update must fail finalize.
        let mut dec_bad = GcmState::new(&key, &iv, false).expect("dec_bad");
        dec_bad.set_aad(aad).expect("aad");
        dec_bad.set_tag(&tag).expect("tag");
        let _ = dec_bad.update(&ct);
        let mut wrong_tag = tag.clone();
        wrong_tag[0] ^= 0xff;
        dec_bad.set_tag(&wrong_tag).expect("wrong tag");
        let err = dec_bad.finalize().expect_err("tag overwrite must fail");
        assert!(
            err.to_string().contains("ERR_CRYPTO_INVALID_AUTH_TAG"),
            "unexpected error: {err}"
        );

        // Multi-chunk decrypt with tag pre-set falls back cleanly to streaming GCM.
        let mut dec_stream = GcmState::new(&key, &iv, false).expect("dec_stream");
        dec_stream.set_aad(aad).expect("aad");
        dec_stream.set_tag(&tag).expect("tag");
        let mut out = dec_stream.update(&[]);
        out.extend(dec_stream.update(&ct[..37]));
        out.extend(dec_stream.update(&ct[37..]));
        assert!(dec_stream.finalize().is_ok());
        assert_eq!(out, plaintext);

        // AES-192-GCM (fallback without ring algorithm) roundtrip.
        let key192 = [0x55u8; 24];
        let sealed = cipher_owned(
            "aes-192-gcm",
            &key192,
            &iv,
            aad,
            plaintext.clone(),
            true,
            false,
        )
        .expect("aes-192-gcm enc");
        let opened = cipher_owned("aes-192-gcm", &key192, &iv, aad, sealed, false, false)
            .expect("aes-192-gcm dec");
        assert_eq!(opened, plaintext);
    }
}
