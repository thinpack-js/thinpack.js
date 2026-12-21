//! PEM framing and PKCS#8/legacy password-based encryption helpers.
//!
//! Legacy PKCS#1/SEC1 PEM follows OpenSSL's `crypto/pem/pem_lib.c` (`PEM_get_EVP_CIPHER_INFO`,
//! `PEM_ASN1_write_bio`, `PEM_do_header`) and `crypto/cipher_extra/derive_key.c`
//! (`EVP_BytesToKey`) as invoked by Node's key export/import.

use md5::{Digest as _, Md5};
use thinpack_ops::JsErrorBox;

use super::super::cipher;
use super::super::fill_random;
use super::invalid_key;

/// The cipher names Node maps to OpenSSL ciphers.
#[derive(Clone, Copy)]
pub(super) enum Cipher {
    Aes128,
    Aes192,
    Aes256,
}

impl Cipher {
    const fn key_len(self) -> usize {
        match self {
            Self::Aes128 => 16,
            Self::Aes192 => 24,
            Self::Aes256 => 32,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Aes128 => "AES-128-CBC",
            Self::Aes192 => "AES-192-CBC",
            Self::Aes256 => "AES-256-CBC",
        }
    }
}

pub(super) fn parse_cipher(name: &str) -> Result<Option<Cipher>, JsErrorBox> {
    if name.is_empty() {
        return Ok(None);
    }
    if name.eq_ignore_ascii_case("aes-128-cbc") {
        Ok(Some(Cipher::Aes128))
    } else if name.eq_ignore_ascii_case("aes-192-cbc") {
        Ok(Some(Cipher::Aes192))
    } else if name.eq_ignore_ascii_case("aes-256-cbc") {
        Ok(Some(Cipher::Aes256))
    } else {
        Err(JsErrorBox::coded(
            "ERR_CRYPTO_UNKNOWN_CIPHER",
            format!("Unknown cipher: {name}"),
        ))
    }
}

pub(super) fn encode(format: &str, label: &str, der: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    if format == "pem" {
        der::pem::encode_string(label, der::pem::LineEnding::LF, der)
            .map(String::into_bytes)
            .map_err(invalid_key)
    } else {
        Ok(der.to_vec())
    }
}

pub(super) struct PemBlock {
    pub(super) label: String,
    pub(super) headers: Vec<(String, String)>,
    pub(super) der: Vec<u8>,
}

