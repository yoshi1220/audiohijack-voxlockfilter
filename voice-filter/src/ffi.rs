//! Locate the image containing this code, even inside a third-party host.
use std::path::PathBuf;

#[cfg(target_os = "macos")]
pub fn models() -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr, c_char, c_void};
    use std::os::unix::ffi::OsStrExt;
    #[repr(C)]
    struct Info {
        name: *const c_char,
        base: *mut c_void,
        symbol: *const c_char,
        address: *mut c_void,
    }
    unsafe extern "C" {
        fn dladdr(address: *const c_void, info: *mut Info) -> i32;
    }
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: our function is in the loaded AU. Darwin fills Dl_info on
    // success and keeps its image name alive until the bundle unloads.
    let bytes = unsafe {
        if dladdr(models as *const c_void, info.as_mut_ptr()) == 0 {
            return None;
        }
        let name = info.assume_init().name;
        if name.is_null() {
            return None;
        }
        CStr::from_ptr(name).to_bytes()
    };
    let binary = std::path::Path::new(OsStr::from_bytes(bytes));
    if !binary.is_absolute() || binary.parent()?.file_name()? != "MacOS" {
        return None;
    }
    Some(binary.parent()?.parent()?.join("Resources/Models"))
}

#[cfg(not(target_os = "macos"))]
pub fn models() -> Option<PathBuf> {
    None
}

#[cfg(target_os = "macos")]
pub fn prioritize_inference() {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
    }
    // SAFETY: QOS_CLASS_USER_INITIATED and a valid relative priority.
    // Only this non-realtime worker is affected. The hint can be declined.
    unsafe {
        pthread_set_qos_class_self_np(0x19, 0);
    }
}
