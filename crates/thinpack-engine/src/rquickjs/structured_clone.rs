//! Raw `QuickJS` object-codec helpers for structured clone.
//!
//! JavaScript in `core.rs` prepares an envelope graph containing only values the
//! `QuickJS` object writer understands, and resolves that envelope after decoding.
//! This module owns the raw `JS_WriteObject2`/`JS_ReadObject2` calls, the wire
//! framing header and the lifetime pins for shared backing stores carried by a
//! serialized message.

use std::ffi::{c_int, c_void};
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use rquickjs::{Array, Ctx, Exception, Function, TypedArray, Value, qjs};
use rustc_hash::FxHashMap;

use super::sab;
use super::timers::js_u32_from_f64;

const WIRE_MAGIC: &[u8; 4] = b"TPSC";
const WIRE_VERSION: u8 = 1;
const WIRE_HEADER_LENGTH: usize = 4 + 1 + 4 + 4;

const WRITE_FLAGS: u32 = qjs::JS_WRITE_OBJ_SAB | qjs::JS_WRITE_OBJ_REFERENCE;
const READ_FLAGS_BASE: u32 = qjs::JS_READ_OBJ_REFERENCE;
const READ_FLAGS_SAB: u32 = qjs::JS_READ_OBJ_SAB | qjs::JS_READ_OBJ_REFERENCE;

#[derive(Debug)]
struct PinEntry {
    pointers: Vec<usize>,
}

static NEXT_PIN_ID: AtomicU32 = AtomicU32::new(1);
static PINS: LazyLock<Mutex<FxHashMap<u32, PinEntry>>> =
    LazyLock::new(|| Mutex::new(FxHashMap::default()));

