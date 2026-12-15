use deno_error::{JsErrorBox, JsErrorClass};
use md5::{Digest as _, Md5};
use ring::digest;
use rquickjs::{Ctx, Exception, Object, Result, TypedArray, function::Func};

fn crypto_error(message: &str) -> JsErrorBox {
    JsErrorBox::new("Error", format!("ERR_CRYPTO_INVALID_DIGEST\0{message}"))
}

fn algorithm(name: &str) -> Option<&'static digest::Algorithm> {
    match name.to_ascii_lowercase().as_str() {
        "sha1" | "sha-1" => Some(&digest::SHA1_FOR_LEGACY_USE_ONLY),
        "sha256" | "sha-256" => Some(&digest::SHA256),
        "sha384" | "sha-384" => Some(&digest::SHA384),
        "sha512" | "sha-512" => Some(&digest::SHA512),
        _ => None,
    }
}

fn hash(name: &str, data: &[u8]) -> std::result::Result<Box<[u8]>, JsErrorBox> {
    if name.eq_ignore_ascii_case("md5") {
        return Ok(Md5::digest(data).to_vec().into_boxed_slice());
    }
    let algorithm = algorithm(name).ok_or_else(|| crypto_error(name))?;
    let digest = digest::digest(algorithm, data);
    Ok(digest.as_ref().to_vec().into_boxed_slice())
}

fn hash_op<'js>(ctx: Ctx<'js>, name: String, data: TypedArray<'js, u8>) -> Result<TypedArray<'js, u8>> {
    let bytes = unsafe { data.as_bytes() }
        .ok_or_else(|| Exception::throw_type(&ctx, "detached buffer"))?;
    let result = hash(&name, bytes).map_err(|error| Exception::throw_message(&ctx, error.get_message().as_ref()))?;
    TypedArray::new(ctx, Vec::from(result))
}

pub(crate) fn install(ctx: &Ctx<'_>) -> Result<()> {
    let ops: Object = ctx.eval("__thinpack.ops")?;
    ops.set("op_crypto_hash", Func::from(hash_op))
}
