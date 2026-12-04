//! How many CPU threads a local engine runs its model on.
//!
//! One per core this process may use, at most 8. The Windows app gives its
//! sherpa-onnx engines half the logical processors, which is one thread per
//! core on a processor with two threads per core. Counting the cores instead
//! also gives a processor without SMT, as most ARM chips, all of its cores.

use std::collections::HashSet;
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
///
/// `available_parallelism` reads the affinity of the calling thread, so the
/// cores come from that thread's status too. A thread's affinity can differ
/// from the main thread's, which `/proc/self/status` shows.
pub fn for_local_engine() -> usize {
    let logical = std::thread::available_parallelism().map(NonZeroUsize::get);
    threads_for(
        logical.ok(),
        Path::new("/proc/thread-self/status"),
        Path::new("/sys/devices/system/cpu"),
    )
}

/// [`threads`] with the cores read from `status`, in the shape of
/// `/proc/thread-self/status`, and `cpu_dir`, in the shape of
/// `/sys/devices/system/cpu`.
fn threads_for(logical: Option<usize>, status: &Path, cpu_dir: &Path) -> usize {
    threads(logical, usable_cores(status, cpu_dir))
}

/// `logical` is what `available_parallelism` says: the CPUs this process may
/// run on, or fewer under a cgroup quota, as in a container or a Flatpak
/// with a limit. `cores` is the physical cores among those CPUs. The smaller
/// of the two is what the engine can use without two of its threads sharing
/// one core.
fn threads(logical: Option<usize>, cores: Option<usize>) -> usize {
    let Some(logical) = logical else {
        return FALLBACK_THREADS;
    };
    cores
        .map_or(logical, |cores| logical.min(cores))
        .clamp(1, MAX_THREADS)
}

