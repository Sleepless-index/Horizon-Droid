//! The `libhorizon_android.so` `cdylib` entry points: the thin glue between Android's
//! `NativeActivity` / `HorizonActivity` and `horizon-client`.
#![cfg(target_os = "android")]

include!("android_shell.rs");

unsafe extern "C" {
    fn ANativeActivity_onCreate(
        activity: *mut std::ffi::c_void,
        saved: *mut std::ffi::c_void,
        saved_size: usize,
    );
}

/// `AndroidManifest.xml`'s `android.app.func_name`.
///
/// # Safety
///
/// Only Android's `NativeActivity` may call this, with the pointers it received.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn horizon_on_create(
    activity: *mut std::ffi::c_void,
    saved: *mut std::ffi::c_void,
    saved_size: usize,
) {
    unsafe { ANativeActivity_onCreate(activity, saved, saved_size) }
}
