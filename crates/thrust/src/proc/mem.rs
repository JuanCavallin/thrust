//! Memory probes and a fresh PATH (runner resilience spec §1).
//!
//! Every probe returns `None` on failure; callers treat that as "unknown" and fall back, never
//! block on it.

use std::ffi::OsString;

use super::TreeChild;

/// Physical memory, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemInfo {
    pub available: u64,
    pub total: u64,
}

/// Overrides [`system_memory`] in debug (test) builds: `available,total` in bytes.
pub const TEST_MEM_ENV: &str = "THRUST_TEST_MEM";

/// The machine's available and total physical memory. In debug builds `THRUST_TEST_MEM`
/// (`available,total` in bytes) replaces the probe; a malformed value reads as unknown.
pub fn system_memory() -> Option<MemInfo> {
    #[cfg(debug_assertions)]
    if let Some(v) = std::env::var_os(TEST_MEM_ENV) {
        return parse_test_mem(&v.to_string_lossy());
    }
    sys_memory()
}

impl TreeChild {
    /// Memory of the child's whole tree: the current resident total where the OS gives one
    /// (Linux, macOS), else the tree's peak (Windows: the job's peak commit). `None` when unknown.
    pub fn memory_bytes(&self) -> Option<u64> {
        self.tree.memory_bytes()
    }
}

/// The PATH a process started now would get: on Windows the registry `Path` of the machine,
/// then of the user, with `%VAR%` expanded, so a tool installed after the runner started is
/// found. Elsewhere the process `PATH`.
pub fn fresh_path() -> Option<OsString> {
    #[cfg(windows)]
    {
        win::fresh_path()
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("PATH")
    }
}

/// `available,total` in bytes, as `THRUST_TEST_MEM` carries it.
#[cfg(any(debug_assertions, test))]
fn parse_test_mem(text: &str) -> Option<MemInfo> {
    let (available, total) = text.split_once(',')?;
    Some(MemInfo {
        available: available.trim().parse().ok()?,
        total: total.trim().parse().ok()?,
    })
}

#[cfg(windows)]
fn sys_memory() -> Option<MemInfo> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a zeroed MEMORYSTATUSEX with dwLength set is what GlobalMemoryStatusEx expects.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `status` is a valid, properly sized out-parameter.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    checked(status.ullAvailPhys, status.ullTotalPhys)
}

