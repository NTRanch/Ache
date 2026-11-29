//! The in-process transport: one connector that opens a fresh ache
//! session on its own thread and hands the panel the two ends of the
//! JSON-RPC line channels. Every connect is a fresh server — disarmed,
//! nothing carried over — exactly as a fresh stdio process is on the
//! desktop; hanging up is that session's end of input, which zeroes any
//! active output.

use std::sync::mpsc::channel;

use ache_companion_panel::mcp::{Connector, Pipe};

/// A connector for ache sessions under `config_toml` (ache's own config
/// text; `None` = ache's documented defaults, i.e. the mock transport).
pub fn connector(config_toml: Option<String>) -> Connector {
    Box::new(move || {
        let (to_server, from_client) = channel::<String>();
        let (to_client, from_server) = channel::<String>();
        let (done_tx, done) = channel::<()>();
        let config = config_toml.clone();
        std::thread::Builder::new()
            .name("ache-session".into())
            .spawn(move || {
                // A refused config ends the session before it serves:
                // `to_client` drops, and the panel reads the hang-up as
                // unreachable — never as data.
                let _ = ache::embedded::serve_lines(config.as_deref(), from_client, to_client);
                let _ = done_tx.send(());
            })
            .map_err(|e| format!("cannot start the ache session: {e}"))?;
        Ok(Pipe {
            to_server,
            from_server,
            done,
        })
    })
}

pub mod app;

slint::include_modules!();

/// Android entry point (activity-06 glue): Slint's android module
/// owns the activity lifecycle; the app itself is `app::run_android`.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    app::run_android(app);
}
