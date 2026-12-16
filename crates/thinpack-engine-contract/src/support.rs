use std::cell::Cell;
use std::fmt::Display;
use std::rc::Rc;
use std::time::Duration;

use thinpack_engine::{
    CoreError, EngineBackend, ExceptionInfo, Extension, LoopExit, ModuleId, ModuleLoader,
    ModuleStatus, OpError, OpFuture, OpId, OpOutcome, OpValue, PromiseId, RuntimeCore,
};

pub(crate) type CaseResult = Result<(), String>;
pub(crate) const SHORT_IDLE: Duration = Duration::from_millis(100);

macro_rules! ensure {
    ($condition:expr, $($args:tt)+) => {
        if !($condition) {
            return Err(format!($($args)+));
        }
    };
}
pub(crate) use ensure;

macro_rules! ensure_eq {
    ($actual:expr, $expected:expr, $($args:tt)+) => {{
        let actual = $actual;
        let expected = $expected;
        if actual != expected {
            return Err(format!(
                "{} (expected {:?}, got {:?})",
                format!($($args)+),
                expected,
                actual
            ));
        }
    }};
}
pub(crate) use ensure_eq;

fn core_error<T, E: Display>(what: &str, result: Result<T, CoreError<E>>) -> Result<T, String> {
    result.map_err(|error| format!("{what}: {error}"))
}

pub(crate) fn numbers(values: &[f64]) -> Vec<OpValue> {
    values.iter().copied().map(OpValue::Number).collect()
}

pub(crate) struct Engine<B: EngineBackend> {
    pub(crate) core: RuntimeCore<B>,
}

impl<B: EngineBackend> Engine<B> {
    pub(crate) fn new(backend: B) -> Result<Self, String> {
        let core = core_error("runtime", RuntimeCore::new(backend))?;
        Ok(Self { core })
    }

    pub(crate) fn install(&mut self, extension: Extension) -> CaseResult {
        core_error("install", self.core.register_extension(extension))
    }

    pub(crate) fn eval(&mut self, source: &str) -> Result<OpValue, String> {
        core_error("evaluate", self.core.evaluate(source))
    }

    pub(crate) fn eval_error(&mut self, source: &str) -> Result<CoreError<B::Error>, String> {
        match self.core.evaluate(source) {
            Err(error) => Ok(error),
            Ok(value) => Err(format!("expected failure, got {value:?}")),
        }
    }

    pub(crate) fn text_is(&mut self, source: &str, expected: &str) -> CaseResult {
        match self.eval(source)? {
            OpValue::Text(actual) if actual == expected => Ok(()),
            other => Err(format!("`{source}`: expected `{expected}`, got {other:?}")),
        }
    }

    pub(crate) fn eval_is(&mut self, source: &str, expected: &OpValue) -> CaseResult {
        let actual = self.eval(source)?;
        if &actual != expected {
            return Err(format!("`{source}`: expected {expected:?}, got {actual:?}"));
        }
        Ok(())
    }

    pub(crate) fn exec(&mut self, source: &str) -> CaseResult {
        self.eval_is(source, &OpValue::Number(0.0))
    }

    pub(crate) fn op_id(&self, name: &str) -> Result<OpId, String> {
        let id = self.core.op_id(name);
        id.ok_or_else(|| format!("missing op `{name}`"))
    }

    pub(crate) fn invoke(&mut self, name: &str, args: Vec<OpValue>) -> Result<OpOutcome, String> {
        let id = self.op_id(name)?;
        core_error("host invoke", self.core.invoke(id, args))
    }

    pub(crate) fn invoke_promise(
        &mut self,
        name: &str,
        args: Vec<OpValue>,
    ) -> Result<PromiseId, String> {
        match self.invoke(name, args)? {
            OpOutcome::Promise(promise) => Ok(promise),
            other @ OpOutcome::Value(_) => Err(format!("`{name}` not a promise: {other:?}")),
        }
    }

    pub(crate) fn cancel(&mut self, promise: PromiseId) -> CaseResult {
        core_error("cancel", self.core.cancel_promise(promise))
    }

