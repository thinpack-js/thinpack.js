use std::ffi::{c_char, c_int};
use std::ptr;

use rquickjs::qjs;
use rustc_hash::FxHashSet;

use super::env::{
    AtomGuard, HandleSlot, NAPI_ARRAY_EXPECTED, NAPI_CONFIGURABLE, NAPI_ENUMERABLE,
    NAPI_GENERIC_FAILURE, NAPI_INVALID_ARG, NAPI_OBJECT_EXPECTED, NAPI_WRITABLE, NapiEnv,
    NapiPropertyDescriptor, OwnedValue, PROP_CONFIGURABLE, PROP_ENUMERABLE, PROP_WRITABLE,
    napi_call, require_object, require_out, write_out,
};
use super::functions::make_function;

pub(super) const fn descriptor_slice<'a>(
    properties: *const NapiPropertyDescriptor,
    count: usize,
) -> Result<&'a [NapiPropertyDescriptor], i32> {
    if count == 0 {
        return Ok(&[]);
    }
    if properties.is_null() {
        return Err(NAPI_INVALID_ARG);
    }
    Ok(unsafe { std::slice::from_raw_parts(properties, count) })
}

fn property_atom<'a>(
    env: &'a NapiEnv,
    descriptor: &NapiPropertyDescriptor,
) -> Result<AtomGuard<'a>, i32> {
    if !descriptor.utf8name.is_null() {
        return AtomGuard::from_cstr(env, descriptor.utf8name);
    }
    if !descriptor.name.is_null() {
        let key = NapiEnv::value(descriptor.name)?;
        return AtomGuard::from_value(env, key);
    }
    Err(NAPI_INVALID_ARG)
}

const fn attribute_flags(attributes: u32) -> c_int {
    let mut flags = 0;
    if attributes & NAPI_WRITABLE != 0 {
        flags |= PROP_WRITABLE;
    }
    if attributes & NAPI_ENUMERABLE != 0 {
        flags |= PROP_ENUMERABLE;
    }
    if attributes & NAPI_CONFIGURABLE != 0 {
        flags |= PROP_CONFIGURABLE;
    }
    flags
}

pub(super) fn define_property(
    env: &NapiEnv,
    target: qjs::JSValue,
    descriptor: &NapiPropertyDescriptor,
) -> Result<(), i32> {
    let atom = property_atom(env, descriptor)?;
    let flags = attribute_flags(descriptor.attributes);
    let rc = if descriptor.getter.is_some() || descriptor.setter.is_some() {
        let getter = if let Some(getter) = descriptor.getter {
            Some(OwnedValue::new(
                env,
                make_function(env, Some(getter), descriptor.data, None, false)?,
            ))
        } else {
            None
        };
        let setter = if let Some(setter) = descriptor.setter {
            make_function(env, Some(setter), descriptor.data, None, false)?
        } else {
            qjs::JS_UNDEFINED
        };
        let getter = getter.map_or(qjs::JS_UNDEFINED, OwnedValue::into_raw);
        unsafe { qjs::JS_DefinePropertyGetSet(env.ctx, target, atom.raw(), getter, setter, flags) }
    } else if let Some(method) = descriptor.method {
        let function = make_function(env, Some(method), descriptor.data, None, false)?;
        unsafe { qjs::JS_DefinePropertyValue(env.ctx, target, atom.raw(), function, flags) }
    } else {
        let value = if descriptor.value.is_null() {
            qjs::JS_UNDEFINED
        } else {
            let raw = NapiEnv::value(descriptor.value)?;
            unsafe { qjs::JS_DupValue(env.ctx, raw) }
        };
        unsafe { qjs::JS_DefinePropertyValue(env.ctx, target, atom.raw(), value, flags) }
    };
    env.check_rc(rc)
}

