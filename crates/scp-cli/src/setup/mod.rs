//! Setup, hooks install and mcp install.

mod codex_hooks;
pub(crate) mod codex_trust;
pub mod command;
pub mod cowork;
pub mod desktop;
pub mod files;
pub(crate) mod handles;
pub mod harness;
pub mod hook_cmd;
pub mod hooks_install;
pub mod kimi;
pub mod mcp_install;
pub mod plan;
pub mod verify;

use crate::{Run, Verb};

pub const VERBS: &[Verb] = &[
    Verb {
        name: "hooks",
        run: Run::Parsed(hooks_install::hooks),
    },
    Verb {
        name: "mcp",
        run: Run::Words(mcp_install::mcp),
    },
    Verb {
        name: "setup",
        run: Run::Words(command::setup),
    },
];
