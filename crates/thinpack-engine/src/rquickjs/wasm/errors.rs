//! Error mapping and WebAssembly trap formatting helpers.

use std::cell::RefCell;
use std::rc::Rc;

use rquickjs::{Constructor, Ctx, Exception, Object, Value};
use thinpack_wasm::{Error as WasmError, TrapFrame};

use super::WasmState;
use super::marshaling::take_pending_exception;

pub(super) fn unavailable_message(error: &WasmError) -> String {
    let detail = match error {
        WasmError::RuntimeUnavailable(message) => message.clone(),
        other => other.to_string(),
    };
    if detail.contains("THINPACK_WAMR_LIB") {
        format!("WebAssembly runtime is unavailable: {detail}")
    } else {
        format!(
            "WebAssembly runtime is unavailable: {detail}. Set THINPACK_WAMR_LIB to the path of a compatible WAMR shared library."
        )
    }
}

pub(super) fn map_table_error(ctx: &Ctx<'_>, error: &WasmError) -> rquickjs::Error {
    match error {
        WasmError::IndexOutOfBounds { index, size } => Exception::throw_range(
            ctx,
            &format!("WebAssembly.Table: invalid address {index} in table of size {size}"),
        ),
        WasmError::TypeMismatch { .. } | WasmError::UnsupportedValue(_) => {
            Exception::throw_type(ctx, &error.to_string())
        }
        other => throw_wasm_error(ctx, "RuntimeError", &other.to_string()),
    }
}

pub(super) fn map_global_error(ctx: &Ctx<'_>, error: &WasmError) -> rquickjs::Error {
    match error {
        WasmError::ImmutableGlobal => Exception::throw_type(
            ctx,
            "set WebAssembly.Global.value): Can't set the value of an immutable global.",
        ),
        WasmError::TypeMismatch { .. } | WasmError::UnsupportedValue(_) => {
            Exception::throw_type(ctx, &error.to_string())
        }
        other => throw_wasm_error(ctx, "RuntimeError", &other.to_string()),
    }
}

pub(super) fn map_compile_error(
    ctx: &Ctx<'_>,
    error: &WasmError,
    operation: &str,
) -> rquickjs::Error {
    match error {
        WasmError::Compile(message) => {
            throw_wasm_error(ctx, "CompileError", &format!("{operation}: {message}"))
        }
        WasmError::RuntimeUnavailable(_) | WasmError::RuntimeCreationFailed => {
            Exception::throw_message(ctx, &unavailable_message(error))
        }
        other => throw_wasm_error(ctx, "CompileError", &format!("{operation}: {other}")),
    }
}

pub(super) fn map_link_error(
    ctx: &Ctx<'_>,
    error: &WasmError,
    index: usize,
    module: &str,
    name: &str,
) -> rquickjs::Error {
    let detail = match error {
        WasmError::ImportTypeMismatch { .. } => {
            format!(
                "WebAssembly.Instance(): Import #{index} \"{module}\" \"{name}\": imported value has an incompatible type"
            )
        }
        other => {
            format!("WebAssembly.Instance(): Import #{index} \"{module}\" \"{name}\": {other}")
        }
    };
    throw_wasm_error(ctx, "LinkError", &detail)
}

pub(super) fn map_instantiate_error(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<WasmState>>,
    error: WasmError,
) -> rquickjs::Error {
    if let Some(exception) = take_pending_exception(ctx, state) {
        return ctx.throw(exception);
    }
    match error {
        WasmError::ImportMissing { module, name } => throw_wasm_error(
            ctx,
            "LinkError",
            &format!("WebAssembly.Instance(): missing import {module}.{name}"),
        ),
        WasmError::ImportTypeMismatch { module, name } => throw_wasm_error(
            ctx,
            "LinkError",
            &format!("WebAssembly.Instance(): incompatible import {module}.{name}"),
        ),
        WasmError::UnsupportedImport { module, name, .. } => throw_wasm_error(
            ctx,
            "LinkError",
            &format!(
                "WebAssembly.Instance(): imported memory/table {module}.{name} is not supported"
            ),
        ),
        WasmError::StoreMismatch => throw_wasm_error(
            ctx,
            "LinkError",
            "WebAssembly.Instance(): module belongs to another store",
        ),
        WasmError::Instantiate(message) => {
            if message == "WebAssembly instantiation failed" {
                throw_wasm_error(ctx, "LinkError", &message)
            } else {
                throw_wasm_error(ctx, "RuntimeError", clean_trap_message(&message))
            }
        }
        WasmError::Trap { message, frames } => {
            throw_wasm_trap(ctx, clean_trap_message(&message), &frames)
        }
        WasmError::Compile(message) => throw_wasm_error(
            ctx,
            "CompileError",
            &format!("WebAssembly.instantiate(): {message}"),
        ),
        WasmError::RuntimeUnavailable(_) | WasmError::RuntimeCreationFailed => {
            Exception::throw_message(ctx, &unavailable_message(&error))
        }
        other => Exception::throw_message(ctx, &other.to_string()),
    }
}

