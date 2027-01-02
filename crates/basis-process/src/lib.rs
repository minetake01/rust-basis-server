//! What the system says about this process and its machine.

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// Looks at this process and the memory of the machine.
pub struct Observer {
    system: System,
    pid: Pid,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    /// Since the look before; 100 is one core.
    pub cpu_percent: f32,
    pub memory_bytes: u64,
    /// `None` where the system does not say.
    pub threads: Option<usize>,
}

/// Of the whole machine, in bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Memory {
    pub total: u64,
    pub available: u64,
}

/// How many threads can work without getting in each other's way: two on the same core take longer for
/// the same work, and count as busy for all that time.
pub fn workers() -> usize {
    // What this process may use, which can be less than the machine has.
    let usable = std::thread::available_parallelism().map_or(1, |count| count.get());
    let per_core = System::new()
        .physical_core_count()
        .filter(|cores| *cores > 0)
        .map_or(1, |cores| num_logical() / cores);
    (usable / per_core.max(1)).max(1)
}

/// The processors of the whole machine, as the system counts them.
fn num_logical() -> usize {
    let mut system = System::new();
    system.refresh_cpu_list(sysinfo::CpuRefreshKind::nothing());
    system.cpus().len()
}

impl Default for Observer {
    fn default() -> Self {
        Self::new()
    }
}

impl Observer {
    pub fn new() -> Self {
        Self {
            system: System::new(),
            pid: Pid::from_u32(std::process::id()),
        }
    }

    pub fn memory(&mut self) -> Memory {
        self.system.refresh_memory();
        Memory {
            total: self.system.total_memory(),
            available: self.system.available_memory(),
        }
    }

    /// `None` if the system does not find this process.
    pub fn usage(&mut self) -> Option<Usage> {
        let own = [self.pid];
        let wanted = ProcessRefreshKind::nothing().with_cpu().with_memory();
        self.system
            .refresh_processes_specifics(ProcessesToUpdate::Some(&own), true, wanted);
        self.system.process(self.pid).map(|process| Usage {
            cpu_percent: process.cpu_usage(),
            memory_bytes: process.memory(),
            threads: process.tasks().map(|tasks| tasks.len()),
        })
    }
}

/// Logical processors this process may use.
pub fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

/// Whether a process with this number runs on this machine.
pub fn is_running(process: u32) -> bool {
    let id = Pid::from_u32(process);
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::Some(&[id]), true);
    system.process(id).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_found() {
        assert!(is_running(std::process::id()));
        let mut observer = Observer::new();
        assert!(observer.usage().unwrap().memory_bytes > 0);
        assert!(observer.memory().total > 0);
    }
}
