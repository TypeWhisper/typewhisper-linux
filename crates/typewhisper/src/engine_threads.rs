//! How many CPU threads a local engine runs its model on.
//!
//! One per core this process may use, at most 8. The Windows app gives its
//! sherpa-onnx engines half the logical processors, which is one thread per
//! core on a processor with two threads per core. Counting the cores instead
//! also gives a processor without SMT, as most ARM chips, all of its cores.

use std::fs;
use std::num::NonZeroUsize;
use std::path::Path;

/// The bound of the macOS app's llama.cpp and CrispASR servers and of the
/// Windows app's Parakeet CTC engine.
const MAX_THREADS: usize = 8;

/// The count before this rule existed, when the system does not say how many
/// processors there are.
const FALLBACK_THREADS: usize = 4;

/// The threads for `transcription.loadModel`: one per core this process may
/// run on, from 1 to [`MAX_THREADS`].
pub fn for_local_engine() -> usize {
    let logical = std::thread::available_parallelism().map(NonZeroUsize::get);
    let cores = physical_cores(Path::new("/sys/devices/system/cpu"));
    threads(logical.ok(), cores)
}

/// `logical` is what `available_parallelism` says, which already counts
/// the CPU affinity, a cgroup quota and so a Flatpak's or container's limit.
/// `cores` is the physical cores of the machine. The smaller of the two is
/// what the engine can use without two of its threads sharing one core.
fn threads(logical: Option<usize>, cores: Option<usize>) -> usize {
    let Some(logical) = logical else {
        return FALLBACK_THREADS;
    };
    cores
        .map_or(logical, |cores| logical.min(cores))
        .clamp(1, MAX_THREADS)
}

/// The physical cores among the online CPUs: the CPUs that share one core
/// list the same siblings. `None` when sysfs does not say, as in some
/// sandboxes.
fn physical_cores(cpu_dir: &Path) -> Option<usize> {
    let online = fs::read_to_string(cpu_dir.join("online")).ok()?;
    let mut siblings = Vec::new();
    for cpu in cpu_list(&online)? {
        let topology = cpu_dir.join(format!("cpu{cpu}/topology"));
        // Older kernels have only `thread_siblings_list`, the former name.
        let list = fs::read_to_string(topology.join("core_cpus_list"))
            .or_else(|_| fs::read_to_string(topology.join("thread_siblings_list")))
            .ok()?;
        siblings.push(list.trim().to_owned());
    }
    siblings.sort_unstable();
    siblings.dedup();
    (!siblings.is_empty()).then_some(siblings.len())
}

/// The CPUs in a list such as `0-3,8,10-11`.
fn cpu_list(text: &str) -> Option<Vec<usize>> {
    let mut cpus = Vec::new();
    for part in text.trim().split(',').filter(|part| !part.is_empty()) {
        match part.split_once('-') {
            Some((first, last)) => {
                let (first, last): (usize, usize) = (first.parse().ok()?, last.parse().ok()?);
                if first > last {
                    return None;
                }
                cpus.extend(first..=last);
            }
            None => cpus.push(part.parse().ok()?),
        }
    }
    Some(cpus)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_thread_per_core_up_to_eight() {
        // An ARM laptop or a VM without SMT.
        assert_eq!(threads(Some(6), Some(6)), 6);
        // Eight cores with two threads each.
        assert_eq!(threads(Some(16), Some(8)), 8);
        // Four cores with two threads each: as many as before.
        assert_eq!(threads(Some(8), Some(4)), 4);
        // Sixteen cores.
        assert_eq!(threads(Some(32), Some(16)), 8);
        assert_eq!(threads(Some(1), Some(1)), 1);
    }

    #[test]
    fn a_limit_on_the_process_counts() {
        // A Flatpak or a container that may use two of the eight cores.
        assert_eq!(threads(Some(2), Some(8)), 2);
    }

    #[test]
    fn without_topology_the_logical_count_counts() {
        assert_eq!(threads(Some(6), None), 6);
        assert_eq!(threads(Some(24), None), 8);
    }

    #[test]
    fn without_a_processor_count_the_old_four() {
        assert_eq!(threads(None, Some(12)), 4);
        assert_eq!(threads(None, None), 4);
    }

    #[test]
    fn reads_cpu_lists() {
        assert_eq!(cpu_list("0-3,8,10-11\n"), Some(vec![0, 1, 2, 3, 8, 10, 11]));
        assert_eq!(cpu_list("0"), Some(vec![0]));
        assert_eq!(cpu_list("3-1"), None);
        assert_eq!(cpu_list("x"), None);
    }

    /// A folder in the shape of `/sys/devices/system/cpu`, removed on drop.
    struct Sysfs(std::path::PathBuf);

    impl Drop for Sysfs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn sysfs(name: &str, online: &str, siblings: &[(usize, &str)], file: &str) -> Sysfs {
        let dir = std::env::temp_dir().join(format!("tw-cpus-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("online"), online).unwrap();
        for (cpu, list) in siblings {
            let topology = dir.join(format!("cpu{cpu}/topology"));
            fs::create_dir_all(&topology).unwrap();
            fs::write(topology.join(file), format!("{list}\n")).unwrap();
        }
        Sysfs(dir)
    }

    #[test]
    fn counts_cores_that_share_siblings_once() {
        // Four cores with two threads each, numbered as Intel and AMD do.
        let smt = [
            (0, "0,4"),
            (1, "1,5"),
            (2, "2,6"),
            (3, "3,7"),
            (4, "0,4"),
            (5, "1,5"),
            (6, "2,6"),
            (7, "3,7"),
        ];
        let dir = sysfs("smt", "0-7\n", &smt, "core_cpus_list");
        assert_eq!(physical_cores(&dir.0), Some(4));
        // An older kernel.
        let dir = sysfs("old", "0-7\n", &smt, "thread_siblings_list");
        assert_eq!(physical_cores(&dir.0), Some(4));
        // Without SMT each CPU is its own core.
        let dir = sysfs(
            "arm",
            "0-2\n",
            &[(0, "0"), (1, "1"), (2, "2")],
            "core_cpus_list",
        );
        assert_eq!(physical_cores(&dir.0), Some(3));
    }

    #[test]
    fn missing_topology_says_nothing() {
        let dir = sysfs("gap", "0-1\n", &[(0, "0")], "core_cpus_list");
        assert_eq!(physical_cores(&dir.0), None);
        assert_eq!(physical_cores(Path::new("/nonexistent/cpu")), None);
    }
}
