//! AES-CBC/CTR/GCM cipher operations.
//!
//! Streaming states follow Node's `CipherBase` update/final chunk semantics (`lib/internal/crypto/cipher.js`,
//! delegating padding and block handling to OpenSSL EVP in Node) over the `RustCrypto` `cbc`, `ctr`,
//! `aes-gcm`, and `block-padding` crates. GCM auth state mirrors `aes-gcm`'s `init_ctr`/`compute_tag`.

use aes::cipher::block_padding::{NoPadding, Padding as _, Pkcs7};
use aes::cipher::{
    BlockCipherDecrypt, BlockCipherEncrypt, BlockModeDecrypt, BlockModeEncrypt, KeyInit, KeyIvInit,
    StreamCipher,
};
use aes_gcm::aead::AeadInOut;
use aes_gcm::aead::consts::U12;
use aes_gcm::{AesGcm, Nonce};
use ghash::GHash;
use ghash::universal_hash::UniversalHash;
use subtle::ConstantTimeEq as _;
use thinpack_engine::ResourceId;
use thinpack_ops::{JsErrorBox, OpState, op2};

use super::blocking;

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

fn cipher_slice(
    algorithm: &str,
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    data: &[u8],
    encrypt: bool,
    padding: bool,
) -> Result<Vec<u8>, JsErrorBox> {
    match parse_cipher_mode(algorithm, key)? {
        CipherMode::Gcm => {
            let iv: &Nonce<U12> = iv
                .try_into()
                .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?;
            if encrypt {
                let mut output = Vec::with_capacity(data.len() + 16);
                output.extend_from_slice(data);
                gcm_encrypt_in_place(key, iv, aad, output)
            } else {
                if data.len() < 16 {
                    return Err(cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"));
                }
                let (ciphertext, tag) = data.split_at(data.len() - 16);
                gcm_decrypt_detached(key, iv, aad, ciphertext.to_vec(), tag)
            }
        }
        CipherMode::Cbc => {
            if iv.len() != 16 {
                return Err(cipher_error("ERR_CRYPTO_INVALID_IVLEN"));
            }
            if encrypt {
                cbc_encrypt(key, iv, data, padding)
            } else {
                cbc_decrypt(key, iv, data, padding)
            }
        }
        CipherMode::Ctr => {
            if iv.len() != 16 {
                return Err(cipher_error("ERR_CRYPTO_INVALID_IVLEN"));
            }
            ctr_apply_in_place(key, iv, data.to_vec())
        }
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
            let iv: &Nonce<U12> = iv
                .try_into()
                .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_IVLEN"))?;
            if encrypt {
                data.reserve_exact(16);
                gcm_encrypt_in_place(key, iv, aad, data)
            } else {
                if data.len() < 16 {
                    return Err(cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"));
                }
                let ciphertext_len = data.len() - 16;
                let tag: [u8; 16] = data[ciphertext_len..]
                    .try_into()
                    .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"))?;
                data.truncate(ciphertext_len);
                gcm_decrypt_detached(key, iv, aad, data, &tag)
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

fn gcm_encrypt_in_place(
    key: &[u8],
    iv: &Nonce<U12>,
    aad: &[u8],
    mut output: Vec<u8>,
) -> Result<Vec<u8>, JsErrorBox> {
    macro_rules! run {
        ($cipher:ty) => {{
            let cipher = <$cipher>::new_from_slice(key)
                .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_KEYLEN"))?;
            let tag = cipher
                .encrypt_inout_detached(iv, aad, output.as_mut_slice().into())
                .map_err(|_| cipher_error("ERR_CRYPTO_BAD_DECRYPT"))?;
            output.extend_from_slice(&tag);
        }};
    }
    match key.len() {
        16 => run!(aes_gcm::Aes128Gcm),
        24 => run!(AesGcm::<aes::Aes192, U12>),
        32 => run!(aes_gcm::Aes256Gcm),
        _ => return Err(cipher_error("ERR_CRYPTO_INVALID_KEYLEN")),
    }
    Ok(output)
}

fn gcm_decrypt_detached(
    key: &[u8],
    iv: &Nonce<U12>,
    aad: &[u8],
    mut output: Vec<u8>,
    tag: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    macro_rules! run {
        ($cipher:ty) => {{
            let cipher = <$cipher>::new_from_slice(key)
                .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_KEYLEN"))?;
            cipher
                .decrypt_inout_detached(
                    iv,
                    aad,
                    output.as_mut_slice().into(),
                    tag.try_into()
                        .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"))?,
                )
                .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"))?;
        }};
    }
    match key.len() {
        16 => run!(aes_gcm::Aes128Gcm),
        24 => run!(AesGcm::<aes::Aes192, U12>),
        32 => run!(aes_gcm::Aes256Gcm),
        _ => return Err(cipher_error("ERR_CRYPTO_INVALID_KEYLEN")),
    }
    Ok(output)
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

#[op2]
#[buffer]
pub(super) fn op_crypto_cipher(
    #[string] algorithm: &str,
    #[buffer] key: &[u8],
    #[buffer] iv: &[u8],
    #[buffer] aad: &[u8],
    #[buffer] data: &[u8],
    #[smi] encrypt: u32,
    #[smi] padding: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    cipher_slice(algorithm, key, iv, aad, data, encrypt != 0, padding != 0)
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

// Incremental GCM state mirroring RustCrypto aes-gcm `AesGcm::init_ctr` / `compute_tag`
// (ghash + CTR primitives) for the streaming cipher ops.
struct GHashAccum {
    ghash: GHash,
    pending: Vec<u8>,
}

impl GHashAccum {
    fn new(h: &[u8; 16]) -> Self {
        let mut key = ghash::Key::default();
        key.copy_from_slice(h);
        Self {
            ghash: GHash::new(&key),
            pending: Vec::new(),
        }
    }

    fn update_padded(&mut self, data: &[u8]) {
        self.ghash.update_padded(data);
    }

    fn update(&mut self, data: &[u8]) {
        self.pending.extend_from_slice(data);
        let full = self.pending.len() / 16 * 16;
        if full == 0 {
            return;
        }
        for chunk in self.pending[..full].as_chunks::<16>().0 {
            let mut block = ghash::Block::default();
            block.copy_from_slice(chunk);
            self.ghash.update(&[block]);
        }
        self.pending.drain(..full);
    }

    fn finalize(mut self, aad_len: u64, ciphertext_len: u64) -> [u8; 16] {
        if !self.pending.is_empty() {
            let mut block = ghash::Block::default();
            block[..self.pending.len()].copy_from_slice(&self.pending);
            self.ghash.update(&[block]);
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
}

struct GcmState {
    encrypt: bool,
    ctr: GcmCtr,
    ghash: GHashAccum,
    mask: [u8; 16],
    aad: Vec<u8>,
    aad_applied: bool,
    aad_len: u64,
    ciphertext_len: u64,
    tag: Option<[u8; 16]>,
    started: bool,
}

impl GcmState {
    fn new(key: &[u8], iv: &[u8], encrypt: bool) -> Result<Self, JsErrorBox> {
        let mut h = [0u8; 16];
        aes_encrypt_block(key, &mut h)?;
        let mut mask = [0u8; 16];
        let ctr = GcmCtr::new(key, iv, &mut mask)?;
        Ok(Self {
            encrypt,
            ctr,
            ghash: GHashAccum::new(&h),
            mask,
            aad: Vec::new(),
            aad_applied: false,
            aad_len: 0,
            ciphertext_len: 0,
            tag: None,
            started: false,
        })
    }

    fn apply_aad(&mut self) {
        if !self.aad_applied {
            self.ghash.update_padded(&self.aad);
            self.aad_applied = true;
        }
    }

    fn set_aad(&mut self, aad: &[u8]) -> Result<(), JsErrorBox> {
        if self.started {
            return Err(invalid_state("setAAD"));
        }
        self.aad.extend_from_slice(aad);
        self.aad_len = u64::try_from(self.aad.len()).expect("AAD length fits in u64");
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

    fn update(&mut self, data: &[u8]) -> Vec<u8> {
        self.started = true;
        self.apply_aad();
        let mut output = data.to_vec();
        self.ctr.apply(&mut output);
        if self.encrypt {
            self.ghash.update(&output);
        } else {
            self.ghash.update(data);
        }
        self.ciphertext_len = self
            .ciphertext_len
            .saturating_add(u64::try_from(data.len()).expect("length fits in u64"));
        output
    }

    fn finalize(mut self) -> Result<Vec<u8>, JsErrorBox> {
        self.started = true;
        self.apply_aad();
        let mut tag = self.ghash.finalize(self.aad_len, self.ciphertext_len);
        for (byte, mask) in tag.iter_mut().zip(self.mask) {
            *byte ^= mask;
        }
        if self.encrypt {
            Ok(tag.to_vec())
        } else {
            let expected = self
                .tag
                .ok_or_else(|| cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"))?;
            if !bool::from(tag.ct_eq(&expected)) {
                return Err(cipher_error("ERR_CRYPTO_INVALID_AUTH_TAG"));
            }
            Ok(Vec::new())
        }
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
    C: BlockCipherEncrypt,
    cbc::Encryptor<C>: BlockModeEncrypt,
{
    for chunk in data.as_chunks_mut::<16>().0 {
        let mut block = aes::cipher::Block::<cbc::Encryptor<C>>::default();
        block.copy_from_slice(chunk);
        cipher.encrypt_block(&mut block);
        chunk.copy_from_slice(&block);
    }
}

fn cbc_decrypt_blocks<C>(cipher: &mut cbc::Decryptor<C>, data: &mut [u8])
where
    C: BlockCipherDecrypt,
    cbc::Decryptor<C>: BlockModeDecrypt,
{
    for chunk in data.as_chunks_mut::<16>().0 {
        let mut block = aes::cipher::Block::<cbc::Decryptor<C>>::default();
        block.copy_from_slice(chunk);
        cipher.decrypt_block(&mut block);
        chunk.copy_from_slice(&block);
    }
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
    pending: Vec<u8>,
}

impl CbcEncryptState {
    fn new(key: &[u8], iv: &[u8]) -> Result<Self, JsErrorBox> {
        Ok(Self {
            cipher: CbcEncryptor::new(key, iv)?,
            pending: Vec::new(),
        })
    }

    fn update(&mut self, data: &[u8]) -> Vec<u8> {
        self.pending.extend_from_slice(data);
        let full = self.pending.len() / 16 * 16;
        if full == 0 {
            return Vec::new();
        }
        let mut output = self.pending[..full].to_vec();
        self.pending.drain(..full);
        self.cipher.encrypt_blocks(&mut output);
        output
    }

    fn finalize(mut self, padding: bool) -> Result<Vec<u8>, JsErrorBox> {
        if !padding {
            if !self.pending.is_empty() {
                return Err(cipher_error("ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH"));
            }
            return Ok(Vec::new());
        }
        let mut block = aes::cipher::Block::<aes::Aes128>::default();
        block[..self.pending.len()].copy_from_slice(&self.pending);
        Pkcs7::pad(&mut block, self.pending.len());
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
    pending: Vec<u8>,
}

impl CbcDecryptState {
    fn new(key: &[u8], iv: &[u8]) -> Result<Self, JsErrorBox> {
        Ok(Self {
            cipher: CbcDecryptor::new(key, iv)?,
            pending: Vec::new(),
        })
    }

    fn update(&mut self, data: &[u8], padding: bool) -> Vec<u8> {
        self.pending.extend_from_slice(data);
        let len = self.pending.len();
        let full = if padding && len.is_multiple_of(16) {
            len.saturating_sub(16)
        } else {
            len / 16 * 16
        };
        if full == 0 {
            return Vec::new();
        }
        let mut output = self.pending[..full].to_vec();
        self.pending.drain(..full);
        self.cipher.decrypt_blocks(&mut output);
        output
    }

    fn finalize(mut self, padding: bool) -> Result<Vec<u8>, JsErrorBox> {
        if !padding {
            if !self.pending.is_empty() {
                return Err(cipher_error("ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH"));
            }
            return Ok(Vec::new());
        }
        if self.pending.is_empty() || !self.pending.len().is_multiple_of(16) {
            return Err(cipher_error("ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH"));
        }
        let mut output = self.pending;
        self.cipher.decrypt_blocks(&mut output);
        let last = output.len() - 16;
        let mut block = aes::cipher::Block::<aes::Aes128>::default();
        block.copy_from_slice(&output[last..]);
        let unpadded = Pkcs7::unpad(&block).map_err(|_| cipher_error("ERR_CRYPTO_BAD_DECRYPT"))?;
        output.truncate(last + unpadded.len());
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::{cipher_owned, cipher_slice};

    #[test]
    fn gcm_and_ctr_roundtrip_slice_and_owned() {
        let key = [0x42u8; 32];
        let iv12 = [0x11u8; 12];
        let iv16 = [0x22u8; 16];
        let aad = b"header";
        let plaintext = b"hello thinpack aes in-place";

        let ct_slice = cipher_slice("AES-256-GCM", &key, &iv12, aad, plaintext, true, false)
            .expect("gcm slice encrypt");
        let ct_owned = cipher_owned(
            "aes-256-gcm",
            &key,
            &iv12,
            aad,
            plaintext.to_vec(),
            true,
            false,
        )
        .expect("gcm owned encrypt");
        assert_eq!(ct_slice, ct_owned);

        let pt_slice = cipher_slice("aes-256-gcm", &key, &iv12, aad, &ct_slice, false, false)
            .expect("gcm slice decrypt");
        let pt_owned = cipher_owned("aes-256-gcm", &key, &iv12, aad, ct_owned, false, false)
            .expect("gcm owned decrypt");
        assert_eq!(pt_slice, plaintext);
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

        let slice_err = cipher_slice("aes-128-cbc", &key, &iv, &[], b"short", true, false)
            .expect_err("unaligned slice must return error");
        assert!(
            slice_err
                .to_string()
                .contains("ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH"),
            "unexpected error: {slice_err}"
        );

        let owned_err = cipher_owned("aes-128-cbc", &key, &iv, &[], vec![1, 2, 3], true, false)
            .expect_err("unaligned owned buffer must return error");
        assert!(
            owned_err
                .to_string()
                .contains("ERR_OSSL_WRONG_FINAL_BLOCK_LENGTH"),
            "unexpected error: {owned_err}"
        );

        let aligned = [0x33u8; 16];
        let ciphertext = cipher_slice("aes-128-cbc", &key, &iv, &[], &aligned, true, false)
            .expect("aligned no-padding encrypt");
        let plaintext = cipher_slice("aes-128-cbc", &key, &iv, &[], &ciphertext, false, false)
            .expect("aligned no-padding decrypt");
        assert_eq!(plaintext, aligned);
    }
}
