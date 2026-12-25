//! Single source of truth for internal fork and self-exec environment variable names.
//!
//! Packed runtime startup consumes and removes these keys before user code runs, and
//! `node:child_process` reads the same definitions via [`op_thinpack_internal_env`] so
//! Rust and JavaScript stay in lockstep.

use serde::Serialize;
use thinpack_ops::op2;

/// Module entry path passed from `child_process.fork` to a packed child.
pub const FORK_ENTRY: &str = "THINPACK_INTERNAL_FORK_ENTRY";
/// Explicit `process.argv0` passed from `child_process.fork` to a packed child.
pub const FORK_ARGV0: &str = "THINPACK_INTERNAL_FORK_ARGV0";
/// NUL-delimited `process.execArgv` passed from `child_process.fork` to a packed child.
pub const FORK_EXEC_ARGV: &str = "THINPACK_INTERNAL_FORK_EXEC_ARGV";
/// Narrow Node CLI query (such as `--v8-options`) forwarded to the packed runtime.
pub const NODE_QUERY: &str = "THINPACK_INTERNAL_NODE_QUERY";
/// Nesting depth for self-executions carrying Node CLI preload options.
pub const SELF_EXEC: &str = "THINPACK_INTERNAL_SELF_EXEC";
/// Marker indicating a self-spawned packed executable should dispatch a script or eval target.
pub const SELF_SCRIPT: &str = "THINPACK_INTERNAL_SELF_SCRIPT";

/// All internal fork and self-exec environment variable names consumed at startup.
pub const ALL: &[&str] = &[
    FORK_ENTRY,
    FORK_ARGV0,
    FORK_EXEC_ARGV,
    NODE_QUERY,
    SELF_EXEC,
    SELF_SCRIPT,
];

/// JavaScript-facing view of the internal fork and self-exec environment variable names.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InternalEnvNames {
    pub fork_entry: &'static str,
    pub fork_argv0: &'static str,
    pub fork_exec_argv: &'static str,
    pub node_query: &'static str,
    pub self_exec: &'static str,
    pub self_script: &'static str,
}

/// Canonical set of internal fork and self-exec environment variable names.
pub const NAMES: InternalEnvNames = InternalEnvNames {
    fork_entry: FORK_ENTRY,
    fork_argv0: FORK_ARGV0,
    fork_exec_argv: FORK_EXEC_ARGV,
    node_query: NODE_QUERY,
    self_exec: SELF_EXEC,
    self_script: SELF_SCRIPT,
};

#[op2]
#[serde]
pub(crate) const fn op_thinpack_internal_env() -> InternalEnvNames {
    NAMES
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{
        ALL, FORK_ARGV0, FORK_ENTRY, FORK_EXEC_ARGV, NAMES, NODE_QUERY, SELF_EXEC, SELF_SCRIPT,
    };

    #[test]
    fn all_and_names_cover_every_internal_env_constant_without_duplicates() {
        let from_struct = [
            NAMES.fork_entry,
            NAMES.fork_argv0,
            NAMES.fork_exec_argv,
            NAMES.node_query,
            NAMES.self_exec,
            NAMES.self_script,
        ];
        assert_eq!(ALL, from_struct);
        assert_eq!(
            from_struct,
            [
                FORK_ENTRY,
                FORK_ARGV0,
                FORK_EXEC_ARGV,
                NODE_QUERY,
                SELF_EXEC,
                SELF_SCRIPT,
            ]
        );
        let unique: BTreeSet<&str> = ALL.iter().copied().collect();
        assert_eq!(unique.len(), ALL.len());
    }
}
