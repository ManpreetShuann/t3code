//! Passive decoder for cgroup-v2 resource accounting. This module never
//! opens a cgroup, configures a limit, or produces launch/cleanup evidence.

use crate::acp_launch_contract::ResourceCeilings;

const MAX_COUNTER_FILE_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CounterFile {
    CpuStat,
    PidsCurrent,
    MemoryCurrent,
    Events,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CounterError {
    Oversized(CounterFile),
    Malformed(CounterFile),
    Missing(CounterFile),
    Duplicate(CounterFile),
    CpuCounterRegressed,
}

impl std::fmt::Display for CounterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Oversized(file) => write!(f, "Oversized cgroup counter file: {file:?}."),
            Self::Malformed(file) => write!(f, "Malformed cgroup counter file: {file:?}."),
            Self::Missing(file) => write!(f, "Required cgroup counter is missing: {file:?}."),
            Self::Duplicate(file) => write!(f, "Required cgroup counter is duplicated: {file:?}."),
            Self::CpuCounterRegressed => f.write_str("The cgroup CPU counter regressed."),
        }
    }
}

impl std::error::Error for CounterError {}

/// Untrusted observations from four independently read, non-atomic files.
/// These values say nothing about which cgroup was read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CgroupCounters {
    cpu_usage_usec: u64,
    processes_current: u64,
    memory_current_bytes: u64,
    populated: bool,
}

/// A budget comparison, not evidence of configured or enforced limits.
/// Only aggregate CPU is a running counter. PIDs and memory are current
/// observations; a transient peak between samples is not detected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CgroupBudgetSample {
    pub cpu_used_usec: u64,
    pub cpu_budget_reached: bool,
    pub pids_above_ceiling: bool,
    pub memory_above_ceiling: bool,
}

impl CgroupCounters {
    pub fn parse(
        cpu_stat: &[u8],
        pids_current: &[u8],
        memory_current: &[u8],
        events: &[u8],
    ) -> Result<Self, CounterError> {
        let populated = match keyed_counter(events, CounterFile::Events, "populated")? {
            0 => false,
            1 => true,
            _ => return Err(CounterError::Malformed(CounterFile::Events)),
        };
        Ok(Self {
            cpu_usage_usec: keyed_counter(cpu_stat, CounterFile::CpuStat, "usage_usec")?,
            processes_current: scalar_counter(pids_current, CounterFile::PidsCurrent)?,
            memory_current_bytes: scalar_counter(memory_current, CounterFile::MemoryCurrent)?,
            populated,
        })
    }

    pub const fn cpu_usage_usec(self) -> u64 {
        self.cpu_usage_usec
    }

    pub const fn processes_current(self) -> u64 {
        self.processes_current
    }

    pub const fn memory_current_bytes(self) -> u64 {
        self.memory_current_bytes
    }

    /// The observed bit alone is not a cleanup receipt. A caller must verify
    /// the bound cgroup identity and that it cannot be repopulated.
    pub const fn populated(self) -> bool {
        self.populated
    }

    /// Compare against the *previous* observation. A CPU decrease means
    /// the observer must reject the accounting stream, not reset a budget.
    /// The caller must independently bind both samples to the same cgroup.
    pub fn observe_after(self, previous: Self) -> Result<(), CounterError> {
        self.cpu_usage_usec
            .checked_sub(previous.cpu_usage_usec)
            .map(|_| ())
            .ok_or(CounterError::CpuCounterRegressed)
    }

    /// Compare against the *initial* sample to compute the total CPU budget
    /// used. Call observe_after for each adjacent pair as well, since checking
    /// only against the initial sample cannot catch all regressions.
    pub fn compare_to_budget(
        self,
        initial: Self,
        ceilings: ResourceCeilings,
    ) -> Result<CgroupBudgetSample, CounterError> {
        let cpu_used_usec = self
            .cpu_usage_usec
            .checked_sub(initial.cpu_usage_usec)
            .ok_or(CounterError::CpuCounterRegressed)?;
        Ok(CgroupBudgetSample {
            cpu_used_usec,
            cpu_budget_reached: cpu_used_usec >= u64::from(ceilings.cpu_ms) * 1000,
            pids_above_ceiling: self.processes_current > u64::from(ceilings.processes),
            memory_above_ceiling: self.memory_current_bytes > ceilings.memory_bytes,
        })
    }
}

fn bounded_text(bytes: &[u8], file: CounterFile) -> Result<&str, CounterError> {
    if bytes.len() > MAX_COUNTER_FILE_BYTES {
        return Err(CounterError::Oversized(file));
    }
    if bytes
        .iter()
        .any(|byte| !byte.is_ascii_graphic() && !matches!(byte, b' ' | b'\t' | b'\n'))
    {
        return Err(CounterError::Malformed(file));
    }
    std::str::from_utf8(bytes).map_err(|_| CounterError::Malformed(file))
}

fn decimal(token: &str, file: CounterFile) -> Result<u64, CounterError> {
    if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(CounterError::Malformed(file));
    }
    token.parse().map_err(|_| CounterError::Malformed(file))
}

