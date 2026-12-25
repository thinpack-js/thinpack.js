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
    let sab_class_id = super::ab_tracker::probe_sab_class_id(ctx);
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
    helpers.set("coreDetachArrayBuffer", detach_array_buffer_function(ctx)?)?;
    helpers.set("coreIsError", is_error_function(ctx)?)
}

fn is_error_function<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
    Function::new(ctx.clone(), |value: Value<'js>| value.is_error())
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

#[cfg(test)]
mod tests {
    use crate::{Extension, OpValue, RuntimeCore};

    fn test_core(name: &'static str) -> RuntimeCore {
        let mut core = RuntimeCore::new().expect("runtime creation");
        core.register_extension(Extension::new(name))
            .expect("extension registration");
        core
    }

    fn eval_text(core: &mut RuntimeCore, source: &str) -> String {
        match core.evaluate(source).expect("evaluation") {
            OpValue::Text(text) => text,
            other => panic!("expected text result, got {other:?}"),
        }
    }

    #[test]
    fn structured_clone_builtin_errors_and_cycles() {
        let mut core = test_core("clone-errors");
        core.evaluate(
            r#"
            (() => {
              const core = __thinpack.core;
              const clone = (value, options) => core.structuredClone(value, options);

              const builtInCtors = [
                Error, EvalError, RangeError, ReferenceError,
                SyntaxError, TypeError, URIError,
              ];
              for (const Ctor of builtInCtors) {
                const orig = new Ctor(`msg-${Ctor.name}`);
                const cloned = clone(orig);
                if (cloned === orig) throw new Error(`alias for ${Ctor.name}`);
                if (Object.getPrototypeOf(cloned) !== Ctor.prototype) {
                  throw new Error(`proto mismatch for ${Ctor.name}`);
                }
                if (cloned.name !== Ctor.name || cloned.message !== orig.message) {
                  throw new Error(`name/msg mismatch for ${Ctor.name}`);
                }
                if (cloned.stack !== orig.stack || typeof cloned.stack !== "string") {
                  throw new Error(`stack mismatch for ${Ctor.name}`);
                }
                if (Object.keys(cloned).length !== 0) {
                  throw new Error(`enumerable keys on ${Ctor.name}`);
                }
                const msgDesc = Object.getOwnPropertyDescriptor(cloned, "message");
                if (!msgDesc || msgDesc.enumerable || !msgDesc.writable || !msgDesc.configurable) {
                  throw new Error(`bad message descriptor on ${Ctor.name}`);
                }
                const roundtrip = core.deserialize(core.serialize(orig));
                if (Object.getPrototypeOf(roundtrip) !== Ctor.prototype ||
                    roundtrip.message !== orig.message || roundtrip.stack !== orig.stack) {
                  throw new Error(`serialize/deserialize mismatch for ${Ctor.name}`);
                }
              }

              // Error with no own message keeps prototype message and no own property.
              const emptyErr = clone(new Error());
              if (Object.hasOwn(emptyErr, "message") || emptyErr.message !== "") {
                throw new Error("empty Error should not gain own message");
              }

              // Explicit undefined cause keeps own non-enumerable cause property.
              const undefCause = clone(new Error("with-undef", { cause: undefined }));
              const undefCauseDesc = Object.getOwnPropertyDescriptor(undefCause, "cause");
              if (!undefCauseDesc || undefCauseDesc.value !== undefined || undefCauseDesc.enumerable) {
                throw new Error("undefined cause property not preserved");
              }

              // Nested cause chain.
              const rootCause = new RangeError("leaf", { cause: { code: 42 } });
              const midCause = new TypeError("mid", { cause: rootCause });
              const topErr = new Error("top", { cause: midCause });
              const clonedTop = clone(topErr);
              if (!(clonedTop instanceof Error) ||
                  !(clonedTop.cause instanceof TypeError) ||
                  !(clonedTop.cause.cause instanceof RangeError) ||
                  clonedTop.cause.cause.cause.code !== 42) {
                throw new Error("nested cause chain broken");
              }

              // Self-cyclic cause, mutually cyclic cause, and object cycle via cause.
              const selfCyclic = new Error("self");
              selfCyclic.cause = selfCyclic;
              const clonedSelf = clone(selfCyclic);
              if (clonedSelf === selfCyclic || clonedSelf.cause !== clonedSelf) {
                throw new Error("self-cyclic cause broken");
              }

              const cycA = new Error("a");
              const cycB = new TypeError("b", { cause: cycA });
              cycA.cause = cycB;
              const clonedA = clone(cycA);
              if (!(clonedA instanceof Error) || !(clonedA.cause instanceof TypeError) ||
                  clonedA.cause.cause !== clonedA) {
                throw new Error("mutual cyclic cause broken");
              }

              const objCycle = new SyntaxError("obj-cyc");
              objCycle.cause = { back: objCycle };
              const clonedObjCycle = clone(objCycle);
              if (clonedObjCycle.cause.back !== clonedObjCycle) {
                throw new Error("object cycle via cause broken");
              }

              // Shared error identities across object fields, Map keys, and Set entries.
              const sharedErr = new URIError("shared");
              const sharedGraph = {
                first: sharedErr,
                second: sharedErr,
                map: new Map([[sharedErr, "mapped"]]),
                set: new Set([sharedErr]),
              };
              const clonedGraph = clone(sharedGraph);
              if (clonedGraph.first !== clonedGraph.second ||
                  clonedGraph.map.get(clonedGraph.first) !== "mapped" ||
                  !clonedGraph.set.has(clonedGraph.first)) {
                throw new Error("shared error identity broken");
              }

              globalThis.errorCloneResult = "ok";
            })();
            0;
            "#,
        )
        .expect("builtin error structured clone script");
        assert_eq!(eval_text(&mut core, "globalThis.errorCloneResult"), "ok");
    }

    #[test]
    fn structured_clone_aggregate_and_subclass_errors() {
        let mut core = test_core("clone-aggregate-errors");
        core.evaluate(
            r#"
            (() => {
              const core = __thinpack.core;
              const clone = (value, options) => core.structuredClone(value, options);

              // AggregateError with nested errors, cause, shared references, and cycles.
              const innerErr = new RangeError("inner");
              const agg = new AggregateError(
                [innerErr, innerErr, "plain", { ok: true }],
                "many",
                { cause: innerErr },
              );
              const clonedAgg = clone(agg);
              if (!(clonedAgg instanceof AggregateError) ||
                  Object.getPrototypeOf(clonedAgg) !== AggregateError.prototype ||
                  clonedAgg.name !== "AggregateError" ||
                  clonedAgg.message !== "many" ||
                  clonedAgg.stack !== agg.stack ||
                  !Array.isArray(clonedAgg.errors) ||
                  clonedAgg.errors.length !== 4 ||
                  !(clonedAgg.errors[0] instanceof RangeError) ||
                  clonedAgg.errors[0] !== clonedAgg.errors[1] ||
                  clonedAgg.errors[0] !== clonedAgg.cause ||
                  clonedAgg.errors[2] !== "plain" ||
                  clonedAgg.errors[3].ok !== true ||
                  Object.keys(clonedAgg).length !== 0) {
                throw new Error("AggregateError clone broken");
              }

              const cycAgg = new AggregateError([], "cyc-agg");
              cycAgg.errors.push(cycAgg);
              cycAgg.cause = cycAgg;
              const clonedCycAgg = clone({ agg: cycAgg, list: cycAgg.errors });
              if (!(clonedCycAgg.agg instanceof AggregateError) ||
                  clonedCycAgg.agg.errors !== clonedCycAgg.list ||
                  clonedCycAgg.agg.errors[0] !== clonedCycAgg.agg ||
                  clonedCycAgg.agg.cause !== clonedCycAgg.agg) {
                throw new Error("cyclic AggregateError broken");
              }

              const deletedErrorsAgg = new AggregateError([1], "no-errs");
              delete deletedErrorsAgg.errors;
              const clonedDeletedErrors = clone(deletedErrorsAgg);
              if (!(clonedDeletedErrors instanceof AggregateError) ||
                  Object.hasOwn(clonedDeletedErrors, "errors")) {
                throw new Error("deleted AggregateError.errors should remain absent");
              }

              // Custom Error subclasses clone per HTML spec:
              // - custom non-builtin name normalizes to Error with Error.prototype
              // - inherited built-in name preserves that built-in error type
              class CustomError extends Error {
                constructor(msg, opts) {
                  super(msg, opts);
                  this.name = "CustomError";
                  this.extra = 99;
                }
              }
              const customOrig = new CustomError("custom-msg", { cause: "why" });
              const customCloned = clone(customOrig);
              if (Object.getPrototypeOf(customCloned) !== Error.prototype ||
                  customCloned instanceof CustomError ||
                  customCloned.name !== "Error" ||
                  Object.hasOwn(customCloned, "name") ||
                  customCloned.message !== "custom-msg" ||
                  customCloned.stack !== customOrig.stack ||
                  customCloned.cause !== "why" ||
                  customCloned.extra !== undefined) {
                throw new Error("custom Error subclass clone broken");
              }

              class SubTypeError extends TypeError {}
              const subTeOrig = new SubTypeError("sub-te", { cause: 7 });
              const subTeCloned = clone(subTeOrig);
              if (Object.getPrototypeOf(subTeCloned) !== TypeError.prototype ||
                  subTeCloned.name !== "TypeError" ||
                  subTeCloned.message !== "sub-te" ||
                  subTeCloned.cause !== 7) {
                throw new Error("TypeError subclass clone broken");
              }

              const renamedToUri = new Error("re");
              renamedToUri.name = "URIError";
              if (Object.getPrototypeOf(clone(renamedToUri)) !== URIError.prototype) {
                throw new Error("renamed Error -> URIError broken");
              }

              globalThis.aggCloneResult = "ok";
            })();
            0;
            "#,
        )
        .expect("aggregate and subclass error structured clone script");
        assert_eq!(eval_text(&mut core, "globalThis.aggCloneResult"), "ok");
    }

    #[test]
    fn structured_clone_error_property_edge_cases() {
        let mut core = test_core("clone-error-props");
        core.evaluate(
            r#"
            (() => {
              const clone = (value, options) => __thinpack.core.structuredClone(value, options);

              // Non-string/deleted message & stack, accessor descriptors, and Symbol ToString.
              const coerced = new Error("orig");
              coerced.message = 42;
              Object.defineProperty(coerced, "stack", {
                value: 99,
                writable: true,
                configurable: true,
              });
              const clonedCoerced = clone(coerced);
              if (clonedCoerced.message !== "42" || clonedCoerced.stack !== undefined) {
                throw new Error("coerced message / non-string stack broken");
              }

              const ownUndefMsg = new Error("orig");
              ownUndefMsg.message = undefined;
              const clonedUndefMsg = clone(ownUndefMsg);
              if (!Object.hasOwn(clonedUndefMsg, "message") || clonedUndefMsg.message !== "undefined") {
                throw new Error("own undefined message should ToString to 'undefined'");
              }

              const delStack = new Error("del");
              Object.defineProperty(delStack, "stack", {
                value: undefined,
                writable: true,
                configurable: true,
              });
              delete delStack.message;
              const clonedDel = clone(delStack);
              if (clonedDel.stack !== undefined || Object.hasOwn(clonedDel, "message")) {
                throw new Error("undefined stack / deleted message broken");
              }

              const getterStack = new Error("gs");
              Object.defineProperty(getterStack, "stack", {
                get() { return "getter-stack-value"; },
                configurable: true,
              });
              if (clone(getterStack).stack !== "getter-stack-value") {
                throw new Error("getter stack not preserved");
              }

              const getterProps = new Error("base");
              let causeGets = 0;
              Object.defineProperty(getterProps, "message", {
                get() { return "from-getter"; },
                configurable: true,
              });
              Object.defineProperty(getterProps, "cause", {
                get() { causeGets++; return "from-cause-getter"; },
                configurable: true,
              });
              const clonedGetters = clone(getterProps);
              if (Object.hasOwn(clonedGetters, "message") ||
                  Object.hasOwn(clonedGetters, "cause") ||
                  causeGets !== 0) {
                throw new Error("accessor message/cause must be ignored");
              }

              const symMsg = new Error("x");
              symMsg.message = Symbol("s");
              let symThrew = "";
              try { clone(symMsg); } catch (e) { symThrew = e.name; }
              if (symThrew !== "TypeError") {
                throw new Error(`expected TypeError for Symbol message, got ${symThrew}`);
              }

              // Object.create(Error.prototype) lacks [[ErrorData]] and clones as plain object.
              const fakeErr = Object.create(Error.prototype);
              fakeErr.message = "plain";
              const clonedFake = clone(fakeErr);
              if (Object.getPrototypeOf(clonedFake) !== Object.prototype ||
                  clonedFake.message !== "plain") {
                throw new Error("Object.create(Error.prototype) should clone as plain object");
              }

              globalThis.errorPropResult = "ok";
            })();
            0;
            "#,
        )
        .expect("error property edge cases structured clone script");
        assert_eq!(eval_text(&mut core, "globalThis.errorPropResult"), "ok");
    }

    #[test]
    fn structured_clone_error_uncloneable_transfer_and_cross_realm() {
        let mut core = test_core("clone-error-transfer-realm");
        core.evaluate(
            r#"
            (() => {
              const core = __thinpack.core;
              const clone = (value, options) => core.structuredClone(value, options);

              // markAsUncloneable rejects marked Error objects.
              const uncloneable = new WeakSet();
              globalThis.__thinpack_uncloneable = uncloneable;
              const markedErr = new Error("marked");
              uncloneable.add(markedErr);
              let markedThrew = "";
              try { clone(markedErr); } catch (e) { markedThrew = e.name; }
              delete globalThis.__thinpack_uncloneable;
              if (markedThrew !== "DataCloneError") {
                throw new Error(`expected DataCloneError for marked Error, got ${markedThrew}`);
              }

              // Uncloneable cause throws DataCloneError without detaching transferables.
              const abFail = new ArrayBuffer(4);
              let badCauseThrew = "";
              try {
                clone(new Error("bad", { cause: () => {} }), { transfer: [abFail] });
              } catch (e) {
                badCauseThrew = e.name;
              }
              if (badCauseThrew !== "DataCloneError" || abFail.detached) {
                throw new Error("uncloneable cause should fail before detaching buffers");
              }

              // Transferable ArrayBuffer inside Error.cause transfers cleanly.
              const abOk = new ArrayBuffer(4);
              new Uint8Array(abOk).set([10, 20, 30, 40]);
              const errWithBuf = clone(new Error("buf", { cause: abOk }), { transfer: [abOk] });
              if (!abOk.detached ||
                  !(errWithBuf.cause instanceof ArrayBuffer) ||
                  Array.from(new Uint8Array(errWithBuf.cause)).join(",") !== "10,20,30,40") {
                throw new Error("ArrayBuffer transfer inside Error.cause failed");
              }

              // Cross-realm Error from another realm clones into current realm.
              const [realmId] = core.realmCreate(true);
              try {
                const [threw, crossErr] = core.realmRun(
                  realmId,
                  "new RangeError('cross-realm', { cause: 123 })",
                  "<realm>",
                  0,
                  0,
                  0,
                );
                if (threw || crossErr instanceof RangeError) {
                  throw new Error("expected distinct realm prototype");
                }
                const clonedCross = clone(crossErr);
                if (!(clonedCross instanceof RangeError) ||
                    clonedCross.message !== "cross-realm" ||
                    clonedCross.cause !== 123) {
                  throw new Error("cross-realm Error clone failed");
                }
              } finally {
                core.realmDestroy(realmId);
              }

              globalThis.errorEdgeResult = "ok";
            })();
            0;
            "#,
        )
        .expect("error transfer and cross-realm structured clone script");
        assert_eq!(eval_text(&mut core, "globalThis.errorEdgeResult"), "ok");
    }

    #[test]
    fn structured_clone_dom_exception() {
        let mut core = test_core("clone-dom-exception");
        core.evaluate(
            r#"
            (() => {
              const core = __thinpack.core;
              const clone = (value) => core.structuredClone(value);
              const domCodes = {
                SyntaxError: 12,
                AbortError: 20,
                DataCloneError: 25,
              };
              class DOMException extends Error {
                constructor(message = "", name = "Error") {
                  super(message);
                  this.name = name;
                  this.code = domCodes[name] ?? 0;
                }
              }
              globalThis.DOMException = DOMException;

              const def = new DOMException();
              const clonedDef = clone(def);
              if (!(clonedDef instanceof DOMException) ||
                  clonedDef === def ||
                  clonedDef.name !== "Error" ||
                  clonedDef.message !== "" ||
                  clonedDef.code !== 0 ||
                  clonedDef.stack !== def.stack) {
                throw new Error("default DOMException clone failed");
              }

              const abort = new DOMException("aborted op", "AbortError");
              const clonedAbort = clone(abort);
              if (!(clonedAbort instanceof DOMException) ||
                  clonedAbort.name !== "AbortError" ||
                  clonedAbort.message !== "aborted op" ||
                  clonedAbort.code !== 20 ||
                  clonedAbort.stack !== abort.stack) {
                throw new Error("AbortError DOMException clone failed");
              }

              const custom = new DOMException("custom detail", "MyCustomDOMError");
              const clonedCustom = clone(custom);
              if (!(clonedCustom instanceof DOMException) ||
                  clonedCustom.name !== "MyCustomDOMError" ||
                  clonedCustom.message !== "custom detail" ||
                  clonedCustom.code !== 0 ||
                  clonedCustom.stack !== custom.stack) {
                throw new Error("custom-named DOMException clone failed");
              }

              const noStack = new DOMException("no stack", "SyntaxError");
              Object.defineProperty(noStack, "stack", {
                value: undefined,
                writable: true,
                configurable: true,
              });
              const clonedNoStack = clone(noStack);
              if (clonedNoStack.code !== 12 || clonedNoStack.stack !== undefined) {
                throw new Error("DOMException undefined stack failed");
              }

              // DOMException nested inside Error.cause, AggregateError.errors, and shared refs.
              const wrapped = {
                a: abort,
                b: abort,
                err: new Error("outer", { cause: abort }),
                agg: new AggregateError([abort, custom], "mixed"),
              };
              const clonedWrapped = clone(wrapped);
              if (clonedWrapped.a !== clonedWrapped.b ||
                  clonedWrapped.err.cause !== clonedWrapped.a ||
                  clonedWrapped.agg.errors[0] !== clonedWrapped.a ||
                  clonedWrapped.agg.errors[1].name !== "MyCustomDOMError") {
                throw new Error("shared/nested DOMException identity failed");
              }

              // Object.create(DOMException.prototype) lacks [[ErrorData]] and clones as plain object.
              const fakeDom = Object.create(DOMException.prototype);
              fakeDom.extra = 1;
              const clonedFake = clone(fakeDom);
              if (Object.getPrototypeOf(clonedFake) !== Object.prototype ||
                  clonedFake.extra !== 1) {
                throw new Error("Object.create(DOMException.prototype) should clone as plain object");
              }

              // markAsUncloneable rejects marked DOMException.
              const uncloneable = new WeakSet();
              globalThis.__thinpack_uncloneable = uncloneable;
              uncloneable.add(abort);
              let markedThrew = "";
              try { clone(abort); } catch (e) { markedThrew = e.name; }
              delete globalThis.__thinpack_uncloneable;
              if (markedThrew !== "DataCloneError") {
                throw new Error(`expected DataCloneError for marked DOMException, got ${markedThrew}`);
              }

              // Serialized DOMException fails cleanly if target realm has no DOMException ctor.
              const bytes = core.serialize(custom);
              delete globalThis.DOMException;
              let missingCtorThrew = "";
              try { core.deserialize(bytes); } catch (e) { missingCtorThrew = e.name; }
              if (missingCtorThrew !== "TypeError") {
                throw new Error(`expected TypeError without DOMException ctor, got ${missingCtorThrew}`);
              }

              globalThis.domCloneResult = "ok";
            })();
            0;
            "#,
        )
        .expect("DOMException structured clone script");
        assert_eq!(eval_text(&mut core, "globalThis.domCloneResult"), "ok");
    }
}
