pub mod connection;
pub mod jobs;
pub mod keymap;
pub mod microphone;
pub mod operation;
pub mod usb_setup;

fn background(work: impl FnOnce() + Send + 'static, fail: impl FnOnce() + Send + 'static) {
    let fail = std::sync::Arc::new(std::sync::Mutex::new(Some(fail)));
    let handler = fail.clone();
    let started = std::thread::Builder::new()
        .name("e1-operation".into())
        .spawn(move || {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).is_err() {
                if let Some(callback) = handler.lock().unwrap().take() {
                    callback()
                }
            }
        });
    if started.is_err() {
        if let Some(callback) = fail.lock().unwrap().take() {
            callback()
        }
    }
}
#[cfg(target_os = "macos")]
mod bridge;
#[cfg(any(windows, target_os = "macos"))]
mod ffi;
#[cfg(any(windows, test))]
mod windows;

fn input_changed() {
    #[cfg(any(windows, target_os = "macos"))]
    ffi::notify_input();
}

#[cfg(voice_logs)]
mod voice_log;
