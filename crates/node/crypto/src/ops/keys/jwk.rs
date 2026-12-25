//! JSON Web Key import and export for the key types this module supports.

use base64ct::{Base64UrlUnpadded, Encoding as _};
use thinpack_ops::JsErrorBox;
use thinpack_ops::serde::{Deserialize, Serialize};

use super::ec;
use super::{KeyData, PrivateKey, PublicKey};

/// Flat JWK representation avoiding serde's internally-tagged `Content` and `flatten` buffering.
/// Field order preserves exact property insertion order for RSA, EC, and OKP exports.
#[derive(Default, Deserialize, Serialize)]
#[serde(crate = "thinpack_ops::serde")]
pub(super) struct Jwk {
    kty: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    n: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    e: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crv: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    x: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    y: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    d: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    p: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    q: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dq: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    qi: Option<String>,
}

pub(super) fn export_private(key: &PrivateKey) -> Result<Jwk, JsErrorBox> {
    match key {
        PrivateKey::Rsa(key) => {
            let numbers = super::rsa::private_numbers(&key.key)?;
            Ok(Jwk {
                kty: "RSA".to_owned(),
                n: Some(encode(numbers.n)),
                e: Some(encode(numbers.e)),
                d: Some(encode(numbers.d)),
                p: Some(encode(numbers.p)),
                q: Some(encode(numbers.q)),
                dp: Some(encode(numbers.dp)),
                dq: Some(encode(numbers.dq)),
                qi: Some(encode(numbers.qi)),
                ..Jwk::default()
            })
        }
        PrivateKey::Ec { key, .. } => {
            let (x, y) = encode_coordinates(&ec::public_key(key));
            Ok(Jwk {
                kty: "EC".to_owned(),
                crv: Some(ec::curve(key).jwk_name().to_owned()),
                x: Some(x),
                y: Some(y),
                d: Some(ec::with_secret_bytes(key, |bytes| encode(bytes))),
                ..Jwk::default()
            })
        }
        PrivateKey::Ed25519(key) => Ok(Jwk {
            kty: "OKP".to_owned(),
            crv: Some("Ed25519".to_owned()),
            x: Some(encode(key.verifying_key().as_bytes())),
            d: Some(encode(key.to_bytes())),
            ..Jwk::default()
        }),
        PrivateKey::X25519(key) => Ok(Jwk {
            kty: "OKP".to_owned(),
            crv: Some("X25519".to_owned()),
            x: Some(encode(x25519_dalek::PublicKey::from(key).as_bytes())),
            d: Some(encode(key.to_bytes())),
            ..Jwk::default()
        }),
    }
}

pub(super) fn export_public(key: &PublicKey) -> Jwk {
    match key {
        PublicKey::Rsa(key) => {
            let (n, e) = super::rsa::public_numbers(&key.key);
            Jwk {
                kty: "RSA".to_owned(),
                n: Some(encode(n)),
                e: Some(encode(e)),
                ..Jwk::default()
            }
        }
        PublicKey::Ec { key, .. } => {
            let (x, y) = encode_coordinates(key);
            Jwk {
                kty: "EC".to_owned(),
                crv: Some(ec::public_curve(key).jwk_name().to_owned()),
                x: Some(x),
                y: Some(y),
                ..Jwk::default()
            }
        }
        PublicKey::Ed25519(key) => Jwk {
            kty: "OKP".to_owned(),
            crv: Some("Ed25519".to_owned()),
            x: Some(encode(key.as_bytes())),
            ..Jwk::default()
        },
        PublicKey::X25519(key) => Jwk {
            kty: "OKP".to_owned(),
            crv: Some("X25519".to_owned()),
            x: Some(encode(key.as_bytes())),
            ..Jwk::default()
        },
    }
}

pub(super) fn import(jwk: &Jwk, as_private: bool) -> Result<KeyData, JsErrorBox> {
    if as_private {
        KeyData::from_private(&private_key(jwk)?)
    } else {
        KeyData::from_public(&public_key(jwk)?)
    }
}

fn require_field<'a>(value: Option<&'a str>, field: &str) -> Result<&'a str, JsErrorBox> {
    value.ok_or_else(|| invalid_jwk(&format!("JWK is missing required parameter `{field}`")))
}

fn private_key(jwk: &Jwk) -> Result<PrivateKey, JsErrorBox> {
    match jwk.kty.as_str() {
        "RSA" => {
            let modulus = require_field(jwk.n.as_deref(), "n")?;
            let exponent = require_field(jwk.e.as_deref(), "e")?;
            let (Some(private_exponent), Some(prime1), Some(prime2), Some(_), Some(_), Some(_)) =
                (&jwk.d, &jwk.p, &jwk.q, &jwk.dp, &jwk.dq, &jwk.qi)
            else {
                return Err(invalid_jwk("JWK is missing private parameters"));
            };
            Ok(PrivateKey::Rsa(super::rsa::from_jwk_private(
                &decode(modulus)?,
                &decode(exponent)?,
                &decode(private_exponent)?,
                &decode(prime1)?,
                &decode(prime2)?,
            )?))
        }
        "EC" => {
            let crv = require_field(jwk.crv.as_deref(), "crv")?;
            let x = require_field(jwk.x.as_deref(), "x")?;
            let y = require_field(jwk.y.as_deref(), "y")?;
            let Some(d) = jwk.d.as_deref() else {
                return Err(invalid_jwk("JWK is missing private parameters"));
            };
            let curve = curve(crv)?;
            Ok(PrivateKey::Ec {
                key: ec::from_jwk_private(curve, &decode(x)?, &decode(y)?, &decode(d)?)?,
                explicit: false,
            })
        }
        "OKP" => {
            let crv = require_field(jwk.crv.as_deref(), "crv")?;
            let x = require_field(jwk.x.as_deref(), "x")?;
            let Some(d) = jwk.d.as_deref() else {
                return Err(invalid_jwk("JWK is missing private parameters"));
            };
            okp_private(crv, x, d)
        }
        other => Err(invalid_jwk(&format!("Unsupported JWK key type `{other}`"))),
    }
}

