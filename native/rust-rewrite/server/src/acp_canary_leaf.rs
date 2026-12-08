//! Setup for one empty Linux cgroup-v2 canary leaf.
//!
//! The caller must already own an exclusively delegated parent directory FD,
//! with the supervisor outside that domain's direct membership. This helper
//! creates only a fresh generated child, never writes the parent or admits a
//! task. Observed memory/PID settings are not CPU limits, a cleanup receipt,
//! sandbox evidence, or permission to start an ACP provider.

use std::{
    fs::File,
    io::{Read, Write},
};

use rustix::{
    fd::OwnedFd,
    fs::{
        AtFlags, FileType, Mode, OFlags, ResolveFlags, fstat, fstatfs, mkdirat, openat2, statat,
        unlinkat,
    },
    process::geteuid,
};

use crate::acp_cgroup_counters::CgroupCounters;

const MAX_MEMORY_BYTES: u64 = 512 * 1024 * 1024;
const MIN_MEMORY_BYTES: u64 = 4096;
const MAX_PIDS: u16 = 16;
const MAX_CONTROL_BYTES: usize = 512;
const MAX_COUNTER_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CanaryLeafError {
    InvalidLimits,
    ParentUnavailable,
    CreationFailed,
    ObservationsUnavailable,
    LeafNotEmpty,
    LimitsNotConfirmed,
    CleanupUnconfirmed,
}

/// One passive observation of an empty, descriptor-bound canary leaf.
/// The reads are not atomic; this is not a resource enforcement, cleanup,
/// launch, or readiness proof. It carries no authority or descriptor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EmptyLeafObservation {
    counters: CgroupCounters,
}

impl EmptyLeafObservation {
    pub const fn counters(self) -> CgroupCounters {
        self.counters
    }
}

/// The exact fresh directory, held by descriptor along with its parent.
/// No caller-supplied path, leaf name, FD accessor or launch authority.
#[must_use = "Remove the empty leaf explicitly to confirm cleanup"]
pub struct CanaryLeaf {
    parent: OwnedFd,
    leaf: OwnedFd,
    name: String,
    memory_limit: u64,
    process_limit: u64,
    removed: bool,
}

impl CanaryLeaf {
    /// Prepare only an empty generated child of the caller's exclusively
    /// owned cgroup2 domain. The caller, not OS metadata, establishes the
    /// delegation boundary and excludes other writers to that parent.
    pub fn prepare_empty(
        parent: OwnedFd,
        memory_bytes: u64,
        pids: u16,
    ) -> Result<Self, CanaryLeafError> {
        let [memory, processes] = validated_limits(memory_bytes, pids)?;
        if !owned_directory(&parent)
            || control_text(&parent, "cgroup.type").as_deref() != Some("domain\n")
            || control_text(&parent, "cgroup.procs").as_deref() != Some("")
            || !control_text(&parent, "cgroup.subtree_control").is_some_and(|value| {
                let mut names = value.split_ascii_whitespace();
                names.clone().any(|name| name == "pids") && names.any(|name| name == "memory")
            })
        {
            return Err(CanaryLeafError::ParentUnavailable);
        }
        let name = generated_name(uuid::Uuid::new_v4());
        mkdirat(&parent, name.as_str(), Mode::from_bits_truncate(0o700))
            .map_err(|_| CanaryLeafError::CreationFailed)?;

        // Do not try to unlink a name we could not bind to our own cgroup FD.
        let leaf = open_exact(&parent, &name, OFlags::PATH | OFlags::DIRECTORY)
            .ok_or(CanaryLeafError::CleanupUnconfirmed)?;
        let mut prepared = Self {
            parent,
            leaf,
            name,
            memory_limit: memory,
            process_limit: processes,
            removed: false,
        };
        let setup = (|| {
            prepared.confirm_empty()?;
            prepared.install_limit("memory.max", memory)?;
            prepared.install_limit("pids.max", processes)?;
            prepared.confirm_empty()?;
            prepared.confirm_limit("memory.max", memory)?;
            prepared.confirm_limit("pids.max", processes)
        })();
        match setup {
            Ok(()) => Ok(prepared),
            Err(error) if prepared.remove_checked().is_ok() => Err(error),
            Err(_) => Err(CanaryLeafError::CleanupUnconfirmed),
        }
    }

