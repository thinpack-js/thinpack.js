//! Shared conformance contract for [`thinpack_engine::EngineBackend`] implementations.
//!
//! The crate provides a reusable, backend-agnostic suite that exercises the
//! engine-neutral behavior promised by `thinpack-engine` and the JavaScript-visible
//! composition contract documented on [`thinpack_engine::EngineBackend`]. The same
//! cases are intended to run unchanged against the native `rquickjs` backend and the
//! legacy `deno_core`/`v8x` adapter.
//!
//! The suite assumes the JavaScript-visible contract documented on
//! [`thinpack_engine::EngineBackend`]:
//!
//! - installed ops are exposed under the hidden non-enumerable
//!   `globalThis.__thinpack.ops.<name>` namespace, and async/lazy ops return real JS
//!   Promises with hidden non-enumerable `__thinpack.cancelPromise`,
//!   `__thinpack.refPromise` and `__thinpack.unrefPromise` controls;
//! - Node-style `setTimeout`/`clearTimeout`, `setInterval`/`clearInterval` and
//!   `setImmediate`/`clearImmediate` globals are available, with handle methods
//!   `ref()`, `unref()`, `hasRef()` and (for timers) `refresh()`;
//! - no public `Deno` global or compatibility API is exposed.
//!
//! Each granular function consumes a fresh backend instance, creates its own
//! [`thinpack_engine::RuntimeCore`], and returns a [`ContractFailure`] carrying the case
//! name on the first failed assertion. [`run_suite`] runs every case in [`SUITE_CASES`]
//! order using a factory closure. All cases require a Tokio runtime with timers enabled,
//! and all assertions normalize engine-specific details: exception stacks are checked
//! only for presence and non-emptiness, and messages created by the suite's own test ops
//! are the only exact messages asserted.
#![deny(missing_docs)]

mod cases;
mod support;

use thinpack_engine::EngineBackend;

/// Result of running one shared contract case.
pub type ContractResult = Result<(), ContractFailure>;

/// A failed shared contract assertion, tagged with the case that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractFailure {
    case: &'static str,
    message: String,
}

impl ContractFailure {
    pub(crate) fn new(case: &'static str, message: impl Into<String>) -> Self {
        Self {
            case,
            message: message.into(),
        }
    }

    /// Returns the name of the contract case that failed.
    #[must_use]
    pub const fn case(&self) -> &'static str {
        self.case
    }

    /// Returns the human-readable failure description.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for ContractFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.case, self.message)
    }
}

impl std::error::Error for ContractFailure {}

/// Names of all shared contract cases in [`run_suite`] execution order.
pub const SUITE_CASES: &[&str] = &[
    "op_installation_and_hidden_namespace",
    "op_dispatch_modes_and_host_invoke",
    "op_state_resources_and_state_ops",
    "value_round_trips_and_error_mapping",
    "promise_settlement_and_rejection",
    "host_promise_ref_unref_and_cancellation",
    "js_promise_cancel_controls",
    "js_promise_ref_unref_liveness",
    "exit_request_terminates_loop",
    "structured_exceptions",
    "unhandled_rejections_snapshot_and_cleanup",
    "modules_registration_and_evaluation",
    "modules_top_level_await_and_rejection",
    "timers_and_immediates_ordering",
    "timers_clear_interval_and_validation",
    "timer_and_immediate_ref_unref_liveness",
    "timer_refresh_reschedules",
    "timer_callback_exceptions",
];

/// Runs every shared conformance case against fresh backend instances from `factory`.
///
/// Cases execute in [`SUITE_CASES`] order and stop at the first failure.
///
/// # Errors
///
/// Returns the [`ContractFailure`] for the first case that fails, including its case
/// name and assertion details.
pub async fn run_suite<B, F>(mut factory: F) -> ContractResult
where
    B: EngineBackend,
    F: FnMut() -> B,
{
    op_installation_and_hidden_namespace(factory()).await?;
    op_dispatch_modes_and_host_invoke(factory()).await?;
    op_state_resources_and_state_ops(factory()).await?;
    value_round_trips_and_error_mapping(factory()).await?;
    promise_settlement_and_rejection(factory()).await?;
    host_promise_ref_unref_and_cancellation(factory()).await?;
    js_promise_cancel_controls(factory()).await?;
    js_promise_ref_unref_liveness(factory()).await?;
    exit_request_terminates_loop(factory()).await?;
    structured_exceptions(factory()).await?;
    unhandled_rejections_snapshot_and_cleanup(factory()).await?;
    modules_registration_and_evaluation(factory()).await?;
    modules_top_level_await_and_rejection(factory()).await?;
    timers_and_immediates_ordering(factory()).await?;
    timers_clear_interval_and_validation(factory()).await?;
    timer_and_immediate_ref_unref_liveness(factory()).await?;
    timer_refresh_reschedules(factory()).await?;
    timer_callback_exceptions(factory()).await?;
    Ok(())
}

