use super::PackedTest;

mod crypto_zlib;
mod fs_worker;
mod misc;
mod modules;
mod net_http;
mod process_child;
mod vm_repl_test;

pub(super) const GROUPS: &[&[PackedTest]] = &[
    modules::TESTS,
    fs_worker::TESTS,
    net_http::TESTS,
    crypto_zlib::TESTS,
    process_child::TESTS,
    vm_repl_test::TESTS,
    misc::TESTS,
];
