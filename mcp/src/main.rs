//! ache — the unified haptics MCP stdio server. A thin wrapper: the
//! server, its providers, the era guard and the `decide()` gate all
//! live in the library (`lib.rs`); this binary only runs the stdio
//! session.

#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    ache::run_stdio()
}