fn set_property_atom(
    env: &NapiEnv,
    object: qjs::JSValue,
    atom: &AtomGuard<'_>,
    value: *mut HandleSlot,
) -> Result<(), i32> {
    let raw = NapiEnv::value(value)?;
    let duplicate = unsafe { qjs::JS_DupValue(env.ctx, raw) };
    let rc = unsafe { qjs::JS_SetProperty(env.ctx, object, atom.raw(), duplicate) };
    env.check_rc(rc)
}

fn get_property_atom(
    env: &NapiEnv,
    object: qjs::JSValue,
    atom: &AtomGuard<'_>,
    result: *mut *mut HandleSlot,
) -> Result<(), i32> {
    let value = env.check_owned(unsafe { qjs::JS_GetProperty(env.ctx, object, atom.raw()) })?;
    env.result_handle(result, value)
}

fn has_property_atom(
    env: &NapiEnv,
    object: qjs::JSValue,
    atom: &AtomGuard<'_>,
    result: *mut bool,
) -> Result<(), i32> {
    require_out(result)?;
    let rc = unsafe { qjs::JS_HasProperty(env.ctx, object, atom.raw()) };
    env.check_rc(rc)?;
    write_out(result, rc > 0)
}

fn delete_property_atom(
    env: &NapiEnv,
    object: qjs::JSValue,
    atom: &AtomGuard<'_>,
    result: *mut bool,
) -> Result<(), i32> {
    let rc = unsafe { qjs::JS_DeleteProperty(env.ctx, object, atom.raw(), 0) };
    env.check_rc(rc)?;
    if !result.is_null() {
        unsafe {
            *result = rc > 0;
        }
    }
    Ok(())
}

struct PropertyEnumGuard<'a> {
    ctx: *mut qjs::JSContext,
    table: *mut qjs::JSPropertyEnum,
    length: u32,
    _marker: std::marker::PhantomData<&'a NapiEnv>,
}

impl Drop for PropertyEnumGuard<'_> {
    fn drop(&mut self) {
        if !self.table.is_null() {
            unsafe {
                qjs::JS_FreePropertyEnum(self.ctx, self.table, self.length);
            }
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_object(
    env: *mut NapiEnv,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let value = env.check_owned(unsafe { qjs::JS_NewObject(env.ctx) })?;
        env.result_handle(result, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_array(env: *mut NapiEnv, result: *mut *mut HandleSlot) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let value = env.check_owned(unsafe { qjs::JS_NewArray(env.ctx) })?;
        env.result_handle(result, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_array_with_length(
    env: *mut NapiEnv,
    length: usize,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let length = i64::try_from(length).map_err(|_| NAPI_GENERIC_FAILURE)?;
        let array = OwnedValue::new(env, env.check_owned(unsafe { qjs::JS_NewArray(env.ctx) })?);
        let rc = unsafe { qjs::JS_SetLength(env.ctx, array.raw(), length) };
        env.check_rc(rc)?;
        env.result_handle(result, array.into_raw())
    })
}

fn require_prototype(handle: *mut HandleSlot, allow_null_ptr: bool) -> Result<qjs::JSValue, i32> {
    if handle.is_null() {
        return if allow_null_ptr {
            Ok(qjs::JS_NULL)
        } else {
            Err(NAPI_INVALID_ARG)
        };
    }
    let raw = NapiEnv::value(handle)?;
    let is_null = unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) } == qjs::JS_TAG_NULL;
    let is_object = unsafe { qjs::JS_VALUE_GET_TAG(raw) } == qjs::JS_TAG_OBJECT;
    if is_null || is_object {
        Ok(raw)
    } else {
        Err(NAPI_OBJECT_EXPECTED)
    }
}

// Mirrors Node.js src/js_native_api_v8.cc node_api_create_object_with_properties.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn node_api_create_object_with_properties(
    env: *mut NapiEnv,
    prototype_or_null: *mut HandleSlot,
    property_names: *const *mut HandleSlot,
    property_values: *const *mut HandleSlot,
    property_count: usize,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        if property_count > 0 && (property_names.is_null() || property_values.is_null()) {
            return Err(NAPI_INVALID_ARG);
        }
        let prototype = require_prototype(prototype_or_null, true)?;
        let object = OwnedValue::new(
            env,
            env.check_owned(unsafe { qjs::JS_NewObjectProto(env.ctx, prototype) })?,
        );
        if property_count > 0 {
            let names = unsafe { std::slice::from_raw_parts(property_names, property_count) };
            let values = unsafe { std::slice::from_raw_parts(property_values, property_count) };
            let flags = PROP_WRITABLE | PROP_ENUMERABLE | PROP_CONFIGURABLE;
            for (&name, &value) in names.iter().zip(values) {
                let name = NapiEnv::value(name)?;
                let value = NapiEnv::value(value)?;
                let atom = AtomGuard::from_value(env, name)?;
                let duplicate = unsafe { qjs::JS_DupValue(env.ctx, value) };
                let rc = unsafe {
                    qjs::JS_DefinePropertyValue(env.ctx, object.raw(), atom.raw(), duplicate, flags)
                };
                env.check_rc(rc)?;
            }
        }
        env.result_handle(result, object.into_raw())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_prototype(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let prototype = env.check_owned(unsafe { qjs::JS_GetPrototype(env.ctx, object) })?;
        env.result_handle(result, prototype)
    })
}

