use ring::rand::SystemRandom;
use ring::signature;
use thinpack_ops::{JsErrorBox, op2};

use super::blocking;

fn sign_rsa(
    key: &[u8],
    data: &[u8],
    padding: &'static dyn signature::RsaEncoding,
) -> Result<Vec<u8>, JsErrorBox> {
    let pair = signature::RsaKeyPair::from_pkcs8(key)
        .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_INVALID_KEY", error))?;
    let rng = SystemRandom::new();
    let mut signature_bytes = vec![0u8; pair.public().modulus_len()];
    pair.sign(padding, &rng, data, &mut signature_bytes)
        .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_SIGN", error))?;
    Ok(signature_bytes)
}

fn sign(algorithm: &str, key: &[u8], data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let normalized = super::keys::normalize_private_key_der(key)?;
    let key = normalized.as_deref().unwrap_or(key);
    let invalid =
        |error: ring::error::KeyRejected| JsErrorBox::coded("ERR_CRYPTO_INVALID_KEY", error);
    match algorithm {
        "rsa-sha256" => sign_rsa(key, data, &signature::RSA_PKCS1_SHA256),
        "rsa-sha384" => sign_rsa(key, data, &signature::RSA_PKCS1_SHA384),
        "rsa-sha512" => sign_rsa(key, data, &signature::RSA_PKCS1_SHA512),
        "rsa-pss-sha256" => sign_rsa(key, data, &signature::RSA_PSS_SHA256),
        "rsa-pss-sha384" => sign_rsa(key, data, &signature::RSA_PSS_SHA384),
        "rsa-pss-sha512" => sign_rsa(key, data, &signature::RSA_PSS_SHA512),
        "ecdsa-p256-sha256" | "ecdsa-p384-sha384" => {
            let rng = SystemRandom::new();
            let signing = if algorithm == "ecdsa-p384-sha384" {
                &signature::ECDSA_P384_SHA384_FIXED_SIGNING
            } else {
                &signature::ECDSA_P256_SHA256_FIXED_SIGNING
            };
            let pair = signature::EcdsaKeyPair::from_pkcs8(signing, key, &rng).map_err(invalid)?;
            let signature_bytes = pair
                .sign(&rng, data)
                .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_SIGN", error))?;
            Ok(signature_bytes.as_ref().to_vec())
        }
        "ed25519" => {
            let pair =
                signature::Ed25519KeyPair::from_pkcs8_maybe_unchecked(key).map_err(invalid)?;
            Ok(pair.sign(data).as_ref().to_vec())
        }
        other => Err(JsErrorBox::coded(
            "ERR_CRYPTO_SIGN",
            format!("unsupported algorithm {other}"),
        )),
    }
}

fn verify(algorithm: &str, key: &[u8], signature: &[u8], data: &[u8]) -> Result<bool, JsErrorBox> {
    let algorithm: &'static dyn signature::VerificationAlgorithm = match algorithm {
        "rsa-sha256" => &signature::RSA_PKCS1_2048_8192_SHA256,
        "rsa-sha384" => &signature::RSA_PKCS1_2048_8192_SHA384,
        "rsa-sha512" => &signature::RSA_PKCS1_2048_8192_SHA512,
        "ecdsa-p256-sha256" => &signature::ECDSA_P256_SHA256_FIXED,
        "ecdsa-p384-sha384" => &signature::ECDSA_P384_SHA384_FIXED,
        "rsa-pss-sha256" => &signature::RSA_PSS_2048_8192_SHA256,
        "rsa-pss-sha384" => &signature::RSA_PSS_2048_8192_SHA384,
        "rsa-pss-sha512" => &signature::RSA_PSS_2048_8192_SHA512,
        "ed25519" => &signature::ED25519,
        other => {
            return Err(JsErrorBox::coded(
                "ERR_CRYPTO_VERIFY",
                format!("unsupported algorithm {other}"),
            ));
        }
    };
    Ok(signature::UnparsedPublicKey::new(algorithm, key)
        .verify(data, signature)
        .is_ok())
}

#[op2]
#[buffer]
pub(super) fn op_crypto_sign(
    #[string] algorithm: &str,
    #[buffer] key: &[u8],
    #[buffer] data: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    sign(algorithm, key, data)
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_crypto_sign_async(
    #[string] algorithm: String,
    #[buffer(copy)] key: Vec<u8>,
    #[buffer(copy)] data: Vec<u8>,
) -> Result<Vec<u8>, JsErrorBox> {
    blocking(move || sign(&algorithm, &key, &data)).await
}

#[op2]
pub(super) fn op_crypto_verify(
    #[string] algorithm: &str,
    #[buffer] key: &[u8],
    #[buffer] signature: &[u8],
    #[buffer] data: &[u8],
) -> Result<bool, JsErrorBox> {
    verify(algorithm, key, signature, data)
}

#[op2(async(lazy))]
pub(super) async fn op_crypto_verify_async(
    #[string] algorithm: String,
    #[buffer(copy)] key: Vec<u8>,
    #[buffer(copy)] signature: Vec<u8>,
    #[buffer(copy)] data: Vec<u8>,
) -> Result<bool, JsErrorBox> {
    blocking(move || verify(&algorithm, &key, &signature, &data)).await
}
