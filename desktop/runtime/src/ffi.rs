//! The Windows DLL and Mac static library share ownership and UTF-8 rules.
//! Only the platform-specific command set is available in each host.
use serde_json::{json, Value};
use std::ffi::{c_char, CStr, CString};
use std::sync::OnceLock;

#[cfg(target_os = "macos")]
use crate::bridge::dispatch;
#[cfg(windows)]
use crate::windows::dispatch;

// The menu subscribes once. No PCM, key codes or secrets cross this
// notification; workers only ask the main actor to request fresh state.
static INPUT_OBSERVER: OnceLock<extern "C" fn()> = OnceLock::new();
#[no_mangle]
pub extern "C" fn e1_observe_input(observer: extern "C" fn()) {
    let _ = INPUT_OBSERVER.set(observer);
}
pub(crate) fn notify_input() {
    if let Some(post) = INPUT_OBSERVER.get() {
        post();
    }
}

/// # Safety
/// Supply null or a NUL-terminated UTF-8 string for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn e1_call(request: *const c_char) -> *mut c_char {
    let result = std::panic::catch_unwind(|| -> Result<Value, String> {
        if request.is_null() {
            return Err("请求为空。".into());
        }
        let bytes = unsafe { CStr::from_ptr(request) }.to_bytes();
        if bytes.len() > 32768 {
            return Err("请求过长。".into());
        }
        dispatch(bytes)
    })
    .unwrap_or_else(|_| Err("操作意外中断，请重新连接。".into()));
    let value = result.unwrap_or_else(|error| json!({"error":error}));
    CString::new(value.to_string())
        .unwrap_or_default()
        .into_raw()
}
/// # Safety
/// Only pass null or a still-owned response returned by e1_call.
#[no_mangle]
pub unsafe extern "C" fn e1_free(reply: *mut c_char) {
    if !reply.is_null() {
        drop(unsafe { CString::from_raw(reply) });
    }
}
