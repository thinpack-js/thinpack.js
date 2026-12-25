mod cipher;
mod hash;
mod kdf;
mod keys;
mod rsa_cipher;
mod sign;
mod x509;

use ring::rand::{SecureRandom, SystemRandom};
use sha2::digest::{
    FixedOutput, FixedOutputReset, HashMarker, Output, OutputSizeUser, Reset, Update,
    consts::{U20, U32, U48, U64},
};
use subtle::ConstantTimeEq as _;
use thinpack_ops::{JsErrorBox, OpDecl, op2};

pub(super) const ASYNC_INLINE_LIMIT: usize = 4096;

pub(crate) const OPS: &[OpDecl] = &[
    op_crypto_random(),
    op_crypto_random_async(),
    op_crypto_random_fill(),
    op_crypto_random_uuid(),
    hash::op_crypto_hash(),
    hash::op_crypto_hash_async(),
    hash::op_crypto_hash_create(),
    hash::op_crypto_sign_create(),
    hash::op_crypto_hmac_create(),
    hash::op_crypto_hash_update(),
    hash::op_crypto_hash_digest(),
    hash::op_crypto_hash_copy(),
    hash::op_crypto_hash_drop(),
    hash::op_crypto_hmac_async(),
    op_crypto_timing_safe_equal(),
    sign::op_crypto_verify(),
    sign::op_crypto_verify_async(),
    sign::op_crypto_verify_digest(),
    sign::op_crypto_sign(),
    sign::op_crypto_sign_async(),
    sign::op_crypto_sign_digest(),
    rsa_cipher::op_crypto_rsa_cipher(),
    cipher::op_crypto_cipher_async(),
    cipher::op_crypto_cipher_create(),
    cipher::op_crypto_cipher_update(),
    cipher::op_crypto_cipher_set_aad(),
    cipher::op_crypto_cipher_set_tag(),
    cipher::op_crypto_cipher_final(),
    cipher::op_crypto_cipher_destroy(),
    kdf::op_crypto_pbkdf2(),
    kdf::op_crypto_pbkdf2_async(),
    kdf::op_crypto_scrypt(),
    kdf::op_crypto_scrypt_async(),
    kdf::op_crypto_hkdf(),
    kdf::op_crypto_hkdf_async(),
    keys::op_crypto_generate_key_pair(),
    keys::op_crypto_generate_key_pair_async(),
    keys::op_crypto_import_key(),
    keys::op_crypto_import_key_async(),
    keys::op_crypto_export_key(),
    keys::op_crypto_import_jwk(),
    keys::op_crypto_import_jwk_async(),
    keys::op_crypto_export_jwk(),
    keys::op_crypto_diffie_hellman(),
    keys::op_crypto_diffie_hellman_async(),
    x509::op_crypto_x509_certificate(),
    x509::op_crypto_x509_check_host(),
    x509::op_crypto_x509_check_email(),
    x509::op_crypto_x509_check_ip(),
    x509::op_crypto_x509_check_issued(),
    x509::op_crypto_x509_verify(),
];

macro_rules! ring_digest_adapter {
    ($name:ident, $size:ty, $alg:expr) => {
        #[derive(Clone)]
        pub(super) struct $name(ring::digest::Context);

        impl Default for $name {
            fn default() -> Self {
                Self(ring::digest::Context::new($alg))
            }
        }

        impl OutputSizeUser for $name {
            type OutputSize = $size;
        }

        impl HashMarker for $name {}

        impl Update for $name {
            fn update(&mut self, data: &[u8]) {
                self.0.update(data);
            }
        }

        impl Reset for $name {
            fn reset(&mut self) {
                self.0 = ring::digest::Context::new($alg);
            }
        }

        impl FixedOutput for $name {
            fn finalize_into(self, out: &mut Output<Self>) {
                let digest = self.0.finish();
                out.copy_from_slice(digest.as_ref());
            }
        }

        impl FixedOutputReset for $name {
            fn finalize_into_reset(&mut self, out: &mut Output<Self>) {
                let prev = std::mem::replace(&mut self.0, ring::digest::Context::new($alg));
                let digest = prev.finish();
                out.copy_from_slice(digest.as_ref());
            }
        }
    };
}