impl PemBlock {
    pub(super) fn has_dek_info(&self) -> bool {
        self.headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("DEK-Info"))
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub(super) fn pem_block(bytes: &[u8]) -> Result<PemBlock, JsErrorBox> {
    let text =
        std::str::from_utf8(bytes).map_err(|error| invalid_key(format!("invalid PEM: {error}")))?;
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let begin = lines
        .iter()
        .position(|line| line.starts_with("-----BEGIN ") && line.ends_with("-----"))
        .ok_or_else(|| invalid_key("invalid PEM: missing pre-encapsulation boundary"))?;
    let label = lines[begin]
        .strip_prefix("-----BEGIN ")
        .and_then(|rest| rest.strip_suffix("-----"))
        .ok_or_else(|| invalid_key("invalid PEM: missing pre-encapsulation boundary"))?;
    let end_marker = format!("-----END {label}-----");
    let end = lines
        .iter()
        .enumerate()
        .skip(begin + 1)
        .find_map(|(index, line)| (*line == end_marker).then_some(index))
        .ok_or_else(|| invalid_key("invalid PEM: missing post-encapsulation boundary"))?;

    // Legacy OpenSSL PEM encryption puts Proc-Type/DEK-Info headers between the pre-encapsulation
    // boundary and a blank line (PEM_get_EVP_CIPHER_INFO). Strip them and let the RFC 7468 parser
    // validate the boundaries and base64 body.
    let mut headers = Vec::new();
    let mut body_start = begin + 1;
    while body_start < end {
        let line = lines[body_start];
        if line.is_empty() {
            body_start += 1;
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            break;
        };
        headers.push((name.trim().to_owned(), value.trim().to_owned()));
        body_start += 1;
    }
    let mut pem = format!("-----BEGIN {label}-----\n");
    for line in &lines[body_start..end] {
        if !line.is_empty() {
            pem.push_str(line);
            pem.push('\n');
        }
    }
    pem.push_str(&end_marker);
    pem.push('\n');
    let (decoded_label, der) = der::pem::decode_vec(pem.as_bytes())
        .map_err(|error| invalid_key(format!("invalid PEM: {error}")))?;
    if decoded_label != label {
        return Err(invalid_key(
            "invalid PEM: mismatched encapsulation boundaries",
        ));
    }
    Ok(PemBlock {
        label: label.to_owned(),
        headers,
        der,
    })
}

pub(super) fn encrypted_pkcs8(
    der: &[u8],
    cipher: Cipher,
    passphrase: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    let mut salt = [0u8; 16];
    let mut iv = [0u8; 16];
    fill_random(&mut salt)?;
    fill_random(&mut iv)?;

    let kdf = pkcs5::pbes2::Pbkdf2Params::hmac_sha256(2048, &salt).map_err(invalid_key)?;
    let encryption = match cipher {
        Cipher::Aes128 => pkcs5::pbes2::EncryptionScheme::Aes128Cbc { iv },
        Cipher::Aes192 => pkcs5::pbes2::EncryptionScheme::Aes192Cbc { iv },
        Cipher::Aes256 => pkcs5::pbes2::EncryptionScheme::Aes256Cbc { iv },
    };
    let parameters = pkcs5::pbes2::Parameters {
        kdf: pkcs5::pbes2::Kdf::Pbkdf2(kdf),
        encryption,
    };

    pkcs8::PrivateKeyInfoRef::try_from(der)
        .map_err(invalid_key)?
        .encrypt_with_params(parameters, passphrase)
        .map(|document| document.as_bytes().to_vec())
        .map_err(invalid_key)
}

pub(super) fn decrypt_pkcs8(der: &[u8], passphrase: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let encrypted = pkcs8::EncryptedPrivateKeyInfoRef::try_from(der).map_err(invalid_key)?;
    encrypted
        .decrypt(passphrase)
        .map(|document| document.as_bytes().to_vec())
        .map_err(invalid_key)
}

/// Encrypt legacy PKCS#1/SEC1 PEM using OpenSSL's `DEK-Info` scheme (`EVP_BytesToKey` with MD5
/// and one iteration, PKCS#7 padding).
pub(super) fn encrypt_legacy(
    format: &str,
    label: &str,
    der: &[u8],
    cipher: Cipher,
    passphrase: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    if format != "pem" {
        return Err(invalid_key(
            "encrypted PKCS#1/SEC1 keys require PEM encoding",
        ));
    }
    let mut iv = [0u8; 16];
    fill_random(&mut iv)?;
    let key = legacy_key(cipher, passphrase, &iv[..8]);
    let encrypted = cipher::cbc_encrypt(&key, &iv, der, true)?;
    let encoded = der::pem::encode_string(label, der::pem::LineEnding::LF, &encrypted)
        .map_err(invalid_key)?;
    let (begin, rest) = encoded
        .split_once('\n')
        .ok_or_else(|| invalid_key("invalid PEM output"))?;
    Ok(format!(
        "{begin}\nProc-Type: 4,ENCRYPTED\nDEK-Info: {},{}\n\n{rest}",
        cipher.name(),
        hex_upper(&iv)
    )
    .into_bytes())
}

pub(super) fn decrypt_legacy(block: &PemBlock, passphrase: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    if !block
        .header("Proc-Type")
        .is_some_and(|value| value.starts_with("4,ENCRYPTED"))
    {
        return Err(invalid_key("invalid encrypted PEM Proc-Type header"));
    }
    let dek = block
        .header("DEK-Info")
        .ok_or_else(|| invalid_key("encrypted PEM is missing DEK-Info"))?;
    let (name, iv_hex) = dek
        .split_once(',')
        .ok_or_else(|| invalid_key("invalid DEK-Info header"))?;
    let cipher =
        parse_cipher(name.trim())?.ok_or_else(|| invalid_key("invalid DEK-Info cipher"))?;
    let iv = decode_hex(iv_hex.trim())?;
    if iv.len() != 16 {
        return Err(invalid_key("invalid DEK-Info IV length"));
    }
    let key = legacy_key(cipher, passphrase, &iv[..8]);
    cipher::cbc_decrypt(&key, &iv, &block.der, true).map_err(|_| invalid_key("bad decrypt"))
}

/// OpenSSL `EVP_BytesToKey(EVP_md5(), salt = IV[..8], count = 1)` used by `PEM_do_header`.
fn legacy_key(cipher: Cipher, passphrase: &[u8], salt: &[u8]) -> Vec<u8> {
    let mut key = Vec::with_capacity(cipher.key_len());
    let mut previous = Vec::new();
    while key.len() < cipher.key_len() {
        let mut hasher = Md5::new();
        hasher.update(&previous);
        hasher.update(passphrase);
        hasher.update(salt);
        previous = hasher.finalize().to_vec();
        key.extend_from_slice(&previous);
    }
    key.truncate(cipher.key_len());
    key
}

/// Uppercase hex encoding written by OpenSSL `PEM_dek_info`.
fn hex_upper(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    output
}

fn decode_hex(hex: &str) -> Result<Vec<u8>, JsErrorBox> {
    let nibble = |byte: u8| -> Result<u8, JsErrorBox> {
        match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            b'A'..=b'F' => Ok(byte - b'A' + 10),
            _ => Err(invalid_key("invalid DEK-Info IV")),
        }
    };
    let bytes = hex.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err(invalid_key("invalid DEK-Info IV"));
    }
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| Ok((nibble(pair[0])? << 4) | nibble(pair[1])?))
        .collect()
}
