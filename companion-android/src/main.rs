//! Host entry for development runs. The Android entry point is
//! `android_main` in lib.rs; this binary exists so the shell can be
//! exercised on a desktop during development.

fn main() {
    #[cfg(not(target_os = "android"))]
    ache_companion_android::app::run_host();
    #[cfg(target_os = "android")]
    panic!("the Android entry point is android_main (lib.rs)");
}