#[cfg(target_os = "linux")]
fn sys_memory() -> Option<MemInfo> {
    parse_meminfo(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

/// `MemAvailable` and `MemTotal` (kB) from `/proc/meminfo`.
#[cfg(any(target_os = "linux", test))]
fn parse_meminfo(text: &str) -> Option<MemInfo> {
    let field = |name: &str| -> Option<u64> {
        let kb: u64 = text
            .lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()?;
        kb.checked_mul(1024)
    };
    checked(field("MemAvailable")?, field("MemTotal")?)
}

/// macOS, best effort: `hw.memsize` for the total; free + speculative + file-backed pageable
/// pages for what is available.
#[cfg(target_os = "macos")]
fn sys_memory() -> Option<MemInfo> {
    // SAFETY: sysconf has no memory-safety preconditions.
    let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    let total = sysctl_u64(c"hw.memsize")?;
    let pages = sysctl_u64(c"vm.page_free_count")?
        .checked_add(sysctl_u64(c"vm.page_speculative_count")?)?
        .checked_add(sysctl_u64(c"vm.page_pageable_external_count")?)?;
    checked(pages.checked_mul(page)?.min(total), total)
}

/// A 32- or 64-bit unsigned sysctl value.
#[cfg(target_os = "macos")]
fn sysctl_u64(name: &std::ffi::CStr) -> Option<u64> {
    let mut buf = [0u8; 8];
    let mut len: libc::size_t = buf.len();
    // SAFETY: `buf` holds `len` bytes and sysctlbyname writes at most `len`; no new value.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    match (rc, len) {
        (0, 4) => Some(u64::from(u32::from_ne_bytes(buf[..4].try_into().ok()?))),
        (0, 8) => Some(u64::from_ne_bytes(buf)),
        _ => None,
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn sys_memory() -> Option<MemInfo> {
    None
}

/// A sane reading: `0 < available <= total`, else unknown.
fn checked(available: u64, total: u64) -> Option<MemInfo> {
    if available > 0 && available <= total {
        Some(MemInfo { available, total })
    } else {
        None
    }
}

/// `%NAME%` replaced by the variable `lookup` gives; an unknown name stays as written, as
/// `ExpandEnvironmentStrings` leaves it.
#[cfg(any(windows, test))]
fn expand_vars(text: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after[..end];
        match (!name.is_empty()).then(|| lookup(name)).flatten() {
            Some(value) => {
                out.push_str(&value);
                rest = &after[end + 1..];
            }
            None => {
                // The closing `%` may open the next variable.
                out.push('%');
                out.push_str(name);
                rest = &after[end..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Machine then user PATH, empty parts dropped.
#[cfg(any(windows, test))]
fn join_paths(parts: &[Option<String>]) -> Option<String> {
    let joined = parts
        .iter()
        .flatten()
        .flat_map(|p| p.split(';'))
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(";");
    (!joined.is_empty()).then_some(joined)
}

#[cfg(windows)]
mod win {
    use std::ffi::OsString;

    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ,
        RRF_RT_REG_SZ, RegGetValueW,
    };

    const MACHINE_ENV: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
    const USER_ENV: &str = "Environment";

    pub(super) fn fresh_path() -> Option<OsString> {
        let expand = |raw: String| super::expand_vars(&raw, env_var);
        let machine = reg_path(HKEY_LOCAL_MACHINE, MACHINE_ENV).map(expand);
        let user = reg_path(HKEY_CURRENT_USER, USER_ENV).map(expand);
        super::join_paths(&[machine, user]).map(OsString::from)
    }

    /// A variable of this process, as `%NAME%` expands to (non-Unicode values are skipped).
    fn env_var(name: &str) -> Option<String> {
        std::env::var_os(name)?.into_string().ok()
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The `Path` value (`REG_SZ` or `REG_EXPAND_SZ`) of `root\subkey`, unexpanded.
    fn reg_path(root: HKEY, subkey: &str) -> Option<String> {
        let subkey = wide(subkey);
        let value = wide("Path");
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        let mut buf: Vec<u16> = vec![0; 2048];
        // The value may grow between calls: retry a few times on ERROR_MORE_DATA.
        for _ in 0..4 {
            let mut bytes = u32::try_from(buf.len() * 2).ok()?;
            // SAFETY: the strings are NUL-terminated; `buf` holds `bytes` bytes.
            let rc = unsafe {
                RegGetValueW(
                    root,
                    subkey.as_ptr(),
                    value.as_ptr(),
                    flags,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    &mut bytes,
                )
            };
            if rc == ERROR_MORE_DATA {
                buf.resize((bytes as usize).div_ceil(2) + 1, 0);
                continue;
            }
            if rc != ERROR_SUCCESS {
                return None;
            }
            let len = (bytes as usize / 2).min(buf.len());
            let text = &buf[..len];
            let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
            return Some(String::from_utf16_lossy(&text[..end]));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn test_mem_override_parses() {
        assert_eq!(
            parse_test_mem("1000,4000"),
            Some(MemInfo {
                available: 1000,
                total: 4000,
            })
        );
        assert_eq!(
            parse_test_mem(" 2147483648 , 17179869184 "),
            Some(MemInfo {
                available: 2 << 30,
                total: 16 << 30,
            })
        );
        for bad in ["", "1000", "a,b", "1000,", ",4000", "-1,4000", "1,2,3"] {
            assert_eq!(parse_test_mem(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn meminfo_parses() {
        let text = "MemTotal:       16000000 kB\nMemFree:  100 kB\nMemAvailable:    8000000 kB\n";
        assert_eq!(
            parse_meminfo(text),
            Some(MemInfo {
                available: 8_000_000 * 1024,
                total: 16_000_000 * 1024,
            })
        );
        assert_eq!(parse_meminfo("MemTotal: 100 kB\n"), None);
        // available above total is not a sane reading.
        assert_eq!(parse_meminfo("MemTotal: 1 kB\nMemAvailable: 2 kB\n"), None);
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn system_memory_is_sane() {
        let m = sys_memory().expect("memory probe");
        assert!(m.available > 0 && m.available <= m.total, "{m:?}");
        if std::env::var_os(TEST_MEM_ENV).is_none() {
            assert_eq!(system_memory().map(|m| m.total), Some(m.total));
        }
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn spawned_child_memory_is_measured() {
        let words: &[&str] = if cfg!(windows) {
            &[
                "powershell",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Start-Sleep 30",
            ]
        } else {
            &["sh", "-c", "sleep 30"]
        };
        let argv: Vec<OsString> = words.iter().map(OsString::from).collect();
        let mut child = super::super::spawn_tree(
            &argv,
            &std::env::temp_dir(),
            &super::super::EnvPolicy::Inherit,
            &[],
        )
        .expect("spawn");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = child.memory_bytes();
        while seen.is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
            seen = child.memory_bytes();
        }
        child.kill_tree();
        let _ = child.child.wait();
        assert!(seen.is_some_and(|b| b > 0), "{seen:?}");
    }

    #[test]
    fn expand_vars_like_windows() {
        let lookup = |name: &str| match name.to_ascii_uppercase().as_str() {
            "SYSTEMROOT" => Some(r"C:\Windows".to_owned()),
            "USERPROFILE" => Some(r"C:\Users\me".to_owned()),
            "X" => Some("y".to_owned()),
            _ => None,
        };
        assert_eq!(
            expand_vars(r"%SystemRoot%\system32;%USERPROFILE%\bin", lookup),
            r"C:\Windows\system32;C:\Users\me\bin"
        );
        assert_eq!(expand_vars(r"%NOPE%\x", lookup), r"%NOPE%\x");
        assert_eq!(expand_vars("5%%X%", lookup), "5%y");
        assert_eq!(expand_vars("a%b", lookup), "a%b");
        assert_eq!(expand_vars("%%", lookup), "%%");
        assert_eq!(expand_vars("plain", lookup), "plain");
    }

    #[test]
    fn join_paths_machine_then_user() {
        let s = |v: &str| Some(v.to_owned());
        assert_eq!(
            join_paths(&[s(r"C:\a;C:\b;"), s(r"C:\u")]),
            Some(r"C:\a;C:\b;C:\u".to_owned())
        );
        assert_eq!(join_paths(&[None, s(r"C:\u")]), Some(r"C:\u".to_owned()));
        assert_eq!(join_paths(&[None, s(";")]), None);
    }

    #[test]
    fn fresh_path_finds_the_shell() {
        let path = fresh_path().expect("a PATH");
        let sh = if cfg!(windows) { "powershell" } else { "sh" };
        assert!(
            super::super::resolve_binary(sh, &path).is_some(),
            "{path:?}"
        );
    }
}