fn pins() -> MutexGuard<'static, FxHashMap<u32, PinEntry>> {
    PINS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn allocate_pin_id() -> u32 {
    loop {
        let id = NEXT_PIN_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

fn register_pins(id: u32, pointers: &[usize]) {
    for &address in pointers {
        sab::dup_backing_store(address);
    }
    pins().insert(
        id,
        PinEntry {
            pointers: pointers.to_vec(),
        },
    );
}

fn pin_is_active(id: u32) -> bool {
    id != 0 && pins().contains_key(&id)
}

fn pin_allows(id: u32, address: usize) -> bool {
    if id == 0 {
        return false;
    }
    pins()
        .get(&id)
        .is_some_and(|entry| entry.pointers.contains(&address))
}

fn finish_pins(id: u32) {
    if id == 0 {
        return;
    }
    let entry = pins().remove(&id);
    if let Some(entry) = entry {
        for address in entry.pointers {
            sab::free_backing_store(address);
        }
    }
}

fn throw_invalid_wire(ctx: &Ctx<'_>, detail: &str) -> rquickjs::Error {
    Exception::throw_type(ctx, &format!("could not deserialize value: {detail}"))
}

fn quickjs_error_message(ctx: &Ctx<'_>) -> String {
    let caught = ctx.catch();
    let message = caught
        .as_exception()
        .and_then(rquickjs::Exception::message)
        .filter(|message| !message.is_empty())
        .unwrap_or_else(|| "invalid structured clone data".to_owned());
    drop(caught);
    message
}

/// Installs the hidden Rust helpers consumed by the `__thinpack.core` facade.
pub(crate) fn install_helpers<'js>(
    ctx: &Ctx<'js>,
    helpers: &rquickjs::Object<'js>,
) -> rquickjs::Result<()> {
    let sab_class_id = lookup_sab_class_id(ctx);
    helpers.set("coreEncodeStructuredClone", encode_function(ctx)?)?;
    helpers.set("coreDecodeStructuredClone", decode_function(ctx)?)?;
    helpers.set(
        "coreFinishStructuredCloneDecode",
        finish_decode_function(ctx)?,
    )?;
    helpers.set(
        "coreValidateSharedArrayBuffer",
        validate_shared_array_buffer_function(ctx, sab_class_id)?,
    )?;
    helpers.set("coreDetachArrayBuffer", detach_array_buffer_function(ctx)?)
}

fn lookup_sab_class_id(ctx: &Ctx<'_>) -> Option<qjs::JSClassID> {
    let probe: Value<'_> = match ctx
        .eval("(typeof SharedArrayBuffer === 'function') ? new SharedArrayBuffer(0) : null")
    {
        Ok(value) => value,
        Err(error) => {
            if matches!(error, rquickjs::Error::Exception) {
                let _ = ctx.catch();
            }
            return None;
        }
    };
    if !probe.is_object() {
        return None;
    }
    // SAFETY: `probe` is a live `SharedArrayBuffer` object in `ctx`;
    // `JS_GetClassID` only reads its class id.
    let class_id = unsafe { qjs::JS_GetClassID(probe.as_raw()) };
    (class_id != qjs::JS_INVALID_CLASS_ID).then_some(class_id)
}

fn encode_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, value: Value<'js>| -> rquickjs::Result<Value<'js>> {
            let ctx_ptr = call_ctx.as_raw().as_ptr();
            let flags = c_int::try_from(WRITE_FLAGS)
                .expect("QuickJS write flags are small positive constants");
            let mut size: qjs::size_t = 0;
            let mut sab_tab = MaybeUninit::<qjs::JSSABTab>::uninit();
            // SAFETY: `call_ctx` is live and `value` belongs to it for the duration
            // of the call; the flags enable shared buffers and object references but
            // never bytecode; QuickJS returns either null with a pending exception or
            // an allocated payload and SAB table that are copied and freed below.
            let payload_ptr = unsafe {
                qjs::JS_WriteObject2(
                    ctx_ptr,
                    &raw mut size,
                    value.as_raw(),
                    flags,
                    sab_tab.as_mut_ptr(),
                )
            };
            // SAFETY: `JS_WriteObject2` initializes `psab_tab` on both success and
            // failure paths before returning.
            let sab_tab = unsafe { sab_tab.assume_init() };
            if payload_ptr.is_null() {
                if !sab_tab.tab.is_null() {
                    // SAFETY: `sab_tab.tab` was allocated by QuickJS with the
                    // context allocator and is not retained after this call.
                    unsafe {
                        qjs::js_free(ctx_ptr, sab_tab.tab.cast::<c_void>());
                    }
                }
                if call_ctx.has_exception() {
                    return Err(rquickjs::Error::Exception);
                }
                return Err(Exception::throw_type(
                    &call_ctx,
                    "failed to serialize value",
                ));
            }

            let sab_addresses: Vec<usize> = if sab_tab.len == 0 || sab_tab.tab.is_null() {
                Vec::new()
            } else {
                let table_length =
                    usize::try_from(sab_tab.len).expect("QuickJS SAB table length fits usize");
                // SAFETY: QuickJS initialized `sab_tab.tab` with `sab_tab.len`
                // valid pointers that live until the table is freed below.
                let table = unsafe { std::slice::from_raw_parts(sab_tab.tab, table_length) };
                table
                    .iter()
                    .map(|pointer| (*pointer).expose_provenance())
                    .collect()
            };
            let payload_size =
                usize::try_from(size).expect("QuickJS write payload size fits usize");
            let encoded = u32::try_from(payload_size).map(|payload_length| {
                let pin_id = if sab_addresses.is_empty() {
                    0
                } else {
                    allocate_pin_id()
                };
                let mut output = Vec::with_capacity(WIRE_HEADER_LENGTH + payload_size);
                output.extend_from_slice(WIRE_MAGIC);
                output.push(WIRE_VERSION);
                output.extend_from_slice(&payload_length.to_le_bytes());
                output.extend_from_slice(&pin_id.to_le_bytes());
                // SAFETY: `payload_ptr` addresses `payload_size` initialized bytes
                // allocated by QuickJS; no JavaScript runs while the bytes are copied.
                let payload = unsafe { std::slice::from_raw_parts(payload_ptr, payload_size) };
                output.extend_from_slice(payload);
                (output, pin_id)
            });
            // SAFETY: both pointers were allocated by QuickJS using its context
            // allocator and are not retained after being freed here.
            unsafe {
                qjs::js_free(ctx_ptr, payload_ptr.cast::<c_void>());
                if !sab_tab.tab.is_null() {
                    qjs::js_free(ctx_ptr, sab_tab.tab.cast::<c_void>());
                }
            }
            let (output, pin_id) = encoded
                .map_err(|_| Exception::throw_range(&call_ctx, "serialized value is too large"))?;

            let bytes = TypedArray::<u8>::new(call_ctx.clone(), output)?;
            if pin_id != 0 {
                register_pins(pin_id, &sab_addresses);
            }
            Ok(bytes.into_value())
        },
    )
}