ring_digest_adapter!(RingSha1, U20, &ring::digest::SHA1_FOR_LEGACY_USE_ONLY);
ring_digest_adapter!(RingSha256, U32, &ring::digest::SHA256);
ring_digest_adapter!(RingSha384, U48, &ring::digest::SHA384);
ring_digest_adapter!(RingSha512, U64, &ring::digest::SHA512);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShaDigest {
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}

impl ShaDigest {
    const fn parse(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("sha1") || name.eq_ignore_ascii_case("sha-1") {
            Some(Self::Sha1)
        } else if name.eq_ignore_ascii_case("sha224") || name.eq_ignore_ascii_case("sha-224") {
            Some(Self::Sha224)
        } else if name.eq_ignore_ascii_case("sha256") || name.eq_ignore_ascii_case("sha-256") {
            Some(Self::Sha256)
        } else if name.eq_ignore_ascii_case("sha384") || name.eq_ignore_ascii_case("sha-384") {
            Some(Self::Sha384)
        } else if name.eq_ignore_ascii_case("sha512") || name.eq_ignore_ascii_case("sha-512") {
            Some(Self::Sha512)
        } else {
            None
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Sha1 => "sha1",
            Self::Sha224 => "sha224",
            Self::Sha256 => "sha256",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
        }
    }

    const fn digest_len(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha224 => 28,
            Self::Sha256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 => 64,
        }
    }
}

fn invalid_digest(name: &str) -> JsErrorBox {
    JsErrorBox::coded("ERR_CRYPTO_INVALID_DIGEST", name)
}

fn fill_random(buffer: &mut [u8]) -> Result<(), JsErrorBox> {
    SystemRandom::new()
        .fill(buffer)
        .map_err(|_| JsErrorBox::coded("ERR_CRYPTO_RANDOM", "system random failed"))
}

fn random(length: u32) -> Result<Vec<u8>, JsErrorBox> {
    let mut buffer = vec![0u8; length as usize];
    fill_random(&mut buffer)?;
    Ok(buffer)
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, JsErrorBox> + Send + 'static,
) -> Result<T, JsErrorBox> {
    thinpack_core::spawn_blocking(work).await?
}

#[op2]
#[buffer]
fn op_crypto_random(#[smi] length: u32) -> Result<Vec<u8>, JsErrorBox> {
    random(length)
}

#[op2(async(lazy))]
#[buffer]
async fn op_crypto_random_async(#[smi] length: u32) -> Result<Vec<u8>, JsErrorBox> {
    if (length as usize) <= ASYNC_INLINE_LIMIT {
        return random(length);
    }
    blocking(move || random(length)).await
}

#[op2]
fn op_crypto_random_fill(#[buffer] buffer: &mut [u8]) -> Result<(), JsErrorBox> {
    fill_random(buffer)
}

#[op2]
#[string]
fn op_crypto_random_uuid() -> Result<String, JsErrorBox> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0u8; 16];
    fill_random(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut out = [0u8; 36];
    let mut pos = 0;
    for (index, &byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            out[pos] = b'-';
            pos += 1;
        }
        out[pos] = HEX[usize::from(byte >> 4)];
        out[pos + 1] = HEX[usize::from(byte & 0x0f)];
        pos += 2;
    }
    Ok(String::from_utf8(out.to_vec()).expect("UUID is ASCII"))
}

#[op2]
fn op_crypto_timing_safe_equal(#[buffer] left: &[u8], #[buffer] right: &[u8]) -> bool {
    bool::from(left.ct_eq(right))
}

#[cfg(test)]
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    bytes.iter().fold(String::new(), |mut output, byte| {
        write!(&mut output, "{byte:02x}").expect("write to String");
        output
    })
}
