//! Whether Perchbar runs from a Windows package, as the Store version does.

use std::sync::OnceLock;

/// The full name of the package this process runs from, or None for the
/// GitHub version. Asked once; it cannot change while the process runs.
pub fn full_name() -> Option<String> {
    static NAME: OnceLock<Option<String>> = OnceLock::new();
    NAME.get_or_init(ask_windows).clone()
}

fn ask_windows() -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{
        APPMODEL_ERROR_NO_PACKAGE, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS,
    };
    use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;

    let mut len = 0u32;
    // SAFETY: a length of 0 without a buffer only asks for the length.
    let mut rc = unsafe { GetCurrentPackageFullName(&mut len, None) };
    if rc == APPMODEL_ERROR_NO_PACKAGE {
        return None;
    }
    if rc == ERROR_INSUFFICIENT_BUFFER {
        let mut buf = vec![0u16; len as usize];
        // SAFETY: `buf` holds `len` UTF-16 units.
        rc = unsafe { GetCurrentPackageFullName(&mut len, Some(PWSTR(buf.as_mut_ptr()))) };
        if rc == ERROR_SUCCESS {
            let name = String::from_utf16_lossy(&buf);
            return Some(name.trim_end_matches('\0').to_string());
        }
    }
    log::warn!("cannot tell whether Perchbar runs from a package: {rc:?}");
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_normal_process_has_no_package() {
        // Tests never run from a package.
        assert_eq!(full_name(), None);
    }
}
