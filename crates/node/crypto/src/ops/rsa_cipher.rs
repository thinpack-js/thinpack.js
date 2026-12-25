//! RSA encryption helpers: `publicEncrypt`, `privateDecrypt`, `privateEncrypt` and
//! `publicDecrypt`.
//!
//! The padding schemes follow Node's OpenSSL provider behavior: PKCS#1 v1.5 encryption uses
//! implicit rejection on private decryption, type 1 padding carries private-key encryption, and
//! OAEP uses independently selectable label and MGF1 hashes.

use std::cmp::Ordering;

use getrandom::SysRng;
use rsa::hazmat::{rsa_decrypt_and_check, rsa_encrypt};
use rsa::traits::PublicKeyParts as _;
use rsa::{BoxedUint, Pkcs1v15Encrypt, PrivateKey, PublicKey};
use subtle::{Choice, ConditionallySelectable as _, ConstantTimeEq as _};
use thinpack_ops::{JsErrorBox, op2};

use super::{hash, keys};

const RSA_PKCS1_PADDING: u32 = 1;
const RSA_NO_PADDING: u32 = 3;
const RSA_PKCS1_OAEP_PADDING: u32 = 4;

fn error(code: &str, message: &str) -> JsErrorBox {
    JsErrorBox::coded(code, message)
}

fn data_too_large() -> JsErrorBox {
    error(
        "ERR_OSSL_RSA_DATA_TOO_LARGE_FOR_KEY_SIZE",
        "error:0200006E:rsa routines::data too large for key size",
    )
}

fn data_too_small_for_key_size() -> JsErrorBox {
    error(
        "ERR_OSSL_RSA_DATA_TOO_SMALL_FOR_KEY_SIZE",
        "error:0200007A:rsa routines::data too small for key size",
    )
}

fn data_too_small() -> JsErrorBox {
    error(
        "ERR_OSSL_RSA_DATA_TOO_SMALL",
        "error:0200006F:rsa routines::data too small",
    )
}

fn data_greater_than_mod_len() -> JsErrorBox {
    error(
        "ERR_OSSL_RSA_DATA_GREATER_THAN_MOD_LEN",
        "error:0200006C:rsa routines::data greater than mod len",
    )
}

fn data_too_large_for_modulus() -> JsErrorBox {
    error(
        "ERR_OSSL_RSA_DATA_TOO_LARGE_FOR_MODULUS",
        "error:02000084:rsa routines::data too large for modulus",
    )
}

fn invalid_padding() -> JsErrorBox {
    error(
        "ERR_OSSL_RSA_INVALID_PADDING",
        "error:0200008A:rsa routines::invalid padding",
    )
}

fn block_type_is_not_01() -> JsErrorBox {
    error(
        "ERR_OSSL_RSA_BLOCK_TYPE_IS_NOT_01",
        "error:0200006A:rsa routines::block type is not 01",
    )
}

fn bad_fixed_header() -> JsErrorBox {
    error(
        "ERR_OSSL_RSA_BAD_FIXED_HEADER_DECRYPT",
        "error:02000066:rsa routines::bad fixed header decrypt",
    )
}

fn bad_pad_byte_count() -> JsErrorBox {
    error(
        "ERR_OSSL_RSA_BAD_PAD_BYTE_COUNT",
        "error:02000067:rsa routines::bad pad byte count",
    )
}

fn null_before_block_missing() -> JsErrorBox {
    error(
        "ERR_OSSL_RSA_NULL_BEFORE_BLOCK_MISSING",
        "error:02000071:rsa routines::null before block missing",
    )
}

fn oaep_decoding_error() -> JsErrorBox {
    error(
        "ERR_OSSL_RSA_OAEP_DECODING_ERROR",
        "error:02000079:rsa routines::oaep decoding error",
    )
}

fn invalid_digest() -> JsErrorBox {
    error("ERR_OSSL_EVP_INVALID_DIGEST", "Invalid digest used")
}

fn unsupported_padding() -> JsErrorBox {
    error(
        "ERR_OSSL_ILLEGAL_OR_UNSUPPORTED_PADDING_MODE",
        "error:1C8000A5:Provider routines::illegal or unsupported padding mode",
    )
}

