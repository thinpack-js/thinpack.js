#![allow(
    unused_crate_dependencies,
    reason = "integration tests only link the dependencies they exercise"
)]

use thinpack_engine_contract::run_suite;
use thinpack_engine_legacy::LegacyBackend;

#[tokio::test]
async fn passes_shared_engine_contract_suite() {
    if let Err(failure) = run_suite(LegacyBackend::new).await {
        panic!("{failure}");
    }
}
