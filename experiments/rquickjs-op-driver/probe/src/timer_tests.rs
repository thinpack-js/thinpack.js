use crate::test_support::{TestEnv, vfs_from_sources};

fn timer_env() -> TestEnv {
    TestEnv::new(vfs_from_sources(&[]), false)
}

#[test]
fn next_tick_and_microtask_ordering() {
    let env = timer_env();
    env.eval(
        r#"
        globalThis.events = [];
        process.nextTick(() => {
          events.push("tick1");
          process.nextTick(() => events.push("tick-nested"));
          Promise.resolve().then(() => events.push("promise-from-tick"));
        });
        Promise.resolve().then(() => {
          events.push("promise1");
          process.nextTick(() => events.push("tick-from-promise"));
        });
        queueMicrotask(() => events.push("microtask"));
        "#,
    );
    env.checkpoint();
    assert_eq!(
        env.eval_value::<String>("events.join(',')"),
        "tick1,tick-nested,promise1,microtask,promise-from-tick,tick-from-promise"
    );
    env.drain_jobs();
    assert_eq!(
        env.eval_value::<String>("events.join(',')"),
        "tick1,tick-nested,promise1,microtask,promise-from-tick,tick-from-promise"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn timers_intervals_clear_and_ref_semantics() {
    let env = timer_env();
    env.eval(
        r#"
        globalThis.events = [];
        const cancelled = setTimeout(() => events.push("cancelled"), 1);
        clearTimeout(cancelled);
        let intervalCount = 0;
        const interval = setInterval(() => {
          intervalCount += 1;
          events.push("interval" + intervalCount);
          if (intervalCount === 2) clearInterval(interval);
        }, 3);
        setTimeout(() => events.push("timeout"), 12);
        setTimeout((a, b) => events.push("args:" + a + b), 4, "x", "y");
        const reref = setTimeout(() => events.push("reref"), 5);
        const beforeUnref = reref.hasRef();
        reref.unref();
        const afterUnref = reref.hasRef();
        reref.ref();
        globalThis.timerFlags = [beforeUnref, afterUnref, reref.hasRef()];
        "#,
    );
    assert_eq!(env.run_event_loop().await, 0);
    env.eval(
        r#"
        const check = (label, actual, expected) => {
          if (actual !== expected) throw new Error(`${label}: ${actual} !== ${expected}`);
        };
        check("flags", timerFlags.join(","), "true,false,true");
        check("interval count", intervalCount, 2);
        const joined = events.join(",");
        if (joined.includes("cancelled")) throw new Error("cleared timeout ran: " + joined);
        for (const expected of ["interval1", "interval2", "timeout", "args:xy", "reref"]) {
          if (!joined.includes(expected)) throw new Error(`missing ${expected} in ${joined}`);
        }
        if (events.indexOf("interval1") > events.indexOf("interval2")) {
          throw new Error("interval order: " + joined);
        }
        "#,
    );
}

#[tokio::test(flavor = "current_thread")]
async fn immediate_batches_next_tick_and_clear_ordering() {
    let env = timer_env();
    env.eval(
        r#"
        globalThis.events = [];
        const cancelled = setImmediate(() => events.push("cancelled"));
        clearImmediate(cancelled);
        let inBatch;
        setImmediate(() => {
          events.push("clearer");
          clearImmediate(inBatch);
        });
        inBatch = setImmediate(() => events.push("cancelled-in-batch"));
        setImmediate((value) => events.push("imm:" + value), "ok");
        setImmediate(() => {
          events.push("outer");
          setImmediate(() => events.push("inner"));
          process.nextTick(() => events.push("tick"));
          Promise.resolve().then(() => events.push("promise"));
        });
        "#,
    );
    assert_eq!(env.run_event_loop().await, 0);
    assert_eq!(
        env.eval_value::<String>("events.join(',')"),
        "clearer,imm:ok,outer,tick,promise,inner"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn unref_immediate_does_not_keep_loop_alive() {
    let env = timer_env();
    env.eval(
        r#"
        globalThis.events = [];
        setImmediate(() => {
          events.push("outer");
          setImmediate(() => events.push("unexpected-inner")).unref();
        });
        "#,
    );
    assert_eq!(env.run_event_loop().await, 0);
    assert_eq!(env.eval_value::<String>("events.join(',')"), "outer");
}

#[tokio::test(flavor = "current_thread")]
async fn lifecycle_before_exit_timer_unref_exit_code_and_exit_event() {
    let lifecycle = include_str!("lifecycle.mjs");
    let files = vfs_from_sources(&[("/app/lifecycle.mjs", lifecycle)]);

    // mode=timer: beforeExit schedules a refed timer that resumes the TLA.
    let env = TestEnv::new(files.clone(), true);
    env.eval(
        r#"
        globalThis.mode = "timer";
        globalThis.entryCompletion = import("/app/lifecycle.mjs");
        globalThis.entryCompletion.catch(() => {});
        "#,
    );
    assert_eq!(env.run_event_loop().await, 0);
    assert_eq!(
        env.reports().join("\n"),
        "beforeExit:0\ntimer\nentry settled\nbeforeExit:0\nexit:0"
    );

    // mode=code: process.exitCode set before a never-settling TLA.
    let env = TestEnv::new(files.clone(), true);
    env.eval(
        r#"
        globalThis.mode = "code";
        globalThis.entryCompletion = import("/app/lifecycle.mjs");
        globalThis.entryCompletion.catch(() => {});
        "#,
    );
    assert_eq!(env.run_event_loop().await, 9);
    assert_eq!(env.reports().join("\n"), "beforeExit:9\nexit:9");

    // mode=tick: beforeExit schedules a nextTick that resumes the TLA.
    let env = TestEnv::new(files.clone(), true);
    env.eval(
        r#"
        globalThis.mode = "tick";
        globalThis.entryCompletion = import("/app/lifecycle.mjs");
        globalThis.entryCompletion.catch(() => {});
        "#,
    );
    assert_eq!(env.run_event_loop().await, 0);
    assert_eq!(
        env.reports().join("\n"),
        "beforeExit:0\nentry settled\nexit:0"
    );

    // mode=unref: an unrefed timer scheduled from beforeExit is ignored.
    let env = TestEnv::new(files.clone(), true);
    env.eval(
        r#"
        globalThis.mode = "unref";
        globalThis.entryCompletion = import("/app/lifecycle.mjs");
        globalThis.entryCompletion.catch(() => {});
        "#,
    );
    assert_eq!(env.run_event_loop().await, 0);
    assert_eq!(env.reports().join("\n"), "beforeExit:0\nexit:0");

    // mode=exit-code: the exit listener mutates process.exitCode.
    let env = TestEnv::new(files, true);
    env.eval(
        r#"
        globalThis.mode = "exit-code";
        globalThis.entryCompletion = import("/app/lifecycle.mjs");
        globalThis.entryCompletion.catch(() => {});
        "#,
    );
    assert_eq!(env.run_event_loop().await, 7);
    assert_eq!(env.reports().join("\n"), "beforeExit:0\nexit:0");
}

#[test]
fn process_event_listener_management() {
    let env = timer_env();
    env.eval(
        r#"
        globalThis.calls = [];
        const base = (value) => calls.push("base:" + value);
        const once = (value) => calls.push("once:" + value);
        const prepend = (value) => calls.push("pre:" + value);
        process.on("evt", base);
        process.prependListener("evt", prepend);
        process.once("evt", once);
        const firstEmit = process.emit("evt", 1);
        const secondEmit = process.emit("evt", 2);
        process.off("evt", base);
        const thirdEmit = process.emit("evt", 3);
        process.removeAllListeners("evt");
        const fourthEmit = process.emit("evt", 4);
        globalThis.processEventsResult = {
          firstEmit,
          secondEmit,
          thirdEmit,
          fourthEmit,
          calls: calls.join(","),
          listeners: process.listenerCount("evt"),
          forAbsent: process.listeners("absent").length,
        };
        "#,
    );
    env.eval(
        r#"
        const result = globalThis.processEventsResult;
        const check = (label, actual, expected) => {
          if (actual !== expected) throw new Error(`${label}: ${actual} !== ${expected}`);
        };
        check("first emit", result.firstEmit, true);
        check("second emit", result.secondEmit, true);
        check("third emit", result.thirdEmit, true);
        check("fourth emit", result.fourthEmit, false);
        check(
          "calls",
          result.calls,
          "pre:1,base:1,once:1,pre:2,base:2,pre:3",
        );
        check("listener count", result.listeners, 0);
        check("absent listeners", result.forAbsent, 0);
        "#,
    );
}

#[tokio::test(flavor = "current_thread")]
async fn unhandled_rejection_is_fatal_without_listener() {
    let env = timer_env();
    env.eval(
        r#"
        Promise.reject(new Error("unhandled boom"));
        "#,
    );
    assert_eq!(env.run_event_loop().await, 1);
    assert!(env.eval_value::<bool>(
        "globalThis.fatalRejection !== null && globalThis.fatalRejection !== undefined"
    ));
    assert_eq!(
        env.eval_value::<String>("String(globalThis.fatalRejection?.reason?.message)"),
        "unhandled boom"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn unhandled_rejection_listener_handles_and_sets_exit_code() {
    let env = timer_env();
    env.eval(
        r#"
        globalThis.seenRejections = [];
        process.on("unhandledRejection", (reason, promise) => {
          seenRejections.push(reason.message);
          process.exitCode = 3;
        });
        Promise.reject(new Error("handled boom"));
        "#,
    );
    assert_eq!(env.run_event_loop().await, 3);
    assert_eq!(
        env.eval_value::<bool>("globalThis.fatalRejection === undefined"),
        true
    );
    assert_eq!(
        env.eval_value::<String>("seenRejections.join(',')"),
        "handled boom"
    );
}
