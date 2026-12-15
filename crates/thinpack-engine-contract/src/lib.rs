//! Shared conformance contract for [`thinpack_engine::EngineBackend`] implementations.
//!
//! The suite exercises the engine-neutral behavior of [`thinpack_engine::RuntimeCore`]
//! and the JavaScript-visible contract documented on [`thinpack_engine::EngineBackend`]:
//! the hidden non-enumerable op namespace and promise lifecycle controls, Node-style
//! timer and immediate globals, and the absence of a public `Deno` global.
//!
//! Each case consumes a fresh backend from the factory, creates its own runtime core,
//! and stops at the first failed assertion. Assertions normalize engine-specific
//! details: exception stacks are checked only for presence and non-emptiness, and only
//! messages created by the suite's own test ops are matched exactly.
#![deny(missing_docs)]

mod cases;
mod support;

use std::fmt;

use thinpack_engine::EngineBackend;

/// A failed shared contract assertion, tagged with the case that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractFailure {
    case: &'static str,
    message: String,
}

impl ContractFailure {
    pub(crate) const fn new(case: &'static str, message: String) -> Self {
        Self { case, message }
    }
}

impl fmt::Display for ContractFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.case, self.message)
    }
}

impl std::error::Error for ContractFailure {}

/// Runs every shared conformance case against fresh backend instances from `factory`.
///
/// Cases execute in suite order and stop at the first failure.
///
/// # Errors
///
/// Returns the [`ContractFailure`] for the first failed case, including its name and
/// assertion details.
pub async fn run_suite<B, F>(mut factory: F) -> Result<(), ContractFailure>
where
    B: EngineBackend,
    F: FnMut() -> B,
{
    macro_rules! run {
        ($($case:ident),+ $(,)?) => {
            $(
                cases::$case(factory())
                    .await
                    .map_err(|message| ContractFailure::new(stringify!($case), message))?;
            )+
        };
    }

    run!(
        op_installation_and_hidden_namespace,
        op_dispatch_modes_and_host_invoke,
        op_state_resources_and_state_ops,
        value_round_trips_and_error_mapping,
        promise_settlement_and_rejection,
        host_promise_ref_unref_and_cancellation,
        js_promise_cancel_controls,
        js_promise_ref_unref_liveness,
        exit_request_terminates_loop,
        structured_exceptions,
        unhandled_rejections_snapshot_and_cleanup,
        modules_registration_and_evaluation,
        modules_top_level_await_and_rejection,
        modules_host_loader,
        timers_and_immediates_ordering,
        timers_clear_interval_and_validation,
        timer_and_immediate_ref_unref_liveness,
        timer_refresh_reschedules,
        timer_callback_exceptions,
    );
    Ok(())
}