    pub(crate) fn set_promise_ref(&mut self, promise: PromiseId, refed: bool) -> CaseResult {
        let result = if refed {
            self.core.ref_promise(promise)
        } else {
            self.core.unref_promise(promise)
        };
        core_error("promise ref", result)
    }

    pub(crate) async fn idle(&mut self) -> CaseResult {
        self.idle_within(Duration::from_secs(5), "event loop").await
    }

    pub(crate) async fn idle_within(&mut self, limit: Duration, what: &str) -> CaseResult {
        let exit = self.idle_exit(limit).await?;
        if exit != LoopExit::Idle {
            return Err(format!("{what}: expected Idle, got {exit:?}"));
        }
        Ok(())
    }

    pub(crate) async fn idle_exit(&mut self, limit: Duration) -> Result<LoopExit, String> {
        let result = self.run(limit).await?;
        core_error("event loop", result)
    }

    pub(crate) async fn idle_error(&mut self) -> Result<CoreError<B::Error>, String> {
        match self.run(Duration::from_secs(5)).await? {
            Err(error) => Ok(error),
            Ok(exit) => Err(format!("expected backend error, got {exit:?}")),
        }
    }

    async fn run(
        &mut self,
        limit: Duration,
    ) -> Result<Result<LoopExit, CoreError<B::Error>>, String> {
        tokio::time::timeout(limit, self.core.run_until_idle())
            .await
            .map_err(|_| format!("event loop timed out after {limit:?}"))
    }

    pub(crate) fn register_module(
        &mut self,
        specifier: &str,
        source: &str,
    ) -> Result<ModuleId, String> {
        let result = self.core.register_module(specifier, source);
        core_error("register module", result)
    }

    pub(crate) fn evaluate_module(&mut self, specifier: &str) -> Result<ModuleId, String> {
        let result = self.core.evaluate_module(specifier);
        core_error("evaluate module", result)
    }

    pub(crate) fn evaluate_host_module(&mut self, specifier: &str) -> Result<ModuleId, String> {
        let result = self.core.evaluate_host_module(specifier);
        core_error("evaluate host module", result)
    }

    pub(crate) fn set_module_loader(&mut self, loader: Rc<dyn ModuleLoader>) -> CaseResult {
        core_error("set module loader", self.core.set_module_loader(loader))
    }

    pub(crate) fn module_status(&mut self, id: ModuleId) -> Result<ModuleStatus, String> {
        let result = self.core.module_status(id);
        core_error("module status", result)
    }

    pub(crate) fn module_is(&mut self, id: ModuleId, expected: &ModuleStatus) -> CaseResult {
        let actual = self.module_status(id)?;
        let ok = &actual == expected;
        ensure!(ok, "module {id:?}: expected {expected:?}, got {actual:?}");
        Ok(())
    }

    pub(crate) fn evaluate_module_is(&mut self, spec: &str, expected: ModuleId) -> CaseResult {
        let actual = self.evaluate_module(spec)?;
        ensure_eq!(actual, expected, "module id");
        Ok(())
    }

    pub(crate) fn rejections(&mut self) -> Result<Vec<ExceptionInfo>, String> {
        let result = self.core.unhandled_rejections();
        core_error("rejections", result)
    }

    pub(crate) fn rejections_empty(&mut self) -> CaseResult {
        let rejections = self.rejections()?;
        let ok = rejections.is_empty();
        ensure!(ok, "unexpected rejections: {rejections:?}");
        Ok(())
    }

    pub(crate) fn result_none(&mut self, promise: PromiseId) -> CaseResult {
        let result = self.core.take_promise_result(promise);
        ensure!(result.is_none(), "unexpected result: {result:?}");
        Ok(())
    }

    pub(crate) fn result_is(&mut self, promise: PromiseId, expected: OpValue) -> CaseResult {
        let actual = self.core.take_promise_result(promise);
        let expected = Some(Ok(expected));
        ensure_eq!(actual, expected, "promise result");
        Ok(())
    }

