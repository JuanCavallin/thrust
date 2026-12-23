//! How loaded the machine is right now, for `cargo bench -p thrust-board --bench hook`: the
//! PreToolUse timings measured 17 ms idle and 93 ms next to parallel builds (dogfood finding
//! 10), so the bench says when its numbers cannot be trusted. Memory is the runner's own
//! admission probe ([`super::system_memory`]); the CPU reading is sampled over a short window
//! (Windows `GetSystemTimes`, Linux `/proc/stat`, macOS `host_statistics`; unknown elsewhere, and unknown never warns).

use std::time::Duration;

/// CPU busier than this share (0 to 1) over the sample window is a loaded machine.
pub const BUSY_CPU: f64 = 0.5;
/// Less available memory than this (bytes) is a loaded machine.
pub const LOW_AVAILABLE: u64 = 2 << 30;
/// How long [`sample`] watches the CPU.
pub const WINDOW: Duration = Duration::from_millis(500);

/// What [`sample`] read; `None` is unknown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Load {
    /// Share of CPU time spent busy over the window, 0 to 1.
    pub cpu_busy: Option<f64>,
    /// Available physical memory in bytes.
    pub available: Option<u64>,
}

/// Reads the load, taking `window` for the CPU.
pub fn sample(window: Duration) -> Load {
    let before = ticks();
    std::thread::sleep(window);
    let after = ticks();
    Load {
        cpu_busy: before.zip(after).and_then(|(a, b)| busy_between(a, b)),
        available: super::system_memory().map(|m| m.available),
    }
}

/// Why timings taken under `load` cannot be trusted, or `None` when the machine is quiet (or
/// nothing could be read).
pub fn warning(load: &Load) -> Option<String> {
    let mut why = Vec::new();
    if let Some(cpu) = load.cpu_busy.filter(|c| *c > BUSY_CPU) {
        why.push(format!("CPU {:.0}% busy", cpu * 100.0));
    }
    if let Some(mem) = load.available.filter(|m| *m < LOW_AVAILABLE) {
        why.push(format!(
            "{:.1} GiB memory available",
            mem as f64 / (1u64 << 30) as f64
        ));
    }
    (!why.is_empty()).then(|| {
        format!(
            "the machine is loaded ({}); these timings are unreliable, rerun when it is idle",
            why.join(", ")
        )
    })
}

/// Cumulative CPU time: idle and total, in whatever unit the OS counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ticks {
    idle: u64,
    total: u64,
}

/// The busy share between two readings; `None` when no time passed or the counters went back.
fn busy_between(a: Ticks, b: Ticks) -> Option<f64> {
    let total = b.total.checked_sub(a.total).filter(|t| *t > 0)?;
    let idle = b.idle.checked_sub(a.idle)?.min(total);
    Some(1.0 - idle as f64 / total as f64)
}

#[cfg(windows)]
fn ticks() -> Option<Ticks> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut idle, mut kernel, mut user) = (zero, zero, zero);
    // SAFETY: three valid FILETIME out-parameters.
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let n = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    // Kernel time includes idle time.
    Some(Ticks {
        idle: n(idle),
        total: n(kernel) + n(user),
    })
}

#[cfg(target_os = "linux")]
fn ticks() -> Option<Ticks> {
    parse_proc_stat(&std::fs::read_to_string("/proc/stat").ok()?)
}

