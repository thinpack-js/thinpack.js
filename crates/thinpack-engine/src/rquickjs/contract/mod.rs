//! Shared engine conformance cases executed directly against [`crate::RuntimeCore`].

mod cases;
mod support;

use std::fmt;

/// A failed contract assertion, tagged with the case that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ContractFailure {
    case: &'static str,
    message: String,
}

impl ContractFailure {
    const fn new(case: &'static str, message: String) -> Self {
        Self { case, message }
    }
}

impl fmt::Display for ContractFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.case, self.message)
    }
}

impl std::error::Error for ContractFailure {}

/// Runs every conformance case against a fresh [`crate::RuntimeCore`].
pub(super) async fn run_suite() -> Result<(), ContractFailure> {
    macro_rules! run {
        ($($case:ident),+ $(,)?) => {
            $(
                cases::$case()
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