fn public_key(jwk: &Jwk) -> Result<PublicKey, JsErrorBox> {
    match jwk.kty.as_str() {
        "RSA" => {
            let modulus = require_field(jwk.n.as_deref(), "n")?;
            let exponent = require_field(jwk.e.as_deref(), "e")?;
            Ok(PublicKey::Rsa(super::rsa::from_jwk_public(
                &decode(modulus)?,
                &decode(exponent)?,
            )?))
        }
        "EC" => {
            let crv = require_field(jwk.crv.as_deref(), "crv")?;
            let x = require_field(jwk.x.as_deref(), "x")?;
            let y = require_field(jwk.y.as_deref(), "y")?;
            let curve = curve(crv)?;
            Ok(PublicKey::Ec {
                key: ec::from_jwk_public(curve, &decode(x)?, &decode(y)?)?,
                explicit: false,
            })
        }
        "OKP" => {
            let crv = require_field(jwk.crv.as_deref(), "crv")?;
            let x = require_field(jwk.x.as_deref(), "x")?;
            okp_public(crv, x)
        }
        other => Err(invalid_jwk(&format!("Unsupported JWK key type `{other}`"))),
    }
}

fn okp_private(curve: &str, x: &str, d: &str) -> Result<PrivateKey, JsErrorBox> {
    let seed = decode(d)?;
    let x = decode(x)?;
    match curve {
        "Ed25519" => {
            let seed: [u8; 32] = seed
                .try_into()
                .map_err(|_| invalid_jwk("Ed25519 private key has the wrong length"))?;
            let key = ed25519_dalek::SigningKey::from_bytes(&seed);
            if key.verifying_key().as_bytes() != x.as_slice() {
                return Err(invalid_jwk("JWK public key does not match its private key"));
            }
            Ok(PrivateKey::Ed25519(key))
        }
        "X25519" => {
            let seed: [u8; 32] = seed
                .try_into()
                .map_err(|_| invalid_jwk("X25519 private key has the wrong length"))?;
            let key = x25519_dalek::StaticSecret::from(seed);
            if x25519_dalek::PublicKey::from(&key).as_bytes() != x.as_slice() {
                return Err(invalid_jwk("JWK public key does not match its private key"));
            }
            Ok(PrivateKey::X25519(key))
        }
        other => Err(unsupported_curve(other)),
    }
}

fn okp_public(curve: &str, x: &str) -> Result<PublicKey, JsErrorBox> {
    let bytes = decode(x)?;
    match curve {
        "Ed25519" => {
            let bytes: [u8; 32] = bytes
                .try_into()
                .map_err(|_| invalid_jwk("Ed25519 public key has the wrong length"))?;
            Ok(PublicKey::Ed25519(
                ed25519_dalek::VerifyingKey::from_bytes(&bytes)
                    .map_err(|error| invalid_jwk(&error.to_string()))?,
            ))
        }
        "X25519" => {
            let bytes: [u8; 32] = bytes
                .try_into()
                .map_err(|_| invalid_jwk("X25519 public key has the wrong length"))?;
            Ok(PublicKey::X25519(x25519_dalek::PublicKey::from(bytes)))
        }
        other => Err(unsupported_curve(other)),
    }
}

fn curve(name: &str) -> Result<ec::Curve, JsErrorBox> {
    ec::Curve::from_jwk_name(name).ok_or_else(|| unsupported_curve(name))
}

fn encode_coordinates(key: &ec::Public) -> (String, String) {
    ec::with_public_point(key, |point| {
        let (x, y) = point[1..].split_at((point.len() - 1) / 2);
        (encode(x), encode(y))
    })
}

fn unsupported_curve(name: &str) -> JsErrorBox {
    JsErrorBox::coded(
        "ERR_CRYPTO_JWK_UNSUPPORTED_CURVE",
        format!("Unsupported JWK curve `{name}`"),
    )
}

fn encode(bytes: impl AsRef<[u8]>) -> String {
    Base64UrlUnpadded::encode_string(bytes.as_ref())
}

fn decode(value: &str) -> Result<Vec<u8>, JsErrorBox> {
    Base64UrlUnpadded::decode_vec(value)
        .map_err(|_| invalid_jwk("Invalid base64url encoded JWK parameter"))
}

fn invalid_jwk(message: &str) -> JsErrorBox {
    JsErrorBox::coded("ERR_CRYPTO_INVALID_JWK", message)
}