    /// Confirm the existing exact selected name still references this leaf
    /// and that the cgroup reports neither directly nor recursively populated.
    /// These separate observations do not replace the caller's exclusivity
    /// assurance or imply that an earlier process tree was reaped.
    pub fn confirm_empty(&self) -> Result<(), CanaryLeafError> {
        use CanaryLeafError as E;
        if self.removed || !owned_directory(&self.leaf) || !self.same_entry() {
            return Err(E::ObservationsUnavailable);
        }
        if control_text(&self.leaf, "cgroup.type").as_deref() != Some("domain\n") {
            return Err(E::ObservationsUnavailable);
        }
        let events = control_text(&self.leaf, "cgroup.events").ok_or(E::ObservationsUnavailable)?;
        let procs = control_text(&self.leaf, "cgroup.procs").ok_or(E::ObservationsUnavailable)?;
        let pids = control_text(&self.leaf, "pids.current")
            .as_deref()
            .and_then(decimal_line)
            .ok_or(E::ObservationsUnavailable)?;
        if population(&events).ok_or(E::ObservationsUnavailable)? || !procs.is_empty() || pids != 0
        {
            return Err(E::LeafNotEmpty);
        }
        Ok(())
    }

    /// Read the known CPU, PID, memory and population counters relative to
    /// this exact leaf without admitting tasks or mutating any controls.
    /// Require matching samples between identity/emptiness/limit checks.
    /// An empty cgroup may still have accounting charges; this view does
    /// not claim zero historical CPU or zero memory. Because the kernel
    /// exposes separate files, matching samples cannot rule out a transient
    /// change. The caller still has to exclude other writers.
    pub fn observe_empty(&self) -> Result<EmptyLeafObservation, CanaryLeafError> {
        self.confirm_observation_scope()?;
        let read = |name| control_bytes(&self.leaf, name, MAX_COUNTER_BYTES);
        let before = read_counters(read)?;
        self.confirm_empty()?;
        let after = read_counters(read)?;
        self.confirm_observation_scope()?;
        consistent_empty_sample(before, after, self.memory_limit)
    }

    fn confirm_observation_scope(&self) -> Result<(), CanaryLeafError> {
        if !owned_directory(&self.parent) {
            return Err(CanaryLeafError::ObservationsUnavailable);
        }
        self.confirm_empty()?;
        self.confirm_limit("memory.max", self.memory_limit)?;
        self.confirm_limit("pids.max", self.process_limit)
    }

    /// Remove only the exact original empty leaf. There is no recursive
    /// cleanup, task kill, signaling, or fallback to another target.
    pub fn remove_empty(mut self) -> Result<(), CanaryLeafError> {
        self.remove_checked()
    }

    fn remove_checked(&mut self) -> Result<(), CanaryLeafError> {
        self.confirm_empty()?;
        if !self.same_entry() {
            return Err(CanaryLeafError::CleanupUnconfirmed);
        }
        // The kernel refuses rmdir if the leaf has processes or children.
        // The parent must be exclusively controlled to preclude rename races.
        unlinkat(&self.parent, self.name.as_str(), AtFlags::REMOVEDIR)
            .map_err(|_| CanaryLeafError::CleanupUnconfirmed)?;
        self.removed = true;
        Ok(())
    }

    fn same_entry(&self) -> bool {
        let open = fstat(&self.leaf);
        let named = statat(&self.parent, self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW);
        match (open, named) {
            (Ok(open), Ok(named)) => {
                FileType::from_raw_mode(named.st_mode) == FileType::Directory
                    && open.st_dev == named.st_dev
                    && open.st_ino == named.st_ino
            }
            _ => false,
        }
    }

    fn install_limit(&self, control: &str, wanted: u64) -> Result<(), CanaryLeafError> {
        if !self.same_entry() {
            return Err(CanaryLeafError::ObservationsUnavailable);
        }
        let mut file = control_file(&self.leaf, control, OFlags::WRONLY)
            .ok_or(CanaryLeafError::LimitsNotConfirmed)?;
        let value = format!("{wanted}\n");
        // This is one kernel control operation; never retry a partial write
        // by sending a different suffix as a second command.
        if file.write(value.as_bytes()).ok() != Some(value.len()) {
            return Err(CanaryLeafError::LimitsNotConfirmed);
        }
        self.confirm_limit(control, wanted)
    }

    fn confirm_limit(&self, control: &str, wanted: u64) -> Result<(), CanaryLeafError> {
        if control_text(&self.leaf, control)
            .as_deref()
            .and_then(decimal_line)
            != Some(wanted)
        {
            // Never claim a requested value when the kernel rounded it,
            // left it unlimited, or another writer changed the control.
            return Err(CanaryLeafError::LimitsNotConfirmed);
        }
        Ok(())
    }
}