pub(super) fn map_call_error(
    ctx: &Ctx<'_>,
    state: &Rc<RefCell<WasmState>>,
    error: &WasmError,
) -> rquickjs::Error {
    if let Some(exception) = take_pending_exception(ctx, state) {
        return ctx.throw(exception);
    }
    match error {
        WasmError::Trap { message, frames } => {
            throw_wasm_trap(ctx, clean_trap_message(message), frames)
        }
        WasmError::UnsupportedValue(ty) => {
            Exception::throw_type(ctx, &format!("WebAssembly: unsupported value type {ty:?}"))
        }
        WasmError::RuntimeUnavailable(_) | WasmError::RuntimeCreationFailed => {
            Exception::throw_message(ctx, &unavailable_message(error))
        }
        other => throw_wasm_error(ctx, "RuntimeError", &other.to_string()),
    }
}

const fn clean_trap_message(message: &str) -> &str {
    if message.is_empty() {
        "WebAssembly trap"
    } else {
        message
    }
}

pub(super) fn format_trap_stack(
    message: &str,
    existing_stack: Option<&str>,
    frames: &[TrapFrame],
) -> String {
    use std::fmt::Write as _;

    let default_header = if message.is_empty() {
        "RuntimeError".to_owned()
    } else {
        format!("RuntimeError: {message}")
    };
    let (header, js_frames) = match existing_stack {
        Some("") | None => (default_header.as_str(), ""),
        Some(stack) if stack.starts_with("    at ") => (default_header.as_str(), stack),
        Some(stack) => match stack.split_once('\n') {
            Some(("", rest)) => (default_header.as_str(), rest),
            Some((head, rest)) => (head, rest),
            None => (stack, ""),
        },
    };
    let mut output = String::from(header);
    for frame in frames {
        let _ = write!(output, "\n    at {frame}");
    }
    let js_frames = js_frames.trim_end_matches('\n');
    if !js_frames.is_empty() {
        output.push('\n');
        output.push_str(js_frames);
    }
    output
}

fn throw_wasm_trap<'js>(ctx: &Ctx<'js>, message: &str, frames: &[TrapFrame]) -> rquickjs::Error {
    if frames.is_empty() {
        return throw_wasm_error(ctx, "RuntimeError", message);
    }
    let constructed: rquickjs::Result<Value<'js>> = (|| {
        let error = construct_wasm_error(ctx, "RuntimeError", message)?;
        if let Some(object) = error.as_object() {
            let existing: Option<String> = object.get("stack").ok();
            let formatted = format_trap_stack(message, existing.as_deref(), frames);
            let _ = object.set("stack", formatted);
        }
        Ok(error)
    })();
    match constructed {
        Ok(error) => ctx.throw(error),
        Err(rquickjs::Error::Exception) => rquickjs::Error::Exception,
        Err(_) => Exception::throw_message(ctx, message),
    }
}

fn construct_wasm_error<'js>(
    ctx: &Ctx<'js>,
    class_name: &str,
    message: &str,
) -> rquickjs::Result<Value<'js>> {
    let globals = ctx.globals();
    let webassembly: Object<'js> = globals.get("WebAssembly")?;
    let constructor: Constructor<'js> = webassembly.get(class_name)?;
    constructor.construct((message,))
}

pub(super) fn throw_wasm_error(ctx: &Ctx<'_>, class_name: &str, message: &str) -> rquickjs::Error {
    match construct_wasm_error(ctx, class_name, message) {
        Ok(error) => ctx.throw(error),
        Err(rquickjs::Error::Exception) => rquickjs::Error::Exception,
        Err(_) => Exception::throw_message(ctx, message),
    }
}
