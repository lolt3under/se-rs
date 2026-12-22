//! Copying the attributes that a rename-based edit would otherwise lose.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;

/// Copy extended attributes and the ACL.
#[cfg(target_os = "macos")]
pub fn copy_extended_attributes(from: &File, to: &File) -> io::Result<()> {
    // SAFETY: both descriptors stay open for the call, and a null state is
    // documented as "use defaults".
    let status = unsafe {
        libc::fcopyfile(
            from.as_raw_fd(),
            to.as_raw_fd(),
            std::ptr::null_mut(),
            libc::COPYFILE_ACL | libc::COPYFILE_XATTR,
        )
    };
    if status < 0 {
        return ignore_unsupported(io::Error::last_os_error());
    }
    Ok(())
}

/// Copy extended attributes. POSIX ACLs are among them on Linux, under
/// `system.posix_acl_access`.
#[cfg(target_os = "linux")]
pub fn copy_extended_attributes(from: &File, to: &File) -> io::Result<()> {
    use std::ffi::CStr;

    let names = read(|buffer, size| {
        // SAFETY: `buffer` is null with size 0, or valid for `size` bytes.
        unsafe { libc::flistxattr(from.as_raw_fd(), buffer.cast(), size) }
    });
    let names = match names {
        Ok(names) => names,
        Err(error) => return ignore_unsupported(error),
    };
    for name in names.split_inclusive(|&b| b == 0) {
        let Ok(name) = CStr::from_bytes_with_nul(name) else {
            continue;
        };
        // File capabilities vouch for the old contents. The kernel drops them
        // on a write, so an edit must not carry them over.
        if name.to_bytes() == b"security.capability" {
            continue;
        }
        let value = read(|buffer, size| {
            // SAFETY: as above, and `name` is NUL-terminated.
            unsafe { libc::fgetxattr(from.as_raw_fd(), name.as_ptr(), buffer.cast(), size) }
        });
        let copied = value.and_then(|value| {
            // SAFETY: `value` is valid for `value.len()` bytes.
            let status = unsafe {
                libc::fsetxattr(
                    to.as_raw_fd(),
                    name.as_ptr(),
                    value.as_ptr().cast(),
                    value.len(),
                    0,
                )
            };
            if status < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
        if let Err(error) = copied {
            ignore_unsupported(error)?;
        }
    }
    Ok(())
}

/// Call a size-then-fill system call until the buffer fits.
#[cfg(target_os = "linux")]
fn read(call: impl Fn(*mut u8, usize) -> isize) -> io::Result<Vec<u8>> {
    loop {
        let size = usize::try_from(call(std::ptr::null_mut(), 0))
            .map_err(|_| io::Error::last_os_error())?;
        if size == 0 {
            return Ok(Vec::new());
        }
        let mut buffer = vec![0; size];
        match usize::try_from(call(buffer.as_mut_ptr(), size)) {
            Ok(size) => {
                buffer.truncate(size);
                return Ok(buffer);
            }
            // It grew in between.
            Err(_) if io::Error::last_os_error().raw_os_error() == Some(libc::ERANGE) => {}
            Err(_) => return Err(io::Error::last_os_error()),
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn copy_extended_attributes(_: &File, _: &File) -> io::Result<()> {
    Ok(())
}

/// Filesystems without attributes have none to lose, and some attributes are
/// reserved for the system.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn ignore_unsupported(error: io::Error) -> io::Result<()> {
    match error.raw_os_error() {
        Some(libc::ENOTSUP | libc::EPERM | libc::EACCES | libc::ENODATA) => Ok(()),
        _ => Err(error),
    }
}