#[cfg(target_os = "macos")]
fn ticks() -> Option<Ticks> {
    let mut ticks: [libc::natural_t; libc::CPU_STATE_MAX as usize] = Default::default();
    let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
    // SAFETY: HOST_CPU_LOAD_INFO writes at most `count` 32-bit counters, the length of `ticks`.
    #[allow(deprecated)] // The mach2 crate would be a new dependency for one call.
    let rc = unsafe {
        libc::host_statistics(
            libc::mach_host_self(),
            libc::HOST_CPU_LOAD_INFO,
            ticks.as_mut_ptr().cast(),
            &mut count,
        )
    };
    (rc == libc::KERN_SUCCESS).then(|| Ticks {
        idle: u64::from(ticks[libc::CPU_STATE_IDLE as usize]),
        total: ticks.iter().copied().map(u64::from).sum(),
    })
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn ticks() -> Option<Ticks> {
    None
}

/// The first line of `/proc/stat`: `cpu user nice system idle iowait irq softirq steal ...`.
#[cfg(any(target_os = "linux", test))]
fn parse_proc_stat(text: &str) -> Option<Ticks> {
    let line = text.lines().next()?.strip_prefix("cpu ")?;
    let fields: Vec<u64> = line
        .split_whitespace()
        .map_while(|v| v.parse().ok())
        .collect();
    // user nice system idle iowait: iowait is time the CPU had nothing to run.
    if fields.len() < 5 {
        return None;
    }
    let total = fields.iter().take(8).sum();
    Some(Ticks {
        idle: fields[3] + fields[4],
        total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn busy_share_is_the_non_idle_part_of_the_window() {
        let a = Ticks {
            idle: 100,
            total: 200,
        };
        assert_eq!(
            busy_between(
                a,
                Ticks {
                    idle: 150,
                    total: 300
                }
            ),
            Some(0.5)
        );
        assert_eq!(
            busy_between(
                a,
                Ticks {
                    idle: 200,
                    total: 300
                }
            ),
            Some(0.0)
        );
        assert_eq!(
            busy_between(
                a,
                Ticks {
                    idle: 100,
                    total: 300
                }
            ),
            Some(1.0)
        );
        // No time passed, or the counters went back: unknown.
        assert_eq!(busy_between(a, a), None);
        assert_eq!(
            busy_between(
                a,
                Ticks {
                    idle: 0,
                    total: 100
                }
            ),
            None
        );
    }

    #[test]
    fn proc_stat_reads_the_aggregate_line() {
        let text = "cpu  10 0 20 60 10 0 0 0 0 0\ncpu0 5 0 10 30 5 0 0 0 0 0\nintr 1\n";
        assert_eq!(
            parse_proc_stat(text),
            Some(Ticks {
                idle: 70,
                total: 100
            })
        );
        assert_eq!(parse_proc_stat("intr 1\n"), None);
        assert_eq!(parse_proc_stat("cpu  1 2\n"), None);
    }

    #[test]
    fn a_quiet_machine_gets_no_warning() {
        let quiet = Load {
            cpu_busy: Some(0.1),
            available: Some(8 * GIB),
        };
        assert_eq!(warning(&quiet), None);
        // The edges are not loaded: over 50% busy and under 2 GiB are.
        let edge = Load {
            cpu_busy: Some(0.5),
            available: Some(2 * GIB),
        };
        assert_eq!(warning(&edge), None);
        // Unknown never warns.
        let unknown = Load {
            cpu_busy: None,
            available: None,
        };
        assert_eq!(warning(&unknown), None);
    }

    #[test]
    fn a_busy_cpu_or_low_memory_is_unreliable() {
        let busy = Load {
            cpu_busy: Some(0.83),
            available: Some(8 * GIB),
        };
        let w = warning(&busy).unwrap();
        assert!(
            w.contains("CPU 83% busy") && w.contains("unreliable"),
            "{w}"
        );
        let low = Load {
            cpu_busy: Some(0.1),
            available: Some(GIB + GIB / 2),
        };
        let w = warning(&low).unwrap();
        assert!(w.contains("1.5 GiB memory available"), "{w}");
        let both = Load {
            cpu_busy: Some(0.9),
            available: Some(GIB),
        };
        let w = warning(&both).unwrap();
        assert!(w.contains("CPU 90% busy, 1.0 GiB memory available"), "{w}");
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_live_cpu_reading_is_a_share() {
        let load = sample(Duration::from_millis(100));
        assert!(
            load.cpu_busy.is_some_and(|c| (0.0..=1.0).contains(&c)),
            "{load:?}"
        );
    }
}
