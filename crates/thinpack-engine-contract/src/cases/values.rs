use thinpack_engine::{EngineBackend, Extension, OpDecl, OpOutcome, OpValue};

use crate::support::{
    echo_value, ensure, eval, eval_text, host_invoke, new_core, register_extension, run_idle_ok,
    sync_fail,
};

#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end contract case combining scalar, buffer and error round-trip assertions"
)]
pub(crate) async fn check_round_trips<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    register_extension(
        &mut core,
        Extension::new("values")
            .op(OpDecl::sync("echo", echo_value))
            .op(OpDecl::sync("fail_sync", sync_fail)),
    )?;

    let host_values = [
        OpValue::Void,
        OpValue::Null,
        OpValue::Bool(true),
        OpValue::Number(42.5),
        OpValue::BigInt("1234567890123456789012345678901234567890".to_owned()),
        OpValue::BigInt("-999999999999999999999999999999999999999".to_owned()),
        OpValue::Text("hello".to_owned()),
        OpValue::Bytes(vec![9, 8, 7]),
        OpValue::ArrayBuffer(vec![4, 5]),
    ];
    let echo_id = core.op_id("echo").ok_or("echo registered")?;
    for value in &host_values {
        ensure!(
            host_invoke(&mut core, echo_id, vec![value.clone()])?
                == OpOutcome::Value(value.clone()),
            "host echo round trip failed for {value:?}"
        );
    }

    let script_values = [
        ("void 0", OpValue::Void),
        ("null", OpValue::Null),
        ("true", OpValue::Bool(true)),
        ("42.5", OpValue::Number(42.5)),
        (
            "1234567890123456789012345678901234567890n",
            OpValue::BigInt("1234567890123456789012345678901234567890".to_owned()),
        ),
        (
            "-999999999999999999999999999999999999999n",
            OpValue::BigInt("-999999999999999999999999999999999999999".to_owned()),
        ),
        ("'hello'", OpValue::Text("hello".to_owned())),
        ("new Uint8Array([9, 8, 7])", OpValue::Bytes(vec![9, 8, 7])),
        (
            "new Uint8Array([4, 5]).buffer",
            OpValue::ArrayBuffer(vec![4, 5]),
        ),
    ];
    for (source, expected) in script_values {
        let actual = eval(&mut core, source)?;
        ensure!(
            actual == expected,
            "script result for `{source}` must be {expected:?}, got {actual:?}"
        );
    }

    let result = eval_text(
        &mut core,
        r#"
        globalThis.valueChecks = [];
        const echo = __thinpack.ops.echo;
        valueChecks.push(echo(undefined) === undefined);
        valueChecks.push(echo(null) === null);
        valueChecks.push(echo(true) === true);
        valueChecks.push(echo(42.5) === 42.5);
        const big = 1234567890123456789012345678901234567890n;
        valueChecks.push(echo(big) === big);
        valueChecks.push(echo("hello") === "hello");
        const bytes = echo(new Uint8Array([9, 8, 7]));
        valueChecks.push(
          bytes instanceof Uint8Array &&
            !(bytes instanceof ArrayBuffer) &&
            Array.from(bytes).join(",") === "9,8,7"
        );
        const buffer = echo(new Uint8Array([4, 5]).buffer);
        valueChecks.push(
          buffer instanceof ArrayBuffer &&
            !(buffer instanceof Uint8Array) &&
            Array.from(new Uint8Array(buffer)).join(",") === "4,5"
        );
        const source = new Uint8Array([9, 1, 2, 3, 8]);
        const view = echo(new Uint8Array(source.buffer, 1, 3));
        valueChecks.push(
          view instanceof Uint8Array && Array.from(view).join(",") === "1,2,3"
        );
        let errorSummary = null;
        try {
          __thinpack.ops.fail_sync();
        } catch (caught) {
          errorSummary = `${caught.name}:${caught.message}`;
        }
        globalThis.valueErrorSummary = errorSummary;
        globalThis.valueChecks = valueChecks.join("|");
        "ok";
        "#,
    )?;
    ensure!(result == "ok", "unexpected value script result `{result}`");
    ensure!(
        eval_text(&mut core, "globalThis.valueChecks")?
            == "true|true|true|true|true|true|true|true|true",
        "value round trips through JS ops must preserve types and bytes"
    );
    ensure!(
        eval_text(&mut core, "globalThis.valueErrorSummary")? == "TypeError:bad sync",
        "sync op error must preserve name and message"
    );

    let fail_id = core.op_id("fail_sync").ok_or("fail_sync registered")?;
    ensure!(
        host_invoke(&mut core, fail_id, Vec::new())?
            == OpOutcome::Value(OpValue::Error(thinpack_engine::OpError::named(
                "TypeError",
                "bad sync"
            ))),
        "host invocation must observe op errors as OpValue::Error"
    );
    run_idle_ok(&mut core).await?;
    Ok(())
}