impl Drop for CanaryLeaf {
    fn drop(&mut self) {
        if !self.removed {
            let _ = self.remove_checked();
        }
    }
}

fn validated_limits(memory_bytes: u64, pids: u16) -> Result<[u64; 2], CanaryLeafError> {
    if !(MIN_MEMORY_BYTES..=MAX_MEMORY_BYTES).contains(&memory_bytes)
        || !(1..=MAX_PIDS).contains(&pids)
    {
        return Err(CanaryLeafError::InvalidLimits);
    }
    Ok([memory_bytes, u64::from(pids)])
}

fn generated_name(id: uuid::Uuid) -> String {
    format!("t3-acp-canary-{}", id.simple())
}

fn open_exact(dir: &OwnedFd, name: &str, flags: OFlags) -> Option<OwnedFd> {
    openat2(
        dir,
        name,
        flags | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH
            | ResolveFlags::NO_XDEV
            | ResolveFlags::NO_SYMLINKS
            | ResolveFlags::NO_MAGICLINKS,
    )
    .ok()
}

fn cgroup2(fd: &OwnedFd) -> bool {
    fstatfs(fd).is_ok_and(|stat| stat.f_type == 0x6367_7270)
}

fn owned_directory(fd: &OwnedFd) -> bool {
    cgroup2(fd)
        && fstat(fd).is_ok_and(|stat| {
            FileType::from_raw_mode(stat.st_mode) == FileType::Directory
                && stat.st_uid == geteuid().as_raw()
        })
}

fn control_file(dir: &OwnedFd, control: &str, flags: OFlags) -> Option<File> {
    let fd = open_exact(dir, control, flags | OFlags::NONBLOCK)?;
    let directory = fstat(dir).ok()?;
    let stat = fstat(&fd).ok()?;
    (FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
        && directory.st_dev == stat.st_dev
        && cgroup2(&fd))
    .then(|| File::from(fd))
}

fn control_bytes(dir: &OwnedFd, control: &str, limit: usize) -> Option<Vec<u8>> {
    let file = control_file(dir, control, OFlags::RDONLY)?;
    let mut bytes = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= limit).then_some(bytes)
}

