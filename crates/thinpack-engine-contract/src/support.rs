use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use thinpack_engine::{
    CoreError, EngineBackend, ExceptionInfo, Extension, LoopExit, OpError, OpFuture, OpOutcome,
    OpValue, RuntimeCore,
};

macro_rules! ensure {
    ($condition:expr, $($args:tt)+) => {
        if !($condition) {
            return Err(format!($($args)+));
        }
    };
}

pub(crate) use ensure;

pub(crate) fn finish(case: &'static str, result: Result<(), String>) -> crate::ContractResult {
    result.map_err(|message| crate::ContractFailure::new(case, message))
}

pub(crate) fn new_core<B: EngineBackend>(backend: B) -> Result<RuntimeCore<B>, String> {
    RuntimeCore::new(backend).map_err(|error| format!("runtime creation failed: {error}"))
}

pub(crate) fn register_extension<B: EngineBackend>(
    core: &mut RuntimeCore<B>,
    extension: Extension,
) -> Result<(), String> {
    core.register_extension(extension)
        .map_err(|error| format!("extension registration failed: {error}"))
}

pub(crate) fn eval<B: EngineBackend>(
    core: &mut RuntimeCore<B>,
    source: &str,
) -> Result<OpValue, String> {
    core.evaluate(source)
        .map_err(|error| format!("script evaluation failed: {error}"))
}

pub(crate) fn eval_text<B: EngineBackend>(
    core: &mut RuntimeCore<B>,
    source: &str,
) -> Result<String, String> {
    match eval(core, source)? {
        OpValue::Text(text) => Ok(text),
        other => Err(format!("expected a text result, got {other:?}")),
    }
}

pub(crate) fn host_invoke<B: EngineBackend>(
    core: &mut RuntimeCore<B>,
    op_id: thinpack_engine::OpId,
    args: Vec<OpValue>,
) -> Result<OpOutcome, String> {
    core.invoke(op_id, args)
        .map_err(|error| format!("host op invocation failed: {error}"))
}

pub(crate) async fn run_idle<B: EngineBackend>(
    core: &mut RuntimeCore<B>,
    limit: Duration,
) -> Result<LoopExit, String> {
    match tokio::time::timeout(limit, core.run_until_idle()).await {
        Ok(Ok(exit)) => Ok(exit),
        Ok(Err(error)) => Err(format!("event loop failed: {error}")),
        Err(_) => Err(format!("event loop timed out after {limit:?}")),
    }
}

pub(crate) async fn run_idle_ok<B: EngineBackend>(core: &mut RuntimeCore<B>) -> Result<(), String> {
    let exit = run_idle(core, Duration::from_secs(5)).await?;
    ensure!(
        exit == LoopExit::Idle,
        "expected an idle loop exit, got {exit:?}"
    );
    Ok(())
}

pub(crate) async fn run_idle_error<B: EngineBackend>(
    core: &mut RuntimeCore<B>,
) -> Result<CoreError<B::Error>, String> {
    match tokio::time::timeout(Duration::from_secs(5), core.run_until_idle()).await {
        Ok(Err(error)) => Ok(error),
        Ok(Ok(exit)) => Err(format!("expected a backend error, got loop exit {exit:?}")),
        Err(_) => Err("event loop timed out after 5s".to_owned()),
    }
}

pub(crate) fn check_exception(
    exception: Option<&ExceptionInfo>,
    expected_name: &str,
    expected_message: &str,
) -> Result<(), String> {
    let Some(exception) = exception else {
        return Err("expected a structured JavaScript exception, got none".to_owned());
    };
    ensure!(
        exception.name == expected_name,
        "expected exception name `{expected_name}`, got `{}`",
        exception.name
    );
    ensure!(
        exception.message == expected_message,
        "expected exception message `{expected_message}`, got `{}`",
        exception.message
    );
    ensure!(
        exception
            .stack
            .as_deref()
            .is_some_and(|stack| !stack.is_empty()),
        "expected a non-empty exception stack for `{expected_name}`"
    );
    Ok(())
}