/// Verifies extension op installation, duplicate rejection and the hidden namespace.
///
/// Installs a sync op, checks the hidden non-enumerable `globalThis.__thinpack` namespace,
/// dispatch name and metadata, absence of a public `Deno` global, duplicate rejection
/// against existing and same-batch names, and that failed duplicate batches leave
/// existing ops intact and consume no op ids.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn op_installation_and_hidden_namespace<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "op_installation_and_hidden_namespace",
        cases::ops::check_installation(backend).await,
    )
}

/// Verifies sync/async/lazy dispatch from JavaScript and host `RuntimeCore::invoke`.
///
/// Covers direct sync results, Promise results for async/lazy ops, eager single polling of
/// async ops versus deferred first polling of lazy ops, JS settlement through promise
/// reactions, one-shot host promise results, host invocation of sync/async/lazy ops, and
/// unknown op id rejection.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn op_dispatch_modes_and_host_invoke<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "op_dispatch_modes_and_host_invoke",
        cases::ops::check_dispatch(backend).await,
    )
}

/// Verifies state-aware sync/async/lazy ops against core-owned `OpState` and resources.
///
/// Inserts typed resources and extension data through `RuntimeCore::op_state_mut`, checks
/// sync mutation from JS and host invocation, verifies async/lazy starters move resources
/// into their futures before dispatch releases the state, and checks resource take/removal
/// and missing-resource errors.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn op_state_resources_and_state_ops<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "op_state_resources_and_state_ops",
        cases::ops::check_state(backend).await,
    )
}

/// Verifies engine-neutral value round trips and op error mapping.
///
/// Round-trips `undefined`, `null`, booleans, numbers, bigints, strings, `Uint8Array`
/// bytes (including subarray views) and `ArrayBuffer` values through script evaluation,
/// JavaScript op calls and host invocation, and checks that `OpValue::Error` preserves
/// name and message when thrown from a sync op.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn value_round_trips_and_error_mapping<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "value_round_trips_and_error_mapping",
        cases::values::check_round_trips(backend).await,
    )
}

/// Verifies JS promise settlement, chaining and rejection for async/lazy ops.
///
/// Checks real JS Promises, deferred settlement until job draining, chained async/lazy
/// resolution order, rejected op promises preserving error name and message, and that
/// handled rejections do not remain unhandled.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn promise_settlement_and_rejection<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "promise_settlement_and_rejection",
        cases::promises::check_settlement(backend).await,
    )
}

/// Verifies host promise ref/unref loop liveness and host cancellation.
///
/// Checks synchronous future dropping on `RuntimeCore::cancel_promise`, `AbortError`
/// results with one-shot semantics, unknown/double cancellation errors, unrefed host
/// promises not holding the loop open, refed settlement, and lifecycle errors after
/// settlement.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn host_promise_ref_unref_and_cancellation<B: EngineBackend>(
    backend: B,
) -> ContractResult {
    support::finish(
        "host_promise_ref_unref_and_cancellation",
        cases::promises::check_host_lifecycle(backend).await,
    )
}

/// Verifies the hidden JS promise lifecycle controls and cancellation semantics.
///
/// Checks hidden non-enumerable `__thinpack.cancelPromise/refPromise/unrefPromise`,
/// synchronous dropping of lazy and eager pending futures on JS cancellation, `AbortError`
/// rejection of canceled real JS promises, sibling settlement, double/unknown/settled
/// return values, and handled-rejection cleanup.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn js_promise_cancel_controls<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "js_promise_cancel_controls",
        cases::promises::check_js_cancellation(backend).await,
    )
}

/// Verifies JS promise ref/unref loop liveness until settlement.
///
/// Checks `__thinpack.unrefPromise`/`refPromise` return values and unknown-value handling,
/// an unrefed JS op promise leaving the loop idle while remaining pending, a refed promise
/// settling, and all lifecycle controls returning `false` after settlement.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn js_promise_ref_unref_liveness<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "js_promise_ref_unref_liveness",
        cases::promises::check_js_liveness(backend).await,
    )
}

