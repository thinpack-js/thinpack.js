use thinpack_engine::{Extension, OpDecl, OpError, OpId, OpValue, RuntimeCore};

use crate::{LegacyBackend, LegacyError};

fn add_args(args: &[OpValue]) -> OpValue {
    match args {
        [OpValue::Number(a), OpValue::Number(b)] => OpValue::Number(a + b),
        _ => OpValue::Error(OpError::named("TypeError", "add expects two numbers")),
    }
}

#[test]
fn rolls_back_extension_installation_on_failure() {
    let mut core =
        RuntimeCore::new(LegacyBackend::with_install_failure(1)).expect("runtime creation");
    core.register_extension(Extension::new("base").op(OpDecl::sync("base_add", add_args)))
        .expect("base registration");
    let failing = Extension::new("failing")
        .op(OpDecl::sync("first", add_args))
        .op(OpDecl::sync("second", add_args))
        .op(OpDecl::sync("third", add_args));
    let error = core.register_extension(failing).unwrap_err();
    assert!(matches!(
        error,
        thinpack_engine::CoreError::Backend(LegacyError::InstallFailure(1))
    ));
    assert_eq!(core.op_id("base_add"), Some(OpId(0)));
    assert_eq!(core.op_id("first"), None);
    assert_eq!(
        core.evaluate(
            "typeof __thinpack.ops.first + '|' + typeof __thinpack.ops.second + '|' + typeof __thinpack.ops.base_add"
        )
        .expect("op namespace"),
        OpValue::Text("undefined|undefined|function".to_owned())
    );
}
