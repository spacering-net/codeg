//! What the system says about this phone, for the name and user agent it
//! gives computers (`codeg_mobile_core::device`). Read once at start, from
//! the C library: no plugin, no permission.
//!
//! - iOS: the model identifier (`hw.machine`, `iPhone17,3`) and the OS
//!   version (`kern.osproductversion`). In the simulator `hw.machine` is the
//!   Mac's; the simulated model and runtime are in its environment.
//! - Android: the system properties `ro.product.marketname` (else
//!   `ro.product.model`) and `ro.build.version.release`.

use codeg_mobile_core::device::DeviceFacts;

pub fn facts() -> DeviceFacts {
    let (model, os_version) = read();
    DeviceFacts {
        platform: crate::platform().to_string(),
        model,
        os_version,
    }
}

#[cfg(target_os = "ios")]
fn read() -> (Option<String>, Option<String>) {
    let simulated = std::env::var("SIMULATOR_MODEL_IDENTIFIER").ok();
    let model = simulated.or_else(|| sysctl_string(c"hw.machine"));
    let os_version = std::env::var("SIMULATOR_RUNTIME_VERSION")
        .ok()
        .or_else(|| sysctl_string(c"kern.osproductversion"));
    (model, os_version)
}

/// A string sysctl, `None` when the system has no such name.
#[cfg(target_os = "ios")]
fn sysctl_string(name: &std::ffi::CStr) -> Option<String> {
    let mut size: libc::size_t = 0;
    // SAFETY: `name` is NUL-terminated; a null buffer asks for the size.
    let found = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if found != 0 || size == 0 || size > 256 {
        return None;
    }
    let mut buffer = vec![0u8; size];
    // SAFETY: `buffer` holds `size` bytes, as `size` tells the call.
    let read = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    buffer.truncate(size);
    c_text(&buffer)
}

#[cfg(target_os = "android")]
fn read() -> (Option<String>, Option<String>) {
    let model =
        system_property(c"ro.product.marketname").or_else(|| system_property(c"ro.product.model"));
    (model, system_property(c"ro.build.version.release"))
}

/// A system property, `None` when it is unset or empty.
#[cfg(target_os = "android")]
fn system_property(name: &std::ffi::CStr) -> Option<String> {
    // PROP_VALUE_MAX: the longest value a property holds, with its NUL.
    let mut buffer = [0u8; 92];
    // SAFETY: `name` is NUL-terminated and `buffer` holds PROP_VALUE_MAX
    // bytes, the most the call writes.
    let len = unsafe { libc::__system_property_get(name.as_ptr(), buffer.as_mut_ptr().cast()) };
    let len = usize::try_from(len).ok()?;
    c_text(&buffer[..len.min(buffer.len())])
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn read() -> (Option<String>, Option<String>) {
    (None, None)
}

/// The text before the first NUL, trimmed; `None` when empty.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
fn c_text(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    let text = String::from_utf8_lossy(&bytes[..end]).trim().to_string();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_strings_end_at_their_nul() {
        assert_eq!(c_text(b"iPhone17,3\0\0").as_deref(), Some("iPhone17,3"));
        assert_eq!(c_text(b"Pixel 10").as_deref(), Some("Pixel 10"));
        assert_eq!(c_text(b"\0"), None);
        assert_eq!(c_text(b"  \0x"), None);
    }

    #[test]
    fn the_desktop_build_names_its_platform() {
        assert_eq!(facts().platform, crate::platform());
    }
}