/// Verifies `RuntimeCore::request_exit` terminates the loop ahead of pending work.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn exit_request_terminates_loop<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "exit_request_terminates_loop",
        cases::promises::check_exit(backend).await,
    )
}

/// Verifies structured exceptions preserve name, message and stack availability.
///
/// Checks script throws, sync op errors and queued microtask exceptions surfaced through
/// `CoreError::Backend` and inspected uniformly with `CoreError::exception()`.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn structured_exceptions<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "structured_exceptions",
        cases::exceptions::check_structured(backend).await,
    )
}

/// Verifies unhandled rejection snapshots, stability and handling cleanup.
///
/// Checks handled rejections are not reported, unhandled rejection snapshots expose
/// structured exception details without clearing entries, and later handling removes the
/// entry.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn unhandled_rejections_snapshot_and_cleanup<B: EngineBackend>(
    backend: B,
) -> ContractResult {
    support::finish(
        "unhandled_rejections_snapshot_and_cleanup",
        cases::exceptions::check_unhandled_rejections(backend).await,
    )
}

/// Verifies module registration idempotence, relative ESM imports and cached evaluation.
///
/// Checks module id assignment, idempotent registration, conflicting source rejection,
/// unknown specifier/id errors, relative ESM imports sharing one dependency evaluation,
/// side effects executing once across repeated evaluation, and `Evaluated` status.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn modules_registration_and_evaluation<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "modules_registration_and_evaluation",
        cases::modules::check_registration_and_evaluation(backend).await,
    )
}

/// Verifies module top-level await and rejection status reporting.
///
/// Checks modules awaiting async/lazy ops and timers remain `Pending` and then become
/// `Evaluated`, sync throws and top-level-await failures report `ModuleStatus::Rejected`
/// with structured exceptions, syntax errors reject at evaluation, code after a rejected
/// await does not run, and rejected module promises do not leak as unhandled rejections.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn modules_top_level_await_and_rejection<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "modules_top_level_await_and_rejection",
        cases::modules::check_lifecycle(backend).await,
    )
}

/// Verifies Node-style timer and immediate scheduling order and callback arguments.
///
/// Checks synchronous code and microtasks run before callbacks, FIFO immediate order and
/// callback arguments, delayed timeout ordering with nested microtask draining, and that
/// timers respect their delay.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn timers_and_immediates_ordering<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "timers_and_immediates_ordering",
        cases::timers::check_ordering(backend).await,
    )
}

/// Verifies timer clearing, intervals, handle `hasRef` and callback validation.
///
/// Checks `clearTimeout` cancels only the target timer, double/unknown clears are harmless,
/// zero-delay timers and delayed timers still run, intervals repeat until cleared from
/// their callback, cleared handles report no ref, and non-function callbacks throw a
/// `TypeError` without scheduling work.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn timers_clear_interval_and_validation<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "timers_clear_interval_and_validation",
        cases::timers::check_clear_and_interval(backend).await,
    )
}

/// Verifies timer/immediate ref/unref handle controls and loop liveness.
///
/// Checks `unref()` chains handles and reports `hasRef() === false`, unrefed handles do
/// not keep the loop alive or run, and refed timer/immediate handles run and report
/// `hasRef() === true`.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn timer_and_immediate_ref_unref_liveness<B: EngineBackend>(
    backend: B,
) -> ContractResult {
    support::finish(
        "timer_and_immediate_ref_unref_liveness",
        cases::timers::check_liveness(backend).await,
    )
}

/// Verifies `Timeout.refresh()` reschedules from refresh time.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn timer_refresh_reschedules<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "timer_refresh_reschedules",
        cases::timers::check_refresh(backend).await,
    )
}

/// Verifies timer/immediate callback exceptions surface and failed handles are removed.
///
/// Checks thrown exceptions from timeout, immediate and interval callbacks surface with
/// structured details, and failed timers/immediates/intervals are removed so the loop
/// returns idle and intervals do not fire again.
///
/// # Errors
///
/// Returns a [`ContractFailure`] describing the failed assertion.
pub async fn timer_callback_exceptions<B: EngineBackend>(backend: B) -> ContractResult {
    support::finish(
        "timer_callback_exceptions",
        cases::timers::check_callback_exceptions(backend).await,
    )
}
