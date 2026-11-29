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
    init_btleplug(&app);
    app::run_android(app);
}

/// btleplug 0.13's Android backend must be initialized once per
/// process before any adapter use (`btleplug::platform::init`);
/// without it the embedded provider's BLE manager is dead on
/// arrival (a panic in its worker when the adapter is touched).
/// The call lives here, in the platform-glue layer, because ache
/// forbids unsafe code crate-wide and wrapping the JVM pointer is
/// inherently unsafe. The panel crate never names a provider
/// crate, and this shell still holds no device path: init is
/// process plumbing, and every device action remains a tools/call
/// through the in-process service. A failed init is logged, not
/// fatal — the provider reports its own state and the rest of the
/// service keeps serving.
#[cfg(target_os = "android")]
fn init_btleplug(app: &slint::android::AndroidApp) {
    use jni::objects::{JObject, JValue};
    use jni::{jni_sig, jni_str};
    let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut jni::sys::JavaVM) };
    let activity_ptr = app.activity_as_ptr();
    let attached = vm.attach_current_thread(|env| -> std::result::Result<(), jni::errors::Error> {
        // droidplug resolves its Java classes through the calling
        // thread's context classloader (jni LoaderContext default).
        // This thread is a native thread (system classloader), so
        // hand it the activity's classloader first — the standard
        // cure for FindClass blindness in native Android apps.
        let activity = unsafe { JObject::from_raw(env, activity_ptr as jni::sys::jobject) };
        let loader = env
            .call_method(
                &activity,
                jni_str!("getClassLoader"),
                jni_sig!("()Ljava/lang/ClassLoader;"),
                &[],
            )?
            .l()?;
        let thread = env
            .call_static_method(
                jni_str!("java/lang/Thread"),
                jni_str!("currentThread"),
                jni_sig!("()Ljava/lang/Thread;"),
                &[],
            )?
            .l()?;
        env.call_method(
            &thread,
            jni_str!("setContextClassLoader"),
            jni_sig!("(Ljava/lang/ClassLoader;)V"),
            &[JValue::Object(&loader)],
        )?;
        match btleplug::platform::init(env) {
            Ok(()) => eprintln!("ache companion: btleplug platform init ok"),
            Err(e) => eprintln!("ache companion: btleplug platform init failed: {e}"),
        }
        Ok(())
    });
    if let Err(e) = attached {
        eprintln!("ache companion: btleplug platform init: JVM attach failed: {e}");
    }
}