fn decode_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, bytes: Value<'js>| -> rquickjs::Result<Value<'js>> {
            let typed = TypedArray::<u8>::from_value(bytes).map_err(|_| {
                Exception::throw_type(
                    &call_ctx,
                    "could not deserialize value: expected a Uint8Array",
                )
            })?;
            let (decoded_raw, pin_id) = {
                let validated: Result<(&[u8], u32), &'static str> = (|| {
                    // SAFETY: no JavaScript runs during header validation and
                    // `JS_ReadObject2`; `typed` keeps the view's backing store alive.
                    let Some(data) = (unsafe { typed.as_bytes() }) else {
                        return Err("detached input buffer");
                    };
                    if data.len() < WIRE_HEADER_LENGTH {
                        return Err("truncated header");
                    }
                    if &data[..4] != WIRE_MAGIC {
                        return Err("invalid header");
                    }
                    if data[4] != WIRE_VERSION {
                        return Err("unsupported format version");
                    }
                    let payload_length =
                        usize::try_from(u32::from_le_bytes([data[5], data[6], data[7], data[8]]))
                            .expect("u32 payload lengths fit usize");
                    let pin_id = u32::from_le_bytes([data[9], data[10], data[11], data[12]]);
                    let actual_length = data.len() - WIRE_HEADER_LENGTH;
                    if payload_length < actual_length {
                        return Err("trailing data");
                    }
                    if payload_length > actual_length {
                        return Err("truncated payload");
                    }
                    if payload_length == 0 {
                        return Err("empty payload");
                    }
                    if pin_id != 0 && !pin_is_active(pin_id) {
                        return Err("SharedArrayBuffer backing store is no longer available");
                    }
                    Ok((&data[WIRE_HEADER_LENGTH..], pin_id))
                })();
                let (payload, pin_id) = match validated {
                    Ok(parsed) => parsed,
                    Err(detail) => {
                        drop(typed);
                        return Err(throw_invalid_wire(&call_ctx, detail));
                    }
                };
                let read_flags = if pin_id == 0 {
                    READ_FLAGS_BASE
                } else {
                    READ_FLAGS_SAB
                };
                let flags = c_int::try_from(read_flags)
                    .expect("QuickJS read flags are small positive constants");
                let ctx_ptr = call_ctx.as_raw().as_ptr();
                let mut sab_tab = MaybeUninit::<qjs::JSSABTab>::uninit();
                let payload_size = qjs::size_t::try_from(payload.len())
                    .expect("payload length fits QuickJS size_t");
                // SAFETY: `call_ctx` is live, `payload` borrows `typed` whose
                // backing store stays alive for this synchronous call, the flags
                // allow shared buffers and object references but never bytecode,
                // and QuickJS returns either a new owned `JSValue` or
                // `JS_EXCEPTION` while initializing the SAB table.
                let decoded_raw = unsafe {
                    qjs::JS_ReadObject2(
                        ctx_ptr,
                        payload.as_ptr(),
                        payload_size,
                        flags,
                        sab_tab.as_mut_ptr(),
                    )
                };
                // SAFETY: `JS_ReadObject2` initializes `psab_tab` on both success and
                // failure paths before returning.
                let sab_tab = unsafe { sab_tab.assume_init() };
                if !sab_tab.tab.is_null() {
                    // SAFETY: `sab_tab.tab` was allocated by QuickJS with the context
                    // allocator and its entries are backing-store pointers not owned by
                    // the table; free only the table allocation.
                    unsafe {
                        qjs::js_free(ctx_ptr, sab_tab.tab.cast::<c_void>());
                    }
                }
                (decoded_raw, pin_id)
            };
            drop(typed);
            // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of `decoded_raw`.
            if unsafe { qjs::JS_VALUE_GET_NORM_TAG(decoded_raw) } == qjs::JS_TAG_EXCEPTION {
                finish_pins(pin_id);
                let detail = quickjs_error_message(&call_ctx);
                return Err(Exception::throw_type(
                    &call_ctx,
                    &format!("could not deserialize value: {detail}"),
                ));
            }
            // SAFETY: `decoded_raw` is an owned value returned by QuickJS in
            // `call_ctx`; `Value::from_raw` takes ownership and ties it to the
            // context lifetime.
            let decoded = unsafe { Value::from_raw(call_ctx.clone(), decoded_raw) };
            let result = Array::new(call_ctx.clone()).and_then(|tuple| {
                tuple.set(0, decoded)?;
                tuple.set(1, f64::from(pin_id))?;
                Ok(tuple.into_value())
            });
            if result.is_err() {
                finish_pins(pin_id);
            }
            result
        },
    )
}

