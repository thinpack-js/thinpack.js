use thinpack_engine::{EngineBackend, Extension, OpDecl, OpError, OpOutcome, OpValue};

use crate::support::{CaseResult, Engine, echo_value, ensure_eq, sync_fail};

pub(crate) async fn value_round_trips_and_error_mapping<B: EngineBackend>(
    backend: B,
) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.install(
        Extension::new("values")
            .op(OpDecl::sync("echo", echo_value))
            .op(OpDecl::sync("fail_sync", sync_fail)),
    )?;

    let big = "1234567890123456789012345678901234567890";
    let negative = "-999999999999999999999999999999999999999";
    let values = [
        OpValue::Void,
        OpValue::Null,
        OpValue::Bool(true),
        OpValue::Number(42.5),
        OpValue::BigInt(big.to_owned()),
        OpValue::BigInt(negative.to_owned()),
        OpValue::Text("hello".into()),
        OpValue::Bytes(vec![9, 8, 7]),
        OpValue::ArrayBuffer(vec![4, 5]),
    ];
    for value in &values {
        let outcome = engine.invoke("echo", vec![value.clone()])?;
        ensure_eq!(
            outcome,
            OpOutcome::Value(value.clone()),
            "host echo round trip"
        );
    }

    for (source, expected) in [
        ("void 0", OpValue::Void),
        ("null", OpValue::Null),
        ("true", OpValue::Bool(true)),
        ("42.5", OpValue::Number(42.5)),
        ("'hello'", OpValue::Text("hello".into())),
        ("new Uint8Array([9, 8, 7])", OpValue::Bytes(vec![9, 8, 7])),
        (
            "new Uint8Array([4, 5]).buffer",
            OpValue::ArrayBuffer(vec![4, 5]),
        ),
    ] {
        engine.eval_is(source, &expected)?;
    }
    engine.eval_is(&format!("{big}n"), &OpValue::BigInt(big.into()))?;
    engine.eval_is(&format!("{negative}n"), &OpValue::BigInt(negative.into()))?;

    engine.text_is(
        r#"
        const checks = [];
        const echo = __thinpack.ops.echo;
        checks.push(echo(undefined) === undefined, echo(null) === null, echo(true) === true, echo(42.5) === 42.5);
        const big = 1234567890123456789012345678901234567890n;
        checks.push(echo(big) === big, echo("hello") === "hello");
        const bytes = echo(new Uint8Array([9, 8, 7]));
        checks.push(bytes instanceof Uint8Array && !(bytes instanceof ArrayBuffer) && Array.from(bytes).join(",") === "9,8,7");
        const buffer = echo(new Uint8Array([4, 5]).buffer);
        checks.push(buffer instanceof ArrayBuffer && !(buffer instanceof Uint8Array) && Array.from(new Uint8Array(buffer)).join(",") === "4,5");
        const source = new Uint8Array([9, 1, 2, 3, 8]);
        const view = echo(new Uint8Array(source.buffer, 1, 3));
        checks.push(view instanceof Uint8Array && Array.from(view).join(",") === "1,2,3");
        let errorSummary = "";
        try { __thinpack.ops.fail_sync(); } catch (caught) { errorSummary = `${caught.name}:${caught.message}`; }
        `${checks.join("|")}#${errorSummary}`;
        "#,
        "true|true|true|true|true|true|true|true|true#TypeError:bad sync",
    )?;
    let failure = engine.invoke("fail_sync", Vec::new())?;
    ensure_eq!(
        failure,
        OpOutcome::Value(OpValue::Error(OpError::named("TypeError", "bad sync"))),
        "host op error"
    );
    engine.idle().await?;
    Ok(())
}
