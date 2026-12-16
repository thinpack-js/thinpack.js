use aes::cipher::block_padding::{NoPadding, Pkcs7};
use aes::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, StreamCipher};
use aes_gcm::aead::AeadInOut;
use aes_gcm::aead::consts::U12;
use aes_gcm::{AesGcm, KeyInit as GcmKeyInit, Nonce};
use thinpack_ops::{JsErrorBox, op2};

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

fn cbc_encrypt(key: &[u8], iv: &[u8], data: &[u8], padding: bool) -> Result<Vec<u8>, JsErrorBox> {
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

fn cbc_decrypt(key: &[u8], iv: &[u8], data: &[u8], padding: bool) -> Result<Vec<u8>, JsErrorBox> {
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
