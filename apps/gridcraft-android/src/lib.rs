//! Android entry point for GridCraft.
//!
//! Android's `NativeActivity` loads this library and calls [`android_main`] on a dedicated
//! thread. It opens the shared app ([`gridcraft::run_android`], the same code the desktop binary
//! runs) and returns when the window closes, ending the activity's main-loop thread.
//!
//! This crate exists because that export must be unmangled, and on edition 2024 the only spelling
//! (`#[unsafe(no_mangle)]`) trips the workspace-forbidden `unsafe_code` lint — see `Cargo.toml`
//! for why the crate carries its own lints instead.
//!
//! Android limitations (v1): no command line, so the launch is the default one — no control
//! server, no `--sample`, no files to open. rfd and arboard have no backend for the target, so
//! the system file dialogs and the system clipboard beyond egui's text stay desktop only: the
//! in-app browser serves the file picks, over the app-private storage and shared storage while
//! Android's "All files access" grant holds (`android_access`). There is no per-user settings
//! folder (`HOME` and `XDG_CONFIG_HOME` are unset): preferences, logs and the browser's Documents
//! live in the app-private storage the activity resolves.
//!
//! On every other target this crate is empty: only Android's loader ever looks for `android_main`.

#[cfg(target_os = "android")]
mod android_access;

/// NativeActivity's main-loop thread entry point (required; see the `android-activity` docs).
/// winit pumps the activity's lifecycle and input events inside [`gridcraft::run_android`], which
/// needs the activity's handle to create its event loop; when the activity is destroyed that
/// returns and this returns with it.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: android_activity::AndroidApp) {
    // The "All files access" grant, checked and requested over JNI, and Back's record bound to the
    // activity's class over JNI — this crate's one unsafe stays in `android_access`; the app only
    // ever sees the plain closures built here.
    let access = android_access::capture(&app);
    // Bind before the loop starts, so no gesture can arrive against an unbound method. Android's
    // own JNI name lookup cannot find this library from the app's class loader, so it is registered
    // explicitly; if that fails the activity catches the call rather than crashing the app.
    if let Some(a) = access {
        android_access::register_back(a);
    }
    let shared = access.map(|a| gridcraft::SharedStorageAccess {
        granted: std::sync::Arc::new(move || a.shared_storage_granted()),
        ask: std::sync::Arc::new(move || {
            a.ask_shared_storage_grant();
        }),
    });
    // Android's Back, recorded by GridCraft's activity's back callback (`android_access::record_back`
    // over JNI): Android answers Back itself before any key event reaches the app, so the activity
    // consumes it and notes it here; the app answers Escape, which dismisses a dialog, a menu or a
    // cancellation, and the activity stays foreground. Home still leaves.
    let back = std::sync::Arc::new(android_access::take_back as fn() -> bool);
    // Android's backgrounding, recorded by the activity's `onPause`/`onDestroy`
    // (`android_access::record_background` over JNI): a cached process gets no warning before
    // Android kills it and the event loop runs no frames while the activity is paused, so the
    // native call saves the settings from the last frame's record on Android's own thread; the
    // app's loop saves the live settings once more on its next frame.
    let background = std::sync::Arc::new(android_access::take_backgrounded as fn() -> bool);
    if let Err(e) = gridcraft::run_android(app, shared, Some(back), Some(background)) {
        log::error!("gridcraft exited with an error: {e}");
    }
}
