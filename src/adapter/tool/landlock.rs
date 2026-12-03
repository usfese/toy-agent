//! Linux filesystem write confinement. Read access and networking remain unrestricted.

#[cfg(not(target_os = "linux"))]
use std::path::Path;

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::CString;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::process::Command;
    use std::os::unix::process::CommandExt;

    const CREATE_RULESET_VERSION: u32 = 1;
    const RULE_PATH_BENEATH: u32 = 1;
    const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
    const RESOLVE_NO_SYMLINKS: u64 = 0x04;
    const WRITE_RIGHTS_ABI_3: u64 = (1 << 1) // WRITE_FILE
        | (1 << 4) | (1 << 5) // REMOVE_DIR, REMOVE_FILE
        | (1 << 6) | (1 << 7) | (1 << 8) | (1 << 9) // MAKE_CHAR, DIR, REG, SOCK
        | (1 << 10) | (1 << 11) | (1 << 12) // MAKE_FIFO, BLOCK, SYM
        | (1 << 13) | (1 << 14); // REFER, TRUNCATE
    const IOCTL_DEV: u64 = 1 << 15; // ABI 5

    #[repr(C)]
    struct RulesetAttr { handled_access_fs: u64 }
    #[repr(C)]
    struct PathBeneathAttr { allowed_access: u64, parent_fd: i32 }
    #[repr(C)]
    struct OpenHow { flags: u64, mode: u64, resolve: u64 }

    pub struct Ruleset(OwnedFd);

    impl Ruleset {
        pub fn prepare(workspace: &Path) -> io::Result<Self> {
            if !workspace.is_absolute() {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "workspace must be absolute"));
            }
            let path = CString::new(workspace.as_os_str().as_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "workspace contains NUL"))?;
            // Resolve the whole path without following symlinks, and retain the resulting
            // directory itself rather than looking it up again when installing the rule.
            let how = OpenHow {
                flags: (libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64,
                mode: 0,
                resolve: RESOLVE_NO_MAGICLINKS | RESOLVE_NO_SYMLINKS,
            };
            let dir = unsafe { libc::syscall(libc::SYS_openat2, libc::AT_FDCWD, path.as_ptr(), &how, std::mem::size_of::<OpenHow>()) };
            if dir < 0 { return Err(io::Error::last_os_error()); }
            let dir = unsafe { OwnedFd::from_raw_fd(dir as i32) };

            let abi = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<RulesetAttr>(), 0, CREATE_RULESET_VERSION) };
            if abi < 0 { return Err(io::Error::last_os_error()); }
            if abi < 3 { return Err(io::Error::new(io::ErrorKind::Unsupported, "Landlock ABI 3 is required")); }
            let rights = WRITE_RIGHTS_ABI_3 | if abi >= 5 { IOCTL_DEV } else { 0 };
            let attr = RulesetAttr { handled_access_fs: rights };
            let fd = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, &attr, std::mem::size_of::<RulesetAttr>(), 0) };
            if fd < 0 { return Err(io::Error::last_os_error()); }
            let ruleset = unsafe { OwnedFd::from_raw_fd(fd as i32) };
            let path_attr = PathBeneathAttr { allowed_access: rights, parent_fd: dir.as_raw_fd() };
            let result = unsafe { libc::syscall(libc::SYS_landlock_add_rule, ruleset.as_raw_fd(), RULE_PATH_BENEATH, &path_attr, 0) };
            if result < 0 { return Err(io::Error::last_os_error()); }
            Ok(Self(ruleset))
        }

        pub fn install_on_spawn(self, command: &mut Command) {
            unsafe {
                command.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::syscall(libc::SYS_landlock_restrict_self, self.0.as_raw_fd(), 0) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) use linux::Ruleset;

#[cfg(not(target_os = "linux"))]
pub(super) struct Ruleset;
#[cfg(not(target_os = "linux"))]
impl Ruleset {
    pub fn prepare(_workspace: &Path) -> std::io::Result<Self> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "Landlock is Linux-only"))
    }
    pub fn install_on_spawn(self, _command: &mut std::process::Command) {}
}