fn control_text(dir: &OwnedFd, control: &str) -> Option<String> {
    let bytes = control_bytes(dir, control, MAX_CONTROL_BYTES)?;
    if !bytes
        .iter()
        .all(|b| matches!(b, b'\n' | b' ' | b'\t') || b.is_ascii_graphic())
    {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn read_counters(
    mut read: impl FnMut(&'static str) -> Option<Vec<u8>>,
) -> Result<CgroupCounters, CanaryLeafError> {
    use CanaryLeafError::ObservationsUnavailable as Unavailable;
    let cpu = read("cpu.stat").ok_or(Unavailable)?;
    let pids = read("pids.current").ok_or(Unavailable)?;
    let memory = read("memory.current").ok_or(Unavailable)?;
    let events = read("cgroup.events").ok_or(Unavailable)?;
    CgroupCounters::parse(&cpu, &pids, &memory, &events).map_err(|_| Unavailable)
}

fn consistent_empty_sample(
    before: CgroupCounters,
    after: CgroupCounters,
    memory_limit: u64,
) -> Result<EmptyLeafObservation, CanaryLeafError> {
    for sample in [before, after] {
        if sample.populated() || sample.processes_current() != 0 {
            return Err(CanaryLeafError::LeafNotEmpty);
        }
    }
    if before != after || after.memory_current_bytes() > memory_limit {
        return Err(CanaryLeafError::ObservationsUnavailable);
    }
    Ok(EmptyLeafObservation { counters: after })
}

fn decimal_line(value: &str) -> Option<u64> {
    let digits = value.strip_suffix('\n')?;
    decimal(digits)
}

fn decimal(digits: &str) -> Option<u64> {
    if digits.is_empty() || !digits.as_bytes().iter().all(u8::is_ascii_digit) {
        return None;
    }
    digits.parse().ok()
}

fn population(events: &str) -> Option<bool> {
    let mut populated = None;
    for line in events.strip_suffix('\n')?.split('\n') {
        let (name, value) = line.split_once(' ')?;
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        let value = decimal(value)?;
        if name == "populated" {
            if populated.is_some() {
                return None;
            }
            populated = match value {
                0 => Some(false),
                1 => Some(true),
                _ => return None,
            };
        }
    }
    populated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canary_leaf_boundaries_and_generated_name() {
        assert_eq!(validated_limits(4096, 1), Ok([4096, 1]));
        assert_eq!(
            validated_limits(MAX_MEMORY_BYTES, MAX_PIDS),
            Ok([MAX_MEMORY_BYTES, 16])
        );
        for (bytes, pids) in [(4095, 1), (MAX_MEMORY_BYTES + 1, 1), (4096, 0), (4096, 17)] {
            assert_eq!(
                validated_limits(bytes, pids),
                Err(CanaryLeafError::InvalidLimits)
            );
        }
        let name = generated_name(uuid::Uuid::from_u128(23));
        assert_eq!(name, "t3-acp-canary-00000000000000000000000000000017");
    }

    fn counter_sample(cpu: u64, pids: u64, memory: u64, populated: bool) -> CgroupCounters {
        read_counters(|name| {
            Some(
                match name {
                    "cpu.stat" => format!("usage_usec {cpu}\nuser_usec 0\nsystem_usec 0\n"),
                    "pids.current" => format!("{pids}\n"),
                    "memory.current" => format!("{memory}\n"),
                    "cgroup.events" => format!("populated {}\nfrozen 0\n", u8::from(populated)),
                    _ => return None,
                }
                .into_bytes(),
            )
        })
        .unwrap()
    }

    #[test]
    fn canary_leaf_observes_only_consistent_empty_bounded_counters() {
        use CanaryLeafError as E;
        let empty = counter_sample(12, 0, 128, false);
        assert_eq!(
            consistent_empty_sample(empty, empty, 4096)
                .unwrap()
                .counters(),
            empty
        );
        for nonempty in [
            counter_sample(12, 1, 128, false),
            counter_sample(12, 0, 128, true),
        ] {
            assert_eq!(
                consistent_empty_sample(empty, nonempty, 4096),
                Err(E::LeafNotEmpty)
            );
            assert_eq!(
                consistent_empty_sample(nonempty, empty, 4096),
                Err(E::LeafNotEmpty)
            );
        }
        for changed in [
            counter_sample(11, 0, 128, false),
            counter_sample(13, 0, 128, false),
            counter_sample(12, 0, 129, false),
        ] {
            assert_eq!(
                consistent_empty_sample(empty, changed, 4096),
                Err(E::ObservationsUnavailable)
            );
        }
        assert_eq!(
            consistent_empty_sample(empty, empty, 127),
            Err(E::ObservationsUnavailable)
        );
    }

    #[test]
    fn canary_leaf_rejects_missing_or_malformed_accounting_inputs() {
        use CanaryLeafError::ObservationsUnavailable;
        for broken in [
            "cpu.stat",
            "pids.current",
            "memory.current",
            "cgroup.events",
        ] {
            let good = |name| match name {
                "cpu.stat" => Some(b"usage_usec 12\n".to_vec()),
                "pids.current" | "memory.current" => Some(b"0\n".to_vec()),
                "cgroup.events" => Some(b"populated 0\n".to_vec()),
                _ => None,
            };
            assert!(read_counters(good).is_ok());
            assert_eq!(
                read_counters(|name| if name == broken { None } else { good(name) }),
                Err(ObservationsUnavailable)
            );
            assert_eq!(
                read_counters(|name| if name == broken {
                    Some(b"not valid".to_vec())
                } else {
                    good(name)
                }),
                Err(ObservationsUnavailable)
            );
            assert_eq!(
                read_counters(|name| if name == broken {
                    Some(vec![b' '; MAX_COUNTER_BYTES + 1])
                } else {
                    good(name)
                }),
                Err(ObservationsUnavailable)
            );
        }
    }

    #[test]
    fn canary_leaf_requires_unambiguous_population_and_finite_exact_limits() {
        assert_eq!(population("populated 0\nfrozen 0\n"), Some(false));
        assert_eq!(population("frozen 0\npopulated 1\n"), Some(true));
        for value in [
            "populated 2\n",
            "populated 0\npopulated 1\n",
            "frozen 0\n",
            "populated 0",
            "populated 0 1\n",
        ] {
            assert_eq!(population(value), None);
        }
        assert_eq!(decimal_line("4096\n"), Some(4096));
        for value in [
            "max\n",
            "4096",
            "4096 4\n",
            "-1\n",
            "18446744073709551616\n",
        ] {
            assert_eq!(decimal_line(value), None);
        }
    }
}