fn finish_decode_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, pin_id: f64| -> rquickjs::Result<()> {
            let Some(pin_id) = js_u32_from_f64(pin_id) else {
                return Err(Exception::throw_type(
                    &call_ctx,
                    "invalid structured clone decode token",
                ));
            };
            finish_pins(pin_id);
            Ok(())
        },
    )
}

fn validate_shared_array_buffer_function<'js>(
    ctx: &Ctx<'js>,
    sab_class_id: Option<qjs::JSClassID>,
) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, value: Value<'js>, pin_id: f64| -> rquickjs::Result<bool> {
            let Some(sab_class_id) = sab_class_id else {
                return Ok(false);
            };
            let Some(pin_id) = js_u32_from_f64(pin_id) else {
                return Ok(false);
            };
            if pin_id == 0 || !value.is_object() {
                return Ok(false);
            }
            let ctx_ptr = call_ctx.as_raw().as_ptr();
            let raw = value.as_raw();
            // SAFETY: `raw` is a live value in `call_ctx`; `JS_GetClassID` only
            // reads its class id.
            if unsafe { qjs::JS_GetClassID(raw) } != sab_class_id {
                return Ok(false);
            }
            let mut size: qjs::size_t = 0;
            // SAFETY: `value` is a SharedArrayBuffer in `call_ctx`; QuickJS
            // returns its backing pointer and byte length without dereferencing
            // the memory or retaining the out pointer.
            let pointer = unsafe { qjs::JS_GetArrayBuffer(ctx_ptr, &raw mut size, raw) };
            if pointer.is_null() {
                return Ok(false);
            }
            Ok(pin_allows(pin_id, pointer.expose_provenance()))
        },
    )
}

pub(crate) fn detach_array_buffer_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, value: Value<'js>| -> rquickjs::Result<()> {
            let raw = value.as_raw();
            // SAFETY: `JS_IsArrayBuffer` reads only the value's class id.
            if !unsafe { qjs::JS_IsArrayBuffer(raw) } {
                return Err(Exception::throw_type(&call_ctx, "Expected an ArrayBuffer"));
            }
            // SAFETY: `value` is a live ArrayBuffer in `call_ctx`;
            // `JS_DetachArrayBuffer` detaches it and does not allocate or throw.
            unsafe {
                qjs::JS_DetachArrayBuffer(call_ctx.as_raw().as_ptr(), raw);
            }
            Ok(())
        },
    )
}