fn unknown_padding() -> JsErrorBox {
    error(
        "ERR_OSSL_RSA_UNKNOWN_PADDING_TYPE",
        "error:02000076:rsa routines::unknown padding type",
    )
}

fn operation_not_supported() -> JsErrorBox {
    error(
        "ERR_OSSL_OPERATION_NOT_SUPPORTED_FOR_THIS_KEYTYPE",
        "error:1C8000B2:Provider routines::operation not supported for this keytype",
    )
}

fn private_operation_failed() -> JsErrorBox {
    error(
        "ERR_CRYPTO_OPERATION_FAILED",
        "RSA private operation failed",
    )
}

fn os2ip(input: &[u8], precision: u32) -> Result<BoxedUint, JsErrorBox> {
    BoxedUint::from_be_slice(input, precision).map_err(|_| data_greater_than_mod_len())
}

fn i2osp(value: &BoxedUint, length: usize) -> Vec<u8> {
    let bytes = value.to_be_bytes_trimmed_vartime();
    let mut output = vec![0u8; length];
    let tail = &bytes[bytes.len().saturating_sub(length)..];
    output[length - tail.len()..].copy_from_slice(tail);
    output
}

/// Fixed-width constant-time I2OSP over `BoxedUint::to_be_bytes()` so leading zero bytes
/// of decrypted RSA representatives are never leaked by variable-time trimming.
fn i2osp_ct(value: &BoxedUint, length: usize) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    if bytes.len() >= length {
        bytes[bytes.len() - length..].to_vec()
    } else {
        let mut output = vec![0u8; length];
        output[length - bytes.len()..].copy_from_slice(&bytes);
        output
    }
}

pub(super) fn public_transform(key: &PublicKey, input: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let representative = os2ip(input, key.n_bits_precision())?;
    if representative >= *key.n().as_ref() {
        return Err(data_too_large_for_modulus());
    }
    let result = rsa_encrypt(key, &representative).map_err(|_| private_operation_failed())?;
    Ok(i2osp(&result, key.size()))
}

pub(super) fn private_transform(key: &PrivateKey, input: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let representative = os2ip(input, key.n_bits_precision())?;
    if representative >= *key.n().as_ref() {
        return Err(data_too_large_for_modulus());
    }
    let mut rng = SysRng;
    let result = rsa_decrypt_and_check(key, Some(&mut rng), &representative)
        .map_err(|_| private_operation_failed())?;
    Ok(i2osp_ct(&result, key.size()))
}

fn fill_nonzero(buffer: &mut [u8]) -> Result<(), JsErrorBox> {
    super::fill_random(buffer)?;
    for byte in buffer {
        while *byte == 0 {
            super::fill_random(std::slice::from_mut(byte))?;
        }
    }
    Ok(())
}