    pub(crate) fn result_error_is(&mut self, promise: PromiseId, name: &str) -> CaseResult {
        match self.core.take_promise_result(promise) {
            Some(Err(error)) if error.name == name && !error.message.is_empty() => Ok(()),
            other => Err(format!("expected {name} error, got {other:?}")),
        }
    }
}

pub(crate) fn check_exception(
    exception: Option<&ExceptionInfo>,
    name: &str,
    message: &str,
) -> CaseResult {
    let Some(exception) = exception else {
        return Err("expected structured JavaScript exception, got none".into());
    };
    ensure_eq!(exception.name.as_str(), name, "exception name");
    ensure_eq!(exception.message.as_str(), message, "exception message");
    let has_stack = exception.stack.as_deref().is_some_and(|s| !s.is_empty());
    ensure!(has_stack, "missing exception stack for `{name}`");
    Ok(())
}

pub(crate) fn check_exception_name(exception: Option<&ExceptionInfo>, name: &str) -> CaseResult {
    let Some(exception) = exception else {
        return Err("expected structured JavaScript exception, got none".into());
    };
    ensure_eq!(exception.name.as_str(), name, "exception name");
    ensure!(!exception.message.is_empty(), "empty exception message");
    if let Some(stack) = &exception.stack {
        ensure!(!stack.is_empty(), "exception stack must be non-empty");
    }
    Ok(())
}

pub(crate) fn is_unknown_promise<T, E>(result: &Result<T, CoreError<E>>, id: PromiseId) -> bool {
    matches!(result, Err(CoreError::UnknownPromise(actual)) if *actual == id)
}

pub(crate) fn check_rejected<B: EngineBackend>(
    engine: &mut Engine<B>,
    id: ModuleId,
    name: &str,
    message: Option<&str>,
) -> CaseResult {
    let status = engine.module_status(id)?;
    let ModuleStatus::Rejected(exception) = status else {
        return Err(format!("module {id:?}: expected Rejected, got {status:?}"));
    };
    message.map_or_else(
        || check_exception_name(Some(&exception), name),
        |message| check_exception(Some(&exception), name, message),
    )
}

pub(crate) fn sync_add(args: &[OpValue]) -> OpValue {
    match args {
        [OpValue::Number(left), OpValue::Number(right)] => OpValue::Number(left + right),
        _ => OpValue::error(OpError::named("TypeError", "add expects two numbers")),
    }
}

pub(crate) fn sync_fail(_args: &[OpValue]) -> OpValue {
    OpValue::error(OpError::named("TypeError", "bad sync"))
}

pub(crate) fn echo_value(args: &[OpValue]) -> OpValue {
    match args {
        [value] => value.clone(),
        _ => OpValue::error(OpError::named("TypeError", "echo expects one value")),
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
        OpValue::error(OpError::named("RangeError", "async boom"))
    })
}

thread_local! {
    static POLLS: Cell<u32> = const { Cell::new(0) };
    static DROPS: Cell<u32> = const { Cell::new(0) };
}

pub(crate) fn install_probe() {
    POLLS.with(|c| c.set(0));
    DROPS.with(|c| c.set(0));
}

pub(crate) fn probe_polls() -> u32 {
    POLLS.with(Cell::get)
}

pub(crate) fn probe_drops() -> u32 {
    DROPS.with(Cell::get)
}

fn probe_future(label: &'static str) -> OpFuture {
    Box::pin(async move {
        POLLS.with(|c| c.set(c.get() + 1));
        tokio::task::yield_now().await;
        OpValue::Text(label.to_owned())
    })
}

pub(crate) fn probe_eager(_args: Vec<OpValue>) -> OpFuture {
    probe_future("eager")
}

pub(crate) fn probe_lazy(_args: Vec<OpValue>) -> OpFuture {
    probe_future("lazy")
}

struct DropProbe;

impl Drop for DropProbe {
    fn drop(&mut self) {
        DROPS.with(|c| c.set(c.get() + 1));
    }
}

pub(crate) fn never_value(_args: Vec<OpValue>) -> OpFuture {
    let guard = DropProbe;
    Box::pin(async move {
        let _guard = guard;
        tokio::time::sleep(Duration::from_secs(60)).await;
        OpValue::Void
    })
}
