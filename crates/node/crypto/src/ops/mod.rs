mod cipher;
mod hash;
mod kdf;
mod keys;
mod rsa_cipher;
mod sign;
mod x509;

use ring::rand::{SecureRandom, SystemRandom};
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
    JsErrorBox::coded(
        "ERR_CRYPTO_INVALID_DIGEST",
        format!("Invalid digest: {name}"),
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_digest_formats_clean_coded_message() {
        let error = invalid_digest("sha3-256");
        let message = error.get_message();
        assert_eq!(
            message,
            "ERR_CRYPTO_INVALID_DIGEST\0Invalid digest: sha3-256"
        );
        let (code, detail) = message.split_once('\0').expect("coded wire delimiter");
        assert_eq!(code, "ERR_CRYPTO_INVALID_DIGEST");
        assert!(!detail.contains('\0'));
        assert!(detail.contains("sha3-256"));
    }

    #[test]
    fn crypto_js_exposes_subtle_and_formats_invalid_digest_without_nul() {
        use thinpack_engine::rquickjs::{Context, Promise, Runtime};

        let runtime = Runtime::new().expect("create QuickJS runtime");
        let context = Context::full(&runtime).expect("create QuickJS context");
        context.with(|ctx| {
            let source = include_str!("../crypto.js");
            let harness = format!(
                r"
                class DOMException extends Error {{
                  constructor(message, name = 'Error') {{
                    super(message);
                    this.name = name;
                  }}
                }}
                globalThis.DOMException = DOMException;
                globalThis.__thinpack_dom_exception = DOMException;
                globalThis.__thinpack = {{
                  core: {{
                    ops: {{
                      op_crypto_hash_create(name) {{
                        throw new Error('ERR_CRYPTO_INVALID_DIGEST\u0000Invalid digest: ' + name);
                      }},
                      op_crypto_hash(name) {{
                        throw new Error('ERR_CRYPTO_INVALID_DIGEST\u0000Invalid digest: ' + name);
                      }},
                      op_crypto_hmac_create(name) {{
                        throw new Error('ERR_CRYPTO_INVALID_DIGEST\u0000Invalid digest: ' + name);
                      }},
                      op_crypto_random_fill(buf) {{ buf.fill(7); }},
                      op_crypto_hash_async(name) {{
                        return Promise.reject(new Error('ERR_CRYPTO_INVALID_DIGEST\u0000Invalid digest: ' + name));
                      }},
                    }},
                  }},
                }};
                const makeErr = (code) => class extends Error {{
                  constructor(msg) {{ super(msg); this.code = code; }}
                }};
                const modules = {{
                  'node:buffer': {{ Buffer: Uint8Array }},
                  'node:stream': {{ Transform: class {{}} }},
                  'node:thinpack/internal/streams/lazy_transform': class {{}},
                  'node:thinpack/internal/errors': {{
                    codes: {{
                      ERR_NOT_IMPLEMENTED: makeErr('ERR_NOT_IMPLEMENTED'),
                      ERR_INVALID_ARG_TYPE: makeErr('ERR_INVALID_ARG_TYPE'),
                      ERR_INVALID_ARG_VALUE: makeErr('ERR_INVALID_ARG_VALUE'),
                      ERR_OUT_OF_RANGE: makeErr('ERR_OUT_OF_RANGE'),
                    }},
                    opErrorParts(err) {{
                      const msg = String(err?.message ?? err);
                      const i = msg.indexOf('\u0000');
                      return i === -1 ? [undefined, undefined] : [msg.slice(0, i), msg.slice(i + 1)];
                    }},
                    opError(err) {{ return err; }},
                  }},
                  'node:thinpack/internal/validators': {{
                    validateBoolean() {{}}, validateInt32() {{}}, validateObject() {{}},
                    validateString() {{}}, validateUint32() {{}},
                  }},
                  'node:thinpack/internal/crypto/keypair': {{
                    KeyObject: class {{}}, createPrivateKey() {{}}, createPublicKey() {{}},
                    createSecretKey() {{}}, diffieHellman() {{}}, generateKeyPair() {{}},
                    generateKeyPairSync() {{}}, keyDer() {{}}, prepareSecretKey() {{}},
                  }},
                }};
                globalThis.require = (id) => modules[id];
                const module = {{ exports: {{}} }};
                {source}
                const crypto = module.exports;
                const assertEq = (a, b, msg) => {{
                  if (a !== b) throw new Error(`${{msg}}: expected ${{JSON.stringify(b)}}, got ${{JSON.stringify(a)}}`);
                }};

                assertEq(typeof crypto.subtle, 'object', 'crypto.subtle exported');
                assertEq(crypto.subtle, crypto.webcrypto.subtle, 'crypto.subtle === webcrypto.subtle');
                assertEq(typeof crypto.getRandomValues, 'function', 'getRandomValues exported');

                let caught;
                try {{ crypto.createHash('sha3-256'); }} catch (e) {{ caught = e; }}
                assertEq(caught?.code, 'ERR_CRYPTO_INVALID_DIGEST', 'createHash code');
                assertEq(caught.message.includes('\u0000'), false, 'no NUL in message');
                assertEq(caught.message.includes('sha3-256'), true, 'digest name in message');

                let caughtHash;
                try {{ crypto.hash('sha3-256', new Uint8Array(1)); }} catch (e) {{ caughtHash = e; }}
                assertEq(caughtHash?.code, 'ERR_CRYPTO_INVALID_DIGEST', 'hash() code');
                assertEq(caughtHash.message.includes('\u0000'), false, 'hash() no NUL');

                crypto.subtle.generateKey({{ name: 'Ed448' }}, true, ['sign']).then(
                  () => false,
                  (e) => e instanceof DOMException && e.name === 'NotSupportedError' && !e.message.includes('crypto.crypto.'),
                )
                "
            );
            let promise: Promise<'_> = ctx
                .eval(harness)
                .unwrap_or_else(|err| panic!("crypto.js unit test failed: {err:?}"));
            let dom_ok: bool = promise.finish().expect("settle subtle.generateKey promise");
            assert!(dom_ok);
        });
    }
}