fn scalar_counter(bytes: &[u8], file: CounterFile) -> Result<u64, CounterError> {
    let mut words = bounded_text(bytes, file)?.split_ascii_whitespace();
    let word = words.next().ok_or(CounterError::Missing(file))?;
    if words.next().is_some() {
        return Err(CounterError::Malformed(file));
    }
    decimal(word, file)
}

fn keyed_counter(bytes: &[u8], file: CounterFile, wanted: &str) -> Result<u64, CounterError> {
    let mut observed = None;
    for line in bounded_text(bytes, file)?.lines() {
        let mut words = line.split_ascii_whitespace();
        let Some(key) = words.next() else {
            continue;
        };
        // Accept future counter names, but not malformed records.
        if !key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(CounterError::Malformed(file));
        }
        let word = words.next().ok_or(CounterError::Malformed(file))?;
        if words.next().is_some() {
            return Err(CounterError::Malformed(file));
        }
        let value = decimal(word, file)?;
        if key == wanted && observed.replace(value).is_some() {
            return Err(CounterError::Duplicate(file));
        }
    }
    observed.ok_or(CounterError::Missing(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(cpu: u64, pids: u64, memory: u64, populated: u8) -> CgroupCounters {
        CgroupCounters::parse(
            format!("usage_usec {cpu}\nuser_usec 30\nsystem_usec 20\n").as_bytes(),
            format!("{pids}\n").as_bytes(),
            format!("{memory}\n").as_bytes(),
            format!("populated {populated}\nfrozen 0\n").as_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn reads_kernel_style_values_with_extra_fields() {
        let observation = sample(902, 4, 4096, 1);
        assert_eq!(observation.cpu_usage_usec(), 902);
        assert_eq!(observation.processes_current(), 4);
        assert_eq!(observation.memory_current_bytes(), 4096);
        assert!(observation.populated());
        assert!(!sample(1352, 0, 0, 0).populated());
    }

    #[test]
    fn refuses_absent_duplicate_malformed_and_oversized_data() {
        for (cpu, pids, memory, events, expected) in [
            (
                b"user_usec 30".as_slice(),
                b"4".as_slice(),
                b"4096".as_slice(),
                b"populated 1".as_slice(),
                CounterError::Missing(CounterFile::CpuStat),
            ),
            (
                b"usage_usec 10\nusage_usec 10",
                b"4",
                b"4096",
                b"populated 1",
                CounterError::Duplicate(CounterFile::CpuStat),
            ),
            (
                b"usage_usec 10",
                b"4 5",
                b"4096",
                b"populated 1",
                CounterError::Malformed(CounterFile::PidsCurrent),
            ),
            (
                b"usage_usec 10",
                b"4",
                b"18446744073709551616",
                b"populated 1",
                CounterError::Malformed(CounterFile::MemoryCurrent),
            ),
            (
                b"usage_usec 10",
                b"4",
                b"4096",
                b"populated 2",
                CounterError::Malformed(CounterFile::Events),
            ),
            (
                b"usage_usec 10",
                b"4",
                b"4096",
                b"populated 0\npopulated 1",
                CounterError::Duplicate(CounterFile::Events),
            ),
            (
                b"usage_usec +10",
                b"4",
                b"4096",
                b"populated 1",
                CounterError::Malformed(CounterFile::CpuStat),
            ),
        ] {
            assert_eq!(
                CgroupCounters::parse(cpu, pids, memory, events),
                Err(expected)
            );
        }
        assert_eq!(
            CgroupCounters::parse(
                &[b' '; MAX_COUNTER_FILE_BYTES + 1],
                b"4",
                b"4096",
                b"populated 1"
            ),
            Err(CounterError::Oversized(CounterFile::CpuStat))
        );
    }

    #[test]
    fn compares_cumulative_cpu_and_rejects_regression_without_using_gauges_as_counters() {
        let budget = ResourceCeilings {
            wall_ms: 10,
            cpu_ms: 3,
            processes: 2,
            open_files: 4,
            memory_bytes: 1024,
            writable_bytes: 512,
            output_bytes: 512,
        };
        let initial = sample(200, 2, 1024, 1);
        let high = sample(3199, 3, 2048, 1);
        assert_eq!(
            high.compare_to_budget(initial, budget),
            Ok(CgroupBudgetSample {
                cpu_used_usec: 2999,
                cpu_budget_reached: false,
                pids_above_ceiling: true,
                memory_above_ceiling: true,
            })
        );
        let boundary = sample(3200, 2, 1024, 1);
        assert_eq!(boundary.observe_after(high), Ok(()));
        assert_eq!(
            boundary.compare_to_budget(initial, budget),
            Ok(CgroupBudgetSample {
                cpu_used_usec: 3000,
                cpu_budget_reached: true,
                pids_above_ceiling: false,
                memory_above_ceiling: false,
            })
        );
        assert_eq!(
            high.observe_after(boundary),
            Err(CounterError::CpuCounterRegressed)
        );
        assert_eq!(
            initial.compare_to_budget(high, budget),
            Err(CounterError::CpuCounterRegressed)
        );
    }
}