/// The physical cores among the online CPUs this process may run on. The
/// CPU affinity and a cpuset both narrow `Cpus_allowed_list` in `status`;
/// without it, all online CPUs count. The CPUs that share one core list the
/// same siblings, so both threads of a core count once, and a core counts
/// only if the process may use one of its threads. `None` when sysfs does
/// not say, as in some sandboxes.
fn usable_cores(status: &Path, cpu_dir: &Path) -> Option<usize> {
    let online = fs::read_to_string(cpu_dir.join("online"))
        .ok()
        .and_then(|text| cpu_list(&text));
    let allowed = fs::read_to_string(status)
        .ok()
        .and_then(|text| allowed_cpus(&text));
    let cpus = match (online, allowed) {
        (Some(online), Some(allowed)) => {
            let allowed: HashSet<usize> = allowed.into_iter().collect();
            online
                .into_iter()
                .filter(|cpu| allowed.contains(cpu))
                .collect()
        }
        (Some(cpus), None) | (None, Some(cpus)) => cpus,
        (None, None) => return None,
    };
    let mut siblings = Vec::new();
    for cpu in cpus {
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

/// The CPUs this thread may run on, from the `Cpus_allowed_list` line of
/// `/proc/thread-self/status`.
fn allowed_cpus(status: &str) -> Option<Vec<usize>> {
    let list = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))?;
    cpu_list(list)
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
    use std::path::PathBuf;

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

    #[test]
    fn reads_the_allowed_cpus_from_the_status() {
        let status = "Name:\ttypewhisper\nCpus_allowed:\tf0f\nCpus_allowed_list:\t0-3,8-11\n\
                      Mems_allowed_list:\t0\n";
        assert_eq!(allowed_cpus(status), Some(vec![0, 1, 2, 3, 8, 9, 10, 11]));
        assert_eq!(allowed_cpus("Name:\ttypewhisper\n"), None);
    }

    /// A folder with `status` in the shape of `/proc/thread-self/status` and `cpu`
    /// in the shape of `/sys/devices/system/cpu`, removed on drop.
    struct Fake(PathBuf);

    impl Fake {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("tw-cpus-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("cpu")).unwrap();
            Fake(dir)
        }

        fn status(&self) -> PathBuf {
            self.0.join("status")
        }

        fn cpus(&self) -> PathBuf {
            self.0.join("cpu")
        }

        fn online(self, list: &str) -> Self {
            fs::write(self.cpus().join("online"), format!("{list}\n")).unwrap();
            self
        }

        /// The process may run on these CPUs.
        fn allowed(self, list: &str) -> Self {
            let status = format!("Name:\ttypewhisper\nCpus_allowed_list:\t{list}\n");
            fs::write(self.status(), status).unwrap();
            self
        }

        /// Each CPU's siblings in the topology file `file`.
        fn siblings(self, file: &str, siblings: &[(usize, String)]) -> Self {
            for (cpu, list) in siblings {
                let topology = self.cpus().join(format!("cpu{cpu}/topology"));
                fs::create_dir_all(&topology).unwrap();
                fs::write(topology.join(file), format!("{list}\n")).unwrap();
            }
            self
        }

        /// The cores the engine gets threads for.
        fn cores(&self) -> Option<usize> {
            usable_cores(&self.status(), &self.cpus())
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// `cores` cores with two threads each, numbered as Intel and AMD do on
    /// Linux: CPU `n` and CPU `n + cores` share a core.
    fn smt(cores: usize) -> Vec<(usize, String)> {
        (0..2 * cores)
            .map(|cpu| (cpu, format!("{},{}", cpu % cores, cpu % cores + cores)))
            .collect()
    }

    /// `cores` cores with two threads each, numbered next to each other.
    fn smt_adjacent(cores: usize) -> Vec<(usize, String)> {
        (0..2 * cores)
            .map(|cpu| (cpu, format!("{}-{}", cpu & !1, cpu | 1)))
            .collect()
    }

    /// `cores` cores with one thread each.
    fn no_smt(cores: usize) -> Vec<(usize, String)> {
        (0..cores).map(|cpu| (cpu, cpu.to_string())).collect()
    }

    fn machine(name: &str, online: &str, siblings: &[(usize, String)]) -> Fake {
        Fake::new(name)
            .online(online)
            .siblings("core_cpus_list", siblings)
    }

    #[test]
    fn a_whole_machine_with_smt_gets_a_thread_per_core() {
        let fake = machine("whole", "0-15", &smt(8)).allowed("0-15");
        assert_eq!(fake.cores(), Some(8));
        assert_eq!(threads_for(Some(16), &fake.status(), &fake.cpus()), 8);

        let fake = machine("whole-small", "0-7", &smt(4)).allowed("0-7");
        assert_eq!(threads_for(Some(8), &fake.status(), &fake.cpus()), 4);
    }

    #[test]
    fn both_threads_of_some_cores_count_once() {
        // Eight cores with SMT, and an affinity or a cpuset with both threads
        // of four of them.
        let fake = machine("both", "0-15", &smt(8)).allowed("0-3,8-11");
        assert_eq!(fake.cores(), Some(4));
        assert_eq!(threads_for(Some(8), &fake.status(), &fake.cpus()), 4);

        let fake = machine("both-adjacent", "0-15", &smt_adjacent(8)).allowed("0-7");
        assert_eq!(fake.cores(), Some(4));
        assert_eq!(threads_for(Some(8), &fake.status(), &fake.cpus()), 4);
    }

    #[test]
    fn one_thread_of_each_core_counts_as_that_core() {
        let fake = machine("one", "0-15", &smt(8)).allowed("0-7");
        assert_eq!(fake.cores(), Some(8));
        assert_eq!(threads_for(Some(8), &fake.status(), &fake.cpus()), 8);

        let fake = machine("one-adjacent", "0-15", &smt_adjacent(8)).allowed("0,2,4");
        assert_eq!(fake.cores(), Some(3));
        assert_eq!(threads_for(Some(3), &fake.status(), &fake.cpus()), 3);
    }

    #[test]
    fn without_smt_each_allowed_cpu_is_a_core() {
        let fake = machine("arm", "0-5", &no_smt(6)).allowed("0-5");
        assert_eq!(threads_for(Some(6), &fake.status(), &fake.cpus()), 6);

        let fake = machine("arm-some", "0-5", &no_smt(6)).allowed("1,3,5");
        assert_eq!(threads_for(Some(3), &fake.status(), &fake.cpus()), 3);
    }

    #[test]
    fn a_cgroup_quota_below_the_cores_counts() {
        // available_parallelism counts a quota of two CPUs on a machine
        // whose eight cores the process may all use.
        let fake = machine("quota", "0-15", &smt(8)).allowed("0-15");
        assert_eq!(threads_for(Some(2), &fake.status(), &fake.cpus()), 2);
        // A quota below one CPU still leaves one thread.
        assert_eq!(threads_for(Some(1), &fake.status(), &fake.cpus()), 1);
        // A quota above the cores of a narrowed affinity: the cores count.
        let fake = machine("quota-affinity", "0-15", &smt(8)).allowed("0-3,8-11");
        assert_eq!(threads_for(Some(6), &fake.status(), &fake.cpus()), 4);
    }

    #[test]
    fn only_online_cpus_count() {
        // The affinity names CPUs that are offline now.
        let fake = machine("offline", "0-3,8-11", &smt(8)).allowed("0-15");
        assert_eq!(fake.cores(), Some(4));
    }

    #[test]
    fn reads_the_former_name_of_the_siblings() {
        let fake = Fake::new("old")
            .online("0-7")
            .siblings("thread_siblings_list", &smt(4))
            .allowed("0-1,4-5");
        assert_eq!(fake.cores(), Some(2));
    }

    #[test]
    fn missing_files_fall_back() {
        // No status: every online CPU counts, as before the affinity counted.
        let fake = machine("no-status", "0-15", &smt(8));
        assert_eq!(fake.cores(), Some(8));
        assert_eq!(threads_for(Some(8), &fake.status(), &fake.cpus()), 8);

        // No online list: the allowed CPUs count.
        let fake = Fake::new("no-online")
            .siblings("core_cpus_list", &smt(8))
            .allowed("0-3,8-11");
        assert_eq!(fake.cores(), Some(4));

        // A CPU without topology: the logical count counts.
        let fake = machine("gap", "0-1", &no_smt(1)).allowed("0-1");
        assert_eq!(fake.cores(), None);
        assert_eq!(threads_for(Some(2), &fake.status(), &fake.cpus()), 2);

        // No CPU in common.
        let fake = machine("disjoint", "0-3", &no_smt(4)).allowed("4-7");
        assert_eq!(fake.cores(), None);

        // Nothing at all: the logical count, or the old four without one.
        let fake = Fake::new("empty");
        assert_eq!(fake.cores(), None);
        assert_eq!(threads_for(Some(6), &fake.status(), &fake.cpus()), 6);
        assert_eq!(threads_for(None, &fake.status(), &fake.cpus()), 4);
    }

    #[test]
    fn this_machine_gets_between_one_and_eight() {
        assert!((1..=MAX_THREADS).contains(&for_local_engine()));
    }
}