pub(super) fn mgf1_xor(output: &mut [u8], seed: &[u8], digest: &str) -> Result<(), JsErrorBox> {
    let mut counter: u32 = 0;
    let mut offset = 0;
    let mut input = Vec::with_capacity(seed.len() + 4);
    input.extend_from_slice(seed);
    input.resize(seed.len() + 4, 0);
    let mut block = [0u8; 64];
    while offset < output.len() {
        input[seed.len()..].copy_from_slice(&counter.to_be_bytes());
        let block_len = hash::hash_into(digest, &input, &mut block)?;
        let take = block_len.min(output.len() - offset);
        for (byte, mask) in output[offset..offset + take].iter_mut().zip(&block[..take]) {
            *byte ^= mask;
        }
        offset += take;
        counter = counter.checked_add(1).ok_or_else(invalid_digest)?;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OaepDigest {
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
    Md5,
    Blake2b512,
    Blake2s256,
}

impl OaepDigest {
    const fn parse(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("sha1") || name.eq_ignore_ascii_case("sha-1") {
            Some(Self::Sha1)
        } else if name.eq_ignore_ascii_case("sha224")
            || name.eq_ignore_ascii_case("sha-224")
            || name.eq_ignore_ascii_case("rsa-sha224")
        {
            Some(Self::Sha224)
        } else if name.eq_ignore_ascii_case("sha256") || name.eq_ignore_ascii_case("sha-256") {
            Some(Self::Sha256)
        } else if name.eq_ignore_ascii_case("sha384") || name.eq_ignore_ascii_case("sha-384") {
            Some(Self::Sha384)
        } else if name.eq_ignore_ascii_case("sha512") || name.eq_ignore_ascii_case("sha-512") {
            Some(Self::Sha512)
        } else if name.eq_ignore_ascii_case("md5") {
            Some(Self::Md5)
        } else if name.eq_ignore_ascii_case("blake2b512")
            || name.eq_ignore_ascii_case("blake2b-512")
        {
            Some(Self::Blake2b512)
        } else if name.eq_ignore_ascii_case("blake2s256")
            || name.eq_ignore_ascii_case("blake2s-256")
        {
            Some(Self::Blake2s256)
        } else {
            None
        }
    }

    const fn digest_len(self) -> usize {
        match self {
            Self::Md5 => 16,
            Self::Sha1 => 20,
            Self::Sha224 => 28,
            Self::Sha256 | Self::Blake2s256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 | Self::Blake2b512 => 64,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Sha1 => "sha1",
            Self::Sha224 => "sha224",
            Self::Sha256 => "sha256",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
            Self::Md5 => "md5",
            Self::Blake2b512 => "blake2b512",
            Self::Blake2s256 => "blake2s256",
        }
    }
}

fn validate_digests(
    oaep_hash: &str,
    mgf1_hash: &str,
) -> Result<(OaepDigest, OaepDigest), JsErrorBox> {
    let oaep = OaepDigest::parse(oaep_hash).ok_or_else(invalid_digest)?;
    let mgf1 = OaepDigest::parse(mgf1_hash).ok_or_else(invalid_digest)?;
    Ok((oaep, mgf1))
}

/// RFC 8017 §7.1.1 RSAES-OAEP-ENCRYPT for both same-digest and cross-MGF1 inputs.
fn oaep_encrypt(
    key: &PublicKey,
    data: &[u8],
    oaep_hash: OaepDigest,
    mgf1_hash: OaepDigest,
    label: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    let k = key.size();
    let h_len = oaep_hash.digest_len();
    if k < 2 * h_len + 2 || data.len() > k - 2 * h_len - 2 {
        return Err(data_too_large());
    }

    let mut label_hash = [0u8; 64];
    hash::hash_into(oaep_hash.name(), label, &mut label_hash)?;
    let mut encoded = vec![0u8; k];
    let (_, payload) = encoded.split_at_mut(1);
    let (seed, db) = payload.split_at_mut(h_len);
    super::fill_random(seed)?;
    db[..h_len].copy_from_slice(&label_hash[..h_len]);
    let separator = db.len() - data.len() - 1;
    db[separator] = 1;
    db[separator + 1..].copy_from_slice(data);
    mgf1_xor(db, seed, mgf1_hash.name())?;
    mgf1_xor(seed, db, mgf1_hash.name())?;
    public_transform(key, &encoded)
}

fn oaep_decrypt(
    key: &PrivateKey,
    ciphertext: &[u8],
    oaep_hash: OaepDigest,
    mgf1_hash: OaepDigest,
    label: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    let k = key.size();
    let h_len = oaep_hash.digest_len();
    if ciphertext.len() > k {
        return Err(data_greater_than_mod_len());
    }
    if ciphertext.is_empty() {
        return Err(data_too_small());
    }
    if ciphertext.len() != k || k < 2 * h_len + 2 {
        return Err(oaep_decoding_error());
    }
    let representative = os2ip(ciphertext, key.n_bits_precision())?;
    if representative >= *key.n().as_ref() {
        return Err(data_too_large_for_modulus());
    }

    // Constant-time RFC 8017 §7.1.2 OAEP unpadding for both same-digest and cross-digest
    // inputs. Enforces `em[0] == 0` in constant time (unlike `rsa 0.10`'s `Oaep::decrypt`,
    // which ignores `em[0]`) and uses fixed-width `i2osp_ct` to prevent Manger timing leaks.
    let mut rng = SysRng;
    let decrypted = rsa_decrypt_and_check(key, Some(&mut rng), &representative)
        .map_err(|_| oaep_decoding_error())?;
    let mut encoded = i2osp_ct(&decrypted, k);
    let first_ok = encoded[0].ct_eq(&0u8);
    let (_, payload) = encoded.split_at_mut(1);
    let (seed, db) = payload.split_at_mut(h_len);
    mgf1_xor(seed, db, mgf1_hash.name())?;
    mgf1_xor(db, seed, mgf1_hash.name())?;

    let mut expected_hash = [0u8; 64];
    hash::hash_into(oaep_hash.name(), label, &mut expected_hash)?;
    let hash_ok = db[..h_len].ct_eq(&expected_hash[..h_len]);
    let mut looking_for_sep = Choice::from(1u8);
    let mut sep_index = 0u32;
    let mut bad_ps = Choice::from(0u8);
    for (index, &byte) in db[h_len..].iter().enumerate() {
        let is_zero = byte.ct_eq(&0u8);
        let is_one = byte.ct_eq(&1u8);
        let idx = u32::try_from(index).expect("RSA modulus fits u32");
        sep_index.conditional_assign(&idx, looking_for_sep & is_one);
        looking_for_sep &= !is_one;
        bad_ps |= looking_for_sep & !is_zero;
    }
    let valid = first_ok & hash_ok & !bad_ps & !looking_for_sep;
    if !bool::from(valid) {
        return Err(oaep_decoding_error());
    }
    Ok(db[h_len + sep_index as usize + 1..].to_vec())
}

fn pkcs1_encrypt(key: &PublicKey, data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let k = key.size();
    if data.len() + 11 > k {
        return Err(data_too_large());
    }
    let mut encoded = vec![0u8; k];
    encoded[1] = 2;
    let padding_len = k - data.len() - 3;
    fill_nonzero(&mut encoded[2..2 + padding_len])?;
    encoded[2 + padding_len] = 0;
    encoded[3 + padding_len..].copy_from_slice(data);
    public_transform(key, &encoded)
}

fn pkcs1_decrypt(key: &PrivateKey, ciphertext: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let k = key.size();
    if ciphertext.len() > k {
        return Err(data_greater_than_mod_len());
    }
    if ciphertext.is_empty() {
        return Err(data_too_small());
    }
    let mut padded = vec![0u8; k];
    padded[k - ciphertext.len()..].copy_from_slice(ciphertext);
    let representative = os2ip(&padded, key.n_bits_precision())?;
    if representative >= *key.n().as_ref() {
        return Err(data_too_large_for_modulus());
    }
    key.decrypt(Pkcs1v15Encrypt, &padded)
        .map_err(|_| private_operation_failed())
}

fn pkcs1_private_encrypt(key: &PrivateKey, data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let k = key.size();
    if data.len() + 11 > k {
        return Err(data_too_large());
    }
    let mut encoded = vec![0xffu8; k];
    encoded[0] = 0;
    encoded[1] = 1;
    let separator = k - data.len() - 1;
    encoded[separator] = 0;
    encoded[separator + 1..].copy_from_slice(data);
    private_transform(key, &encoded)
}

fn pkcs1_public_decrypt(key: &PublicKey, ciphertext: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let k = key.size();
    if ciphertext.len() > k {
        return Err(data_greater_than_mod_len());
    }
    let encoded = public_transform(key, ciphertext)?;
    if encoded[0] != 0 {
        return Err(invalid_padding());
    }
    if encoded[1] != 1 {
        return Err(block_type_is_not_01());
    }
    let mut separator = 2;
    while separator < encoded.len() && encoded[separator] == 0xff {
        separator += 1;
    }
    if separator == encoded.len() {
        return Err(null_before_block_missing());
    }
    if encoded[separator] != 0 {
        return Err(bad_fixed_header());
    }
    if separator < 10 {
        return Err(bad_pad_byte_count());
    }
    Ok(encoded[separator + 1..].to_vec())
}

fn exact_length(data: &[u8], k: usize) -> Result<(), JsErrorBox> {
    match data.len().cmp(&k) {
        Ordering::Less => Err(data_too_small_for_key_size()),
        Ordering::Greater => Err(data_too_large()),
        Ordering::Equal => Ok(()),
    }
}

fn pss_error(operation: &str) -> JsErrorBox {
    if operation == "private-encrypt" {
        unsupported_padding()
    } else {
        operation_not_supported()
    }
}

fn rsa_cipher(
    operation: &str,
    key_der: &[u8],
    data: &[u8],
    padding: u32,
    oaep_hash: Option<&str>,
    mgf1_hash: Option<&str>,
    oaep_label: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    let oaep_hash = oaep_hash.unwrap_or("sha1");
    let mgf1_hash = mgf1_hash.unwrap_or(oaep_hash);
    match operation {
        "public-encrypt" => {
            let (key, pss) = keys::rsa_public_key(key_der)?;
            if pss {
                return Err(pss_error(operation));
            }
            let (oaep_hash, mgf1_hash) = validate_digests(oaep_hash, mgf1_hash)?;
            match padding {
                RSA_PKCS1_OAEP_PADDING => {
                    oaep_encrypt(&key, data, oaep_hash, mgf1_hash, oaep_label)
                }
                RSA_PKCS1_PADDING => pkcs1_encrypt(&key, data),
                RSA_NO_PADDING => {
                    exact_length(data, key.size())?;
                    public_transform(&key, data)
                }
                _ => Err(unknown_padding()),
            }
        }
        "private-decrypt" => {
            let (key, pss) = keys::rsa_private_key(key_der)?;
            if pss {
                return Err(pss_error(operation));
            }
            let (oaep_hash, mgf1_hash) = validate_digests(oaep_hash, mgf1_hash)?;
            match padding {
                RSA_PKCS1_OAEP_PADDING => {
                    oaep_decrypt(&key, data, oaep_hash, mgf1_hash, oaep_label)
                }
                RSA_PKCS1_PADDING => pkcs1_decrypt(&key, data),
                RSA_NO_PADDING => {
                    if data.len() > key.size() {
                        return Err(data_greater_than_mod_len());
                    }
                    if data.is_empty() {
                        return Err(data_too_small());
                    }
                    private_transform(&key, data)
                }
                _ => Err(unknown_padding()),
            }
        }
        "private-encrypt" => {
            let (key, pss) = keys::rsa_private_key(key_der)?;
            if pss {
                return Err(pss_error(operation));
            }
            let _ = validate_digests(oaep_hash, mgf1_hash)?;
            match padding {
                RSA_PKCS1_PADDING => pkcs1_private_encrypt(&key, data),
                RSA_NO_PADDING => {
                    exact_length(data, key.size())?;
                    private_transform(&key, data)
                }
                _ => Err(unsupported_padding()),
            }
        }
        "public-decrypt" => {
            let (key, pss) = keys::rsa_public_key(key_der)?;
            if pss {
                return Err(pss_error(operation));
            }
            let _ = validate_digests(oaep_hash, mgf1_hash)?;
            match padding {
                RSA_PKCS1_PADDING => pkcs1_public_decrypt(&key, data),
                RSA_NO_PADDING => {
                    if data.len() > key.size() {
                        return Err(data_greater_than_mod_len());
                    }
                    public_transform(&key, data)
                }
                _ => Err(unsupported_padding()),
            }
        }
        _ => Err(JsErrorBox::coded(
            "ERR_CRYPTO_OPERATION_FAILED",
            format!("unsupported RSA operation `{operation}`"),
        )),
    }
}

#[op2]
#[buffer]
pub(super) fn op_crypto_rsa_cipher(
    #[string] operation: &str,
    #[buffer] key_der: &[u8],
    #[buffer] data: &[u8],
    #[smi] padding: u32,
    #[string] oaep_hash: Option<&str>,
    #[string] mgf1_hash: Option<&str>,
    #[buffer] oaep_label: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    rsa_cipher(
        operation, key_der, data, padding, oaep_hash, mgf1_hash, oaep_label,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oaep_decrypt_rejects_nonzero_leading_byte_for_same_and_cross_digest() {
        let private = PrivateKey::new(&mut SysRng, 1024).expect("rsa keygen");
        let public = PublicKey::from(&private);
        let k = public.size();
        let message = b"rfc8017-em0-check";
        let label = b"lbl";

        for (oaep_hash, mgf1_hash) in [
            (OaepDigest::Sha256, OaepDigest::Sha256),
            (OaepDigest::Sha256, OaepDigest::Sha1),
        ] {
            let valid_ct =
                oaep_encrypt(&public, message, oaep_hash, mgf1_hash, label).expect("encrypt");
            let pt =
                oaep_decrypt(&private, &valid_ct, oaep_hash, mgf1_hash, label).expect("decrypt");
            assert_eq!(pt, message);

            // Craft an encoded message with identical valid OAEP payload except `em[0] = 1`.
            let h_len = oaep_hash.digest_len();
            let mut em = vec![0u8; k];
            em[0] = 1;
            let (_, payload) = em.split_at_mut(1);
            let (seed, db) = payload.split_at_mut(h_len);
            seed.fill(0x42);
            let label_hash = hash::hash(oaep_hash.name(), label).expect("label hash");
            db[..h_len].copy_from_slice(&label_hash);
            let sep = db.len() - message.len() - 1;
            db[sep] = 1;
            db[sep + 1..].copy_from_slice(message);
            mgf1_xor(db, seed, mgf1_hash.name()).expect("mgf1 db");
            mgf1_xor(seed, db, mgf1_hash.name()).expect("mgf1 seed");
            let malleable_ct = public_transform(&public, &em).expect("raw encrypt");

            let err = oaep_decrypt(&private, &malleable_ct, oaep_hash, mgf1_hash, label)
                .expect_err("em[0] != 0 must be rejected");
            assert!(
                err.to_string().contains("ERR_OSSL_RSA_OAEP_DECODING_ERROR"),
                "unexpected error: {err}"
            );
        }
    }

    #[test]
    fn oaep_roundtrip_all_digests_labels_and_boundary_errors() {
        let private = PrivateKey::new(&mut SysRng, 2048).expect("rsa keygen");
        let public = PublicKey::from(&private);
        let k = public.size();

        for digest in [
            OaepDigest::Sha1,
            OaepDigest::Sha224,
            OaepDigest::Sha256,
            OaepDigest::Sha384,
            OaepDigest::Sha512,
            OaepDigest::Md5,
            OaepDigest::Blake2b512,
            OaepDigest::Blake2s256,
        ] {
            let max_len = k - 2 * digest.digest_len() - 2;
            for (msg, label) in [
                (&b""[..], &b""[..]),
                (&b"oaep-vector"[..], &b"oaep-label"[..]),
            ] {
                let ct = oaep_encrypt(&public, msg, digest, digest, label).expect("encrypt");
                let pt = oaep_decrypt(&private, &ct, digest, digest, label).expect("decrypt");
                assert_eq!(pt, msg);
                let wrong_label_err = oaep_decrypt(&private, &ct, digest, digest, b"wrong")
                    .expect_err("wrong label must fail");
                assert!(
                    wrong_label_err
                        .to_string()
                        .contains("ERR_OSSL_RSA_OAEP_DECODING_ERROR")
                );
            }
            let max_msg = vec![0x5au8; max_len];
            let ct = oaep_encrypt(&public, &max_msg, digest, digest, b"").expect("max encrypt");
            assert_eq!(
                oaep_decrypt(&private, &ct, digest, digest, b"").expect("max decrypt"),
                max_msg
            );
            let oversize = vec![0x5au8; max_len + 1];
            let err = oaep_encrypt(&public, &oversize, digest, digest, b"")
                .expect_err("oversize must fail");
            assert!(
                err.to_string()
                    .contains("ERR_OSSL_RSA_DATA_TOO_LARGE_FOR_KEY_SIZE")
            );
        }
    }
}
