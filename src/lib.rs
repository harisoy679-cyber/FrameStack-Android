//! framestack: image stacking library (+ GUI and Android entry point).

pub mod align;
pub mod calibrate;
pub mod frame;
pub mod io;
pub mod output;
pub mod pipeline;
pub mod stack;

#[cfg(feature = "gui")]
pub mod gui;

/// Android entry point (called by the NativeActivity glue).
#[cfg(all(feature = "gui", target_os = "android"))]
#[no_mangle]
fn android_main(app: android_activity::AndroidApp) {
    gui::request_storage_permission();
    let _ = gui::run_android(app);
}