pub(crate) fn check_exception_name(
    exception: Option<&ExceptionInfo>,
    expected_name: &str,
) -> Result<(), String> {
    let Some(exception) = exception else {
        return Err("expected a structured JavaScript exception, got none".to_owned());
    };
    ensure!(
        exception.name == expected_name,
        "expected exception name `{expected_name}`, got `{}`",
        exception.name
    );
    ensure!(
        !exception.message.is_empty(),
        "expected a non-empty exception message for `{expected_name}`"
    );
    if let Some(stack) = &exception.stack {
        ensure!(
            !stack.is_empty(),
            "exception stack must be non-empty when present"
        );
    }
    Ok(())
}

pub(crate) fn check_op_error(error: &OpError, expected_name: &str) -> Result<(), String> {
    ensure!(
        error.name == expected_name,
        "expected error name `{expected_name}`, got `{}`",
        error.name
    );
    ensure!(
        !error.message.is_empty(),
        "expected a non-empty error message"
    );
    Ok(())
}

pub(crate) fn sync_add(args: &[OpValue]) -> OpValue {
    match args {
        [OpValue::Number(left), OpValue::Number(right)] => OpValue::Number(left + right),
        _ => OpValue::Error(OpError::named("TypeError", "add expects two numbers")),
    }
}

pub(crate) fn sync_fail(_args: &[OpValue]) -> OpValue {
    OpValue::Error(OpError::named("TypeError", "bad sync"))
}

pub(crate) fn echo_value(args: &[OpValue]) -> OpValue {
    match args {
        [value] => value.clone(),
        _ => OpValue::Error(OpError::named("TypeError", "echo expects one value")),
    }
}

pub(crate) fn delayed_add(args: Vec<OpValue>) -> OpFuture {
    Box::pin(async move {
        tokio::time::sleep(Duration::from_millis(5)).await;
        sync_add(&args)
    })
}

pub(crate) fn delayed_value(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async {
        tokio::time::sleep(Duration::from_millis(25)).await;
        OpValue::Text("done".to_owned())
    })
}

pub(crate) fn ready_value(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async { OpValue::Text("ready".to_owned()) })
}

pub(crate) fn lazy_ready(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async { OpValue::Bool(true) })
}

pub(crate) fn failing_async(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async {
        tokio::task::yield_now().await;
        OpValue::Error(OpError::named("RangeError", "async boom"))
    })
}

#[derive(Clone, Default)]
pub(crate) struct ProbeHandle {
    polls: Rc<Cell<u32>>,
    drops: Rc<Cell<u32>>,
}

impl ProbeHandle {
    pub(crate) fn polls(&self) -> u32 {
        self.polls.get()
    }

    pub(crate) fn drops(&self) -> u32 {
        self.drops.get()
    }
}

thread_local! {
    static PROBE: RefCell<Option<ProbeHandle>> = const { RefCell::new(None) };
}

pub(crate) fn install_probe() -> ProbeHandle {
    let handle = ProbeHandle::default();
    PROBE.with(|slot| *slot.borrow_mut() = Some(handle.clone()));
    handle
}

fn current_probe() -> Option<ProbeHandle> {
    PROBE.with(|slot| slot.borrow().clone())
}

fn start_probe(label: &'static str) -> OpFuture {
    let probe = current_probe();
    Box::pin(async move {
        if let Some(probe) = probe {
            probe.polls.set(probe.polls.get() + 1);
        }
        tokio::task::yield_now().await;
        OpValue::Text(label.to_owned())
    })
}

pub(crate) fn probe_eager(_args: Vec<OpValue>) -> OpFuture {
    start_probe("eager")
}

pub(crate) fn probe_lazy(_args: Vec<OpValue>) -> OpFuture {
    start_probe("lazy")
}

struct DropProbe(Option<ProbeHandle>);

impl Drop for DropProbe {
    fn drop(&mut self) {
        if let Some(probe) = &self.0 {
            probe.drops.set(probe.drops.get() + 1);
        }
    }
}

fn start_never(delay: Duration) -> OpFuture {
    let probe = DropProbe(current_probe());
    Box::pin(async move {
        let _probe = probe;
        tokio::time::sleep(delay).await;
        OpValue::Void
    })
}

pub(crate) fn never_eager(_args: Vec<OpValue>) -> OpFuture {
    start_never(Duration::from_secs(60))
}

pub(crate) fn never_lazy(_args: Vec<OpValue>) -> OpFuture {
    start_never(Duration::from_secs(60))
}

pub(crate) fn never_value(_args: Vec<OpValue>) -> OpFuture {
    start_never(Duration::from_secs(60))
}
