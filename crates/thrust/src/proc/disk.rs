//! Free disk on the build volume (dogfood finding 13): a full disk fails links with LNK1180 and
//! LNK1318 and leaves a hung rustc behind, so the runner starts no session and no merge gate
//! under a threshold (default 10 GiB, `THRUST_MIN_FREE_DISK_GB`; `0` turns the check off) and
//! `thrust doctor` warns.
//!
//! A probe that fails reads as unknown, and unknown never holds anything.

use std::path::{Path, PathBuf};
use std::sync::Arc;

const GIB: u64 = 1 << 30;

/// The free space (in whole GiB) under which nothing starts.
pub const MIN_FREE_DISK_ENV: &str = "THRUST_MIN_FREE_DISK_GB";
/// The threshold when the variable is absent or malformed.
pub const DEFAULT_MIN_FREE_GB: u64 = 10;
/// Overrides the probe in debug (test) builds: free bytes.
pub const TEST_DISK_ENV: &str = "THRUST_TEST_DISK";

/// The threshold in bytes: `THRUST_MIN_FREE_DISK_GB`, else [`DEFAULT_MIN_FREE_GB`] GiB.
pub fn min_free_bytes() -> u64 {
    std::env::var(MIN_FREE_DISK_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_MIN_FREE_GB)
        .saturating_mul(GIB)
}

/// The volume the builds of a repo checked out at `repo` write to: the run's
/// `CARGO_TARGET_DIR` when it sets one, else the checkout (task worktrees, the warm target dirs
/// in `.git` and `.thrust/worktrees` all live in it).
pub fn build_volume(repo: &Path) -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(|| repo.to_path_buf(), PathBuf::from)
}

/// Free bytes (available to this user) on the volume holding `path`, or on its nearest existing
/// ancestor when `path` is not there yet. `None` when unknown. Debug builds read
/// `THRUST_TEST_DISK` first, and a machine faked with `THRUST_TEST_MEM` has no real disk
/// reading: tests that pin the machine are never held by the host's disk.
pub fn free_bytes(path: &Path) -> Option<u64> {
    #[cfg(debug_assertions)]
    {
        if let Some(v) = std::env::var_os(TEST_DISK_ENV) {
            return v.to_string_lossy().trim().parse().ok();
        }
        if std::env::var_os(super::TEST_MEM_ENV).is_some() {
            return None;
        }
    }
    let existing = path.ancestors().find(|p| p.exists())?;
    fs4::available_space(existing).ok()
}

/// What a disk probe returns for a path.
pub type DiskProbe = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// Free disk is under the threshold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskLow {
    pub free: u64,
    pub min: u64,
    pub path: PathBuf,
}

impl std::fmt::Display for DiskLow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "low disk: {} free on the volume of {}, under the {} threshold ({MIN_FREE_DISK_ENV}); free some space",
            human(self.free),
            self.path.display(),
            human(self.min)
        )
    }
}

/// Bytes as `12.3G` or `512M` (one decimal over a GiB, whole MiB under).
pub fn human(n: u64) -> String {
    crate::runner::admit::human_size(n)
}

/// The threshold and the probe, as the runner and the merge drain hold them.
#[derive(Clone)]
pub struct DiskGuard {
    /// Under this many free bytes nothing starts; `0` never holds.
    pub min: u64,
    probe: DiskProbe,
}

impl DiskGuard {
    /// The live probe and `THRUST_MIN_FREE_DISK_GB`.
    pub fn live() -> DiskGuard {
        DiskGuard {
            min: min_free_bytes(),
            probe: Arc::new(free_bytes),
        }
    }

    /// A scripted probe (tests).
    pub fn with_probe(min: u64, probe: DiskProbe) -> DiskGuard {
        DiskGuard { min, probe }
    }

    /// Never holds.
    pub fn off() -> DiskGuard {
        DiskGuard::with_probe(0, Arc::new(|_| None))
    }

    /// `Some` when the free space on `volume` is known and under the threshold.
    pub fn low(&self, volume: &Path) -> Option<DiskLow> {
        if self.min == 0 {
            return None;
        }
        let free = (self.probe)(volume)?;
        (free < self.min).then(|| DiskLow {
            free,
            min: self.min,
            path: volume.to_path_buf(),
        })
    }
}

impl std::fmt::Debug for DiskGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskGuard")
            .field("min", &self.min)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard(min_gb: u64, free_gb: Option<u64>) -> DiskGuard {
        DiskGuard::with_probe(min_gb * GIB, Arc::new(move |_| free_gb.map(|g| g * GIB)))
    }

    #[test]
    fn holds_only_under_the_threshold() {
        let v = Path::new("v");
        assert!(guard(10, Some(9)).low(v).is_some());
        assert!(guard(10, Some(10)).low(v).is_none());
        assert!(guard(10, Some(64)).low(v).is_none());
    }

    #[test]
    fn unknown_or_off_never_holds() {
        let v = Path::new("v");
        assert!(guard(10, None).low(v).is_none());
        assert!(guard(0, Some(0)).low(v).is_none());
        assert!(DiskGuard::off().low(v).is_none());
    }

    #[test]
    fn the_message_names_the_numbers_and_the_variable() {
        let low = guard(10, Some(3)).low(Path::new("v")).unwrap();
        let text = low.to_string();
        assert!(text.contains("3G free"), "{text}");
        assert!(text.contains("10G threshold"), "{text}");
        assert!(text.contains(MIN_FREE_DISK_ENV), "{text}");
    }

    #[test]
    fn the_real_probe_reads_the_nearest_existing_ancestor() {
        let d = tempfile::tempdir().unwrap();
        let missing = d.path().join("not").join("there").join("yet");
        if std::env::var_os(TEST_DISK_ENV).is_none()
            && std::env::var_os(crate::proc::TEST_MEM_ENV).is_none()
        {
            assert!(free_bytes(&missing).is_some_and(|b| b > 0));
        }
    }
}
