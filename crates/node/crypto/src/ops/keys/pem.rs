//! PEM framing and PKCS#8 password-based encryption helpers.

use thinpack_ops::JsErrorBox;

use super::super::fill_random;
use super::invalid_key;

/// The cipher names Node maps to OpenSSL ciphers. Only the modern PKCS#8 path is supported;
/// the legacy PKCS#1/SEC1 PEM encryption needs `DEK-Info` handling that `RustCrypto` does not
/// offer.
#[derive(Clone, Copy)]
pub(super) enum Cipher {
    Aes128,
    Aes192,
    Aes256,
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

pub(super) fn pem_block(bytes: &[u8]) -> Result<(&str, Vec<u8>), JsErrorBox> {
    der::pem::decode_vec(bytes).map_err(|error| invalid_key(format!("invalid PEM: {error}")))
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

pub(super) fn legacy_cipher() -> JsErrorBox {
    JsErrorBox::coded(
        "ERR_CRYPTO_OPERATION_FAILED",
        "encrypted PKCS#1/SEC1 PEM is not supported; export pkcs8 instead",
    )
}