// Mirrors Node.js src/js_native_api_v8.cc node_api_set_prototype.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn node_api_set_prototype(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    value: *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let prototype = require_prototype(value, false)?;
        let rc = unsafe { qjs::JS_SetPrototype(env.ctx, object, prototype) };
        match rc.cmp(&0) {
            std::cmp::Ordering::Less => Err(env.capture_exception()),
            std::cmp::Ordering::Equal => Err(NAPI_GENERIC_FAILURE),
            std::cmp::Ordering::Greater => Ok(()),
        }
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_property_names(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        require_out(result)?;
        let array = OwnedValue::new(env, env.check_owned(unsafe { qjs::JS_NewArray(env.ctx) })?);
        let mut current = OwnedValue::new(env, unsafe { qjs::JS_DupValue(env.ctx, object) });
        let mut visited = FxHashSet::default();
        let mut seen_atoms = FxHashSet::default();
        let mut index = 0_u32;
        loop {
            let pointer = unsafe { qjs::JS_VALUE_GET_PTR(current.raw()) } as usize;
            if !visited.insert(pointer) {
                break;
            }
            let mut table: *mut qjs::JSPropertyEnum = ptr::null_mut();
            let mut length = 0_u32;
            let flags = qjs::JS_GPN_STRING_MASK | qjs::JS_GPN_ENUM_ONLY | qjs::JS_GPN_SET_ENUM;
            let rc = unsafe {
                qjs::JS_GetOwnPropertyNames(
                    env.ctx,
                    &raw mut table,
                    &raw mut length,
                    current.raw(),
                    flags.cast_signed(),
                )
            };
            env.check_rc(rc)?;
            let prop_enum = PropertyEnumGuard {
                ctx: env.ctx,
                table,
                length,
                _marker: std::marker::PhantomData,
            };
            for position in 0..prop_enum.length as usize {
                let entry = unsafe { &*prop_enum.table.add(position) };
                if !entry.is_enumerable || !seen_atoms.insert(entry.atom) {
                    continue;
                }
                let name = env.check_owned(unsafe { qjs::JS_AtomToString(env.ctx, entry.atom) })?;
                let rc = unsafe { qjs::JS_SetPropertyUint32(env.ctx, array.raw(), index, name) };
                env.check_rc(rc)?;
                index = index.saturating_add(1);
            }
            drop(prop_enum);
            let prototype =
                env.check_owned(unsafe { qjs::JS_GetPrototype(env.ctx, current.raw()) })?;
            let prototype = OwnedValue::new(env, prototype);
            if unsafe { qjs::JS_VALUE_GET_TAG(prototype.raw()) } != qjs::JS_TAG_OBJECT {
                break;
            }
            current = prototype;
        }
        env.result_handle(result, array.into_raw())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_set_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    key: *mut HandleSlot,
    value: *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let key = NapiEnv::value(key)?;
        let atom = AtomGuard::from_value(env, key)?;
        set_property_atom(env, object, &atom, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    key: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let key = NapiEnv::value(key)?;
        let atom = AtomGuard::from_value(env, key)?;
        get_property_atom(env, object, &atom, result)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_has_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    key: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let key = NapiEnv::value(key)?;
        require_out(result)?;
        let atom = AtomGuard::from_value(env, key)?;
        has_property_atom(env, object, &atom, result)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_has_own_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    key: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let key = NapiEnv::value(key)?;
        require_out(result)?;
        let atom = AtomGuard::from_value(env, key)?;
        let rc = unsafe { qjs::JS_GetOwnProperty(env.ctx, ptr::null_mut(), object, atom.raw()) };
        env.check_rc(rc)?;
        write_out(result, rc > 0)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_delete_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    key: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let key = NapiEnv::value(key)?;
        let atom = AtomGuard::from_value(env, key)?;
        delete_property_atom(env, object, &atom, result)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_set_named_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    utf8name: *const c_char,
    value: *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let atom = AtomGuard::from_cstr(env, utf8name)?;
        set_property_atom(env, object, &atom, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_named_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    utf8name: *const c_char,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let atom = AtomGuard::from_cstr(env, utf8name)?;
        get_property_atom(env, object, &atom, result)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_has_named_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    utf8name: *const c_char,
    result: *mut bool,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        require_out(result)?;
        let atom = AtomGuard::from_cstr(env, utf8name)?;
        has_property_atom(env, object, &atom, result)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_element(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    index: u32,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let value =
            env.check_owned(unsafe { qjs::JS_GetPropertyUint32(env.ctx, object, index) })?;
        env.result_handle(result, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_set_element(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    index: u32,
    value: *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let value = NapiEnv::value(value)?;
        let duplicate = unsafe { qjs::JS_DupValue(env.ctx, value) };
        let rc = unsafe { qjs::JS_SetPropertyUint32(env.ctx, object, index, duplicate) };
        env.check_rc(rc)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_has_element(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    index: u32,
    result: *mut bool,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        require_out(result)?;
        let atom = AtomGuard::from_u32(env, index)?;
        has_property_atom(env, object, &atom, result)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_delete_element(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    index: u32,
    result: *mut bool,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let atom = AtomGuard::from_u32(env, index)?;
        delete_property_atom(env, object, &atom, result)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_array_length(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut u32,
) -> i32 {
    napi_call(env, |env| {
        let raw = NapiEnv::value(value)?;
        if !unsafe { qjs::JS_IsArray(raw) } {
            return Err(NAPI_ARRAY_EXPECTED);
        }
        require_out(result)?;
        let mut length = 0_i64;
        let rc = unsafe { qjs::JS_GetLength(env.ctx, raw, &raw mut length) };
        env.check_rc(rc)?;
        let length = u32::try_from(length).map_err(|_| NAPI_GENERIC_FAILURE)?;
        write_out(result, length)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_is_array(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    napi_call(env, |_| {
        let raw = NapiEnv::value(value)?;
        write_out(result, unsafe { qjs::JS_IsArray(raw) })
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_define_properties(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    property_count: usize,
    properties: *const NapiPropertyDescriptor,
) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let descriptors = descriptor_slice(properties, property_count)?;
        for descriptor in descriptors {
            define_property(env, object, descriptor)?;
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_object_freeze(env: *mut NapiEnv, object: *mut HandleSlot) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let rc = unsafe { qjs::JS_FreezeObject(env.ctx, object) };
        env.check_rc(rc)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_object_seal(env: *mut NapiEnv, object: *mut HandleSlot) -> i32 {
    napi_call(env, |env| {
        let object = require_object(object)?;
        let rc = unsafe { qjs::JS_SealObject(env.ctx, object) };
        env.check_rc(rc)
    })
}

const NAPI_KEY_INCLUDE_PROTOTYPES: c_int = 0;
const NAPI_KEY_OWN_ONLY: c_int = 1;
const NAPI_KEY_WRITABLE: u32 = 1;
const NAPI_KEY_ENUMERABLE: u32 = 1 << 1;
const NAPI_KEY_CONFIGURABLE: u32 = 1 << 2;
const NAPI_KEY_SKIP_STRINGS: u32 = 1 << 3;
const NAPI_KEY_SKIP_SYMBOLS: u32 = 1 << 4;
const NAPI_KEY_KEEP_NUMBERS: c_int = 0;
const NAPI_KEY_NUMBERS_TO_STRINGS: c_int = 1;

fn canonical_number_key(text: &str) -> Option<u32> {
    if text == "0" {
        return Some(0);
    }
    if text.is_empty() || text.starts_with('0') || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value = text.parse::<u32>().ok()?;
    (value != u32::MAX).then_some(value)
}

fn keep_number_key(env: &NapiEnv, raw: qjs::JSValue) -> Result<Option<qjs::JSValue>, i32> {
    let mut length = 0_u64;
    let pointer = unsafe { qjs::JS_ToCStringLen2(env.ctx, &raw mut length, raw, false) };
    if pointer.is_null() {
        return Err(env.capture_exception());
    }
    let bytes = unsafe {
        std::slice::from_raw_parts(pointer.cast::<u8>(), usize::try_from(length).unwrap_or(0))
    };
    let number = std::str::from_utf8(bytes)
        .ok()
        .and_then(canonical_number_key);
    unsafe {
        qjs::JS_FreeCString(env.ctx, pointer);
    }
    Ok(number.map(|value| {
        i32::try_from(value).map_or_else(
            |_| qjs::JS_NewFloat64(f64::from(value)),
            |value| qjs::JS_MKVAL(qjs::JS_TAG_INT, value),
        )
    }))
}

// Applies Node's napi_get_all_property_names filters (js_native_api_v8.cc)
// to each own property returned by QuickJS.
fn property_name_value(
    env: &NapiEnv,
    object: qjs::JSValue,
    atom: qjs::JSAtom,
    key_filter: u32,
    key_conversion: c_int,
) -> Result<Option<qjs::JSValue>, i32> {
    let key = OwnedValue::new(
        env,
        env.check_owned(unsafe { qjs::JS_AtomToValue(env.ctx, atom) })?,
    );
    let is_symbol = unsafe { qjs::JS_VALUE_GET_NORM_TAG(key.raw()) } == qjs::JS_TAG_SYMBOL;
    if (is_symbol && key_filter & NAPI_KEY_SKIP_SYMBOLS != 0)
        || (!is_symbol && key_filter & NAPI_KEY_SKIP_STRINGS != 0)
    {
        return Ok(None);
    }
    let mut descriptor = qjs::JSPropertyDescriptor {
        flags: 0,
        value: qjs::JS_UNDEFINED,
        getter: qjs::JS_UNDEFINED,
        setter: qjs::JS_UNDEFINED,
    };
    let has = unsafe { qjs::JS_GetOwnProperty(env.ctx, &raw mut descriptor, object, atom) };
    env.check_rc(has)?;
    let descriptor_flags = descriptor.flags;
    unsafe {
        qjs::JS_FreeValue(env.ctx, descriptor.value);
        qjs::JS_FreeValue(env.ctx, descriptor.getter);
        qjs::JS_FreeValue(env.ctx, descriptor.setter);
    }
    if has == 0 {
        return Ok(None);
    }
    if key_filter & NAPI_KEY_ENUMERABLE != 0 && descriptor_flags & PROP_ENUMERABLE == 0 {
        return Ok(None);
    }
    if key_filter & NAPI_KEY_WRITABLE != 0 && descriptor_flags & PROP_WRITABLE == 0 {
        return Ok(None);
    }
    if key_filter & NAPI_KEY_CONFIGURABLE != 0 && descriptor_flags & PROP_CONFIGURABLE == 0 {
        return Ok(None);
    }
    let output = if !is_symbol && key_conversion == NAPI_KEY_KEEP_NUMBERS {
        keep_number_key(env, key.raw())?
            .unwrap_or_else(|| unsafe { qjs::JS_DupValue(env.ctx, key.raw()) })
    } else {
        unsafe { qjs::JS_DupValue(env.ctx, key.raw()) }
    };
    Ok(Some(output))
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_all_property_names(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    key_mode: c_int,
    key_filter: u32,
    key_conversion: c_int,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let root = require_object(object)?;
        require_out(result)?;
        if key_mode != NAPI_KEY_INCLUDE_PROTOTYPES && key_mode != NAPI_KEY_OWN_ONLY {
            return Err(NAPI_INVALID_ARG);
        }
        if key_conversion != NAPI_KEY_KEEP_NUMBERS && key_conversion != NAPI_KEY_NUMBERS_TO_STRINGS
        {
            return Err(NAPI_INVALID_ARG);
        }
        let array = OwnedValue::new(env, env.check_owned(unsafe { qjs::JS_NewArray(env.ctx) })?);
        let mut current = OwnedValue::new(env, unsafe { qjs::JS_DupValue(env.ctx, root) });
        let mut visited = FxHashSet::default();
        let mut seen_atoms = FxHashSet::default();
        let mut index = 0_u32;
        loop {
            let pointer = unsafe { qjs::JS_VALUE_GET_PTR(current.raw()) } as usize;
            if !visited.insert(pointer) {
                break;
            }
            let mut table: *mut qjs::JSPropertyEnum = ptr::null_mut();
            let mut length = 0_u32;
            let flags = (qjs::JS_GPN_STRING_MASK | qjs::JS_GPN_SYMBOL_MASK | qjs::JS_GPN_SET_ENUM)
                .cast_signed();
            let rc = unsafe {
                qjs::JS_GetOwnPropertyNames(
                    env.ctx,
                    &raw mut table,
                    &raw mut length,
                    current.raw(),
                    flags,
                )
            };
            env.check_rc(rc)?;
            let property_enum = PropertyEnumGuard {
                ctx: env.ctx,
                table,
                length,
                _marker: std::marker::PhantomData,
            };
            for position in 0..property_enum.length as usize {
                let entry = unsafe { &*property_enum.table.add(position) };
                let atom = entry.atom;
                if atom == env.wrap_atom || atom == env.tag_atom || atom == env.finalizers_atom {
                    continue;
                }
                if !seen_atoms.insert(atom) {
                    continue;
                }
                let Some(output) =
                    property_name_value(env, current.raw(), atom, key_filter, key_conversion)?
                else {
                    continue;
                };
                let rc = unsafe { qjs::JS_SetPropertyUint32(env.ctx, array.raw(), index, output) };
                env.check_rc(rc)?;
                index = index.checked_add(1).ok_or(NAPI_GENERIC_FAILURE)?;
            }
            drop(property_enum);
            if key_mode == NAPI_KEY_OWN_ONLY {
                break;
            }
            let prototype =
                env.check_owned(unsafe { qjs::JS_GetPrototype(env.ctx, current.raw()) })?;
            if unsafe { qjs::JS_VALUE_GET_TAG(prototype) } != qjs::JS_TAG_OBJECT {
                unsafe {
                    qjs::JS_FreeValue(env.ctx, prototype);
                }
                break;
            }
            current = OwnedValue::new(env, prototype);
        }
        env.result_handle(result, array.into_raw())
    })
}
