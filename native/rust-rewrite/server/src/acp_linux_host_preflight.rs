//! Passive Linux prerequisites for a future generated ACP supervisor.
//!
//! This diagnostic cannot prove delegation, write limits, start a process,
//! or create launch evidence. It examines only this process and its own
//! cgroup under the standard cgroup-v2 mount; it never reports host paths.

use std::{fs::File, io, io::Read};

use rustix::fd::OwnedFd;
use rustix::fs::{
    Access, AtFlags, CWD, FileType, Mode, OFlags, ResolveFlags, accessat, fstat, fstatfs, openat2,
};

const CGROUP_MOUNT: &str = "/sys/fs/cgroup";
const MAX_MEMBERSHIP_BYTES: usize = 16 * 1024;
const MAX_MOUNTINFO_BYTES: usize = 1024 * 1024;
const MAX_CONTROL_BYTES: usize = 4096;
const REQUIRED_CONTROLLERS: [&str; 3] = ["cpu", "memory", "pids"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinuxHostPreflight {
    /// Preliminary metadata and access checks were positive. Only an
    /// independently verified canary can show delegation and enforcement.
    CandidateOnly,
    Unsupported(PreflightBlocker),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreflightBlocker {
    ProcessMetadataUnavailable,
    ProcessMetadataUnsupported,
    UnifiedMembershipMissing,
    StandardMountMissing,
    StandardMountReadOnly,
    MembershipOutsideMount,
    MembershipAtMountRoot,
    CgroupDirectoryUnavailable,
    ControlUnavailable,
    RequiredControllersMissing,
}

struct Mount<'a> {
    root: &'a str,
    writable: bool,
}

/// Read the fixed Linux kernel records and check existing control files
/// without opening anything for writing. This returns no path or evidence.
pub fn inspect_current_host() -> LinuxHostPreflight {
    match inspect() {
        Ok(()) => LinuxHostPreflight::CandidateOnly,
        Err(blocker) => LinuxHostPreflight::Unsupported(blocker),
    }
}

fn inspect() -> Result<(), PreflightBlocker> {
    use PreflightBlocker as B;

    let membership = read_proc("/proc/self/cgroup", MAX_MEMBERSHIP_BYTES)?;
    let mountinfo = read_proc("/proc/self/mountinfo", MAX_MOUNTINFO_BYTES)?;
    let relative = relative_group(&membership, &mountinfo)?;
    let mount = openat2(
        CWD,
        CGROUP_MOUNT,
        OFlags::PATH | OFlags::CLOEXEC | OFlags::DIRECTORY,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    )
    .map_err(|_| B::CgroupDirectoryUnavailable)?;
    let group = open_beneath(&mount, relative, OFlags::PATH | OFlags::DIRECTORY)
        .map_err(|_| B::CgroupDirectoryUnavailable)?;
    if !is_cgroup2(&mount) || !is_cgroup2(&group) {
        return Err(B::CgroupDirectoryUnavailable);
    }
    check_access(&group, Access::WRITE_OK | Access::EXEC_OK)
        .map_err(|_| B::CgroupDirectoryUnavailable)?;

    let counters = open_beneath(&group, "cgroup.controllers", OFlags::RDONLY)
        .map_err(|_| B::ControlUnavailable)?;
    let advertised =
        read_bounded(File::from(counters), MAX_CONTROL_BYTES).map_err(|_| B::ControlUnavailable)?;
    check_controllers(&advertised)?;
    for (name, mode) in [
        ("cgroup.subtree_control", Access::READ_OK | Access::WRITE_OK),
        ("cgroup.procs", Access::READ_OK | Access::WRITE_OK),
        ("cgroup.kill", Access::WRITE_OK),
        ("cgroup.events", Access::READ_OK),
        ("cpu.stat", Access::READ_OK),
        ("pids.current", Access::READ_OK),
        ("memory.current", Access::READ_OK),
    ] {
        // A path-only descriptor does not read file contents or exercise the
        // write operation. The no-cross-device rule rejects nested mounts.
        let file = open_beneath(&group, name, OFlags::PATH).map_err(|_| B::ControlUnavailable)?;
        if !fstat(&file)
            .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile)
        {
            return Err(B::ControlUnavailable);
        }
        check_access(&file, mode).map_err(|_| B::ControlUnavailable)?;
    }
    Ok(())
}

fn open_beneath(dir: &OwnedFd, path: &str, flags: OFlags) -> rustix::io::Result<OwnedFd> {
    openat2(
        dir,
        path,
        flags | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH
            | ResolveFlags::NO_XDEV
            | ResolveFlags::NO_SYMLINKS
            | ResolveFlags::NO_MAGICLINKS,
    )
}

fn check_access(descriptor: &OwnedFd, access: Access) -> rustix::io::Result<()> {
    accessat(
        descriptor,
        "",
        access,
        AtFlags::EMPTY_PATH | AtFlags::EACCESS,
    )
}

fn is_cgroup2(descriptor: &OwnedFd) -> bool {
    fstatfs(descriptor).is_ok_and(|stat| stat.f_type == 0x6367_7270)
}

fn read_proc(path: &str, max: usize) -> Result<Vec<u8>, PreflightBlocker> {
    let unavailable = PreflightBlocker::ProcessMetadataUnavailable;
    let file = File::open(path).map_err(|_| unavailable)?;
    if !fstatfs(&file).is_ok_and(|stat| stat.f_type == 0x9fa0) {
        return Err(unavailable);
    }
    read_bounded(file, max).map_err(|_| unavailable)
}

fn read_bounded(file: File, max: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take((max + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(io::Error::other("Linux capability metadata exceeds budget"));
    }
    Ok(bytes)
}

fn relative_group<'a>(membership: &'a [u8], mounts: &[u8]) -> Result<&'a str, PreflightBlocker> {
    use PreflightBlocker as B;

    let group = unified_membership(membership)?;
    let mount = standard_mount(mounts)?;
    if !mount.writable {
        return Err(B::StandardMountReadOnly);
    }
    if mount.root == group {
        return Err(B::MembershipAtMountRoot);
    }
    if mount.root == "/" {
        return Ok(&group[1..]);
    }
    group
        .strip_prefix(mount.root)
        .and_then(|suffix| suffix.strip_prefix('/'))
        .ok_or(B::MembershipOutsideMount)
}

fn unified_membership(bytes: &[u8]) -> Result<&str, PreflightBlocker> {
    use PreflightBlocker as B;

    let mut unified = None;
    for line in metadata_text(bytes, MAX_MEMBERSHIP_BYTES)?.lines() {
        let (id, fields) = line.split_once(':').ok_or(B::ProcessMetadataUnsupported)?;
        let (controllers, path) = fields
            .split_once(':')
            .ok_or(B::ProcessMetadataUnsupported)?;
        if !id.bytes().all(|byte| byte.is_ascii_digit()) || id.is_empty() {
            return Err(B::ProcessMetadataUnsupported);
        }
        if id == "0"
            && (!controllers.is_empty() || !valid_absolute(path) || unified.replace(path).is_some())
        {
            return Err(B::ProcessMetadataUnsupported);
        }
    }
    unified.ok_or(B::UnifiedMembershipMissing)
}

fn standard_mount(bytes: &[u8]) -> Result<Mount<'_>, PreflightBlocker> {
    use PreflightBlocker as B;

    let mut found = None;
    for line in metadata_text(bytes, MAX_MOUNTINFO_BYTES)?.lines() {
        let mut fields = line.split_ascii_whitespace();
        let Some(root) = fields.nth(3) else {
            return Err(B::ProcessMetadataUnsupported);
        };
        let mountpoint = fields.next().ok_or(B::ProcessMetadataUnsupported)?;
        if mountpoint != CGROUP_MOUNT {
            continue;
        }
        if found.is_some() || !valid_absolute(root) {
            return Err(B::ProcessMetadataUnsupported);
        }
        let options = fields.next().ok_or(B::ProcessMetadataUnsupported)?;
        let separator = fields.by_ref().any(|field| field == "-");
        if !separator {
            return Err(B::ProcessMetadataUnsupported);
        }
        let fstype = fields.next().ok_or(B::ProcessMetadataUnsupported)?;
        let _source = fields.next().ok_or(B::ProcessMetadataUnsupported)?;
        let super_options = fields.next().ok_or(B::ProcessMetadataUnsupported)?;
        if fstype != "cgroup2" || fields.next().is_some() {
            return Err(B::ProcessMetadataUnsupported);
        }
        found = Some(Mount {
            root,
            writable: writable_options(options) && writable_options(super_options),
        });
    }
    found.ok_or(B::StandardMountMissing)
}

fn metadata_text(bytes: &[u8], limit: usize) -> Result<&str, PreflightBlocker> {
    let error = PreflightBlocker::ProcessMetadataUnsupported;
    if bytes.len() > limit || bytes.contains(&0) {
        return Err(error);
    }
    std::str::from_utf8(bytes).map_err(|_| error)
}

fn writable_options(options: &str) -> bool {
    options.split(',').any(|flag| flag == "rw") && !options.split(',').any(|flag| flag == "ro")
}

// Fail closed on escaped, non-ASCII, or ambiguous cgroup names. Do not
// normalize traversal components or follow a nonstandard mount alias.
fn valid_absolute(path: &str) -> bool {
    path == "/"
        || path.strip_prefix('/').is_some_and(|relative| {
            relative.split('/').all(|component| {
                !matches!(component, "" | "." | "..")
                    && component
                        .bytes()
                        .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b':' | b'\\'))
            })
        })
}

fn check_controllers(bytes: &[u8]) -> Result<(), PreflightBlocker> {
    use PreflightBlocker as B;

    let advertised = metadata_text(bytes, MAX_CONTROL_BYTES).map_err(|_| B::ControlUnavailable)?;
    if advertised
        .bytes()
        .any(|byte| !(byte.is_ascii_alphanumeric() || byte == b'_' || byte.is_ascii_whitespace()))
    {
        return Err(B::ControlUnavailable);
    }
    if REQUIRED_CONTROLLERS.into_iter().all(|required| {
        advertised
            .split_ascii_whitespace()
            .filter(|&word| word == required)
            .count()
            == 1
    }) {
        Ok(())
    } else {
        Err(B::RequiredControllersMissing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PreflightBlocker as B;

    const STANDARD: &[u8] =
        b"32 25 0:21 / /sys/fs/cgroup rw,nosuid,nodev shared:4 - cgroup2 cgroup rw\n";

    #[test]
    fn resolves_only_path_within_standard_mount() {
        assert_eq!(
            relative_group(b"0::/service.scope\n", STANDARD),
            Ok("service.scope")
        );
        let subgroup = b"32 25 0:21 /parent /sys/fs/cgroup rw - cgroup2 cgroup rw\n";
        assert_eq!(relative_group(b"0::/parent/unit\n", subgroup), Ok("unit"));
        assert_eq!(
            relative_group(b"0::/parent2/unit\n", subgroup),
            Err(B::MembershipOutsideMount)
        );
        assert_eq!(
            relative_group(b"0::/parent\n", subgroup),
            Err(B::MembershipAtMountRoot)
        );
    }

    #[test]
    fn rejects_mount_ambiguity_absence_and_both_readonly_fields() {
        assert_eq!(
            relative_group(b"0::/unit\n", b""),
            Err(B::StandardMountMissing)
        );
        let duplicate = [STANDARD, STANDARD].concat();
        assert_eq!(
            relative_group(b"0::/unit\n", &duplicate),
            Err(B::ProcessMetadataUnsupported)
        );
        for mount in [
            b"32 25 0:21 / /sys/fs/cgroup ro - cgroup2 cgroup rw\n",
            b"32 25 0:21 / /sys/fs/cgroup rw - cgroup2 cgroup ro\n",
        ] {
            assert_eq!(
                relative_group(b"0::/unit\n", mount),
                Err(B::StandardMountReadOnly)
            );
        }
    }

    #[test]
    fn rejects_incomplete_traversing_or_ambiguous_membership() {
        for membership in [
            b"0::/../outside\n".as_slice(),
            b"0::/unit\n0::/second\n",
            b"0::/parent//unit\n",
            b"0::/ordinary\\040odd\n",
            b"0:unexpected:/unit\n",
        ] {
            assert_eq!(
                relative_group(membership, STANDARD),
                Err(B::ProcessMetadataUnsupported)
            );
        }
        assert_eq!(
            relative_group(b"1:cpu:/unit\n", STANDARD),
            Err(B::UnifiedMembershipMissing)
        );
        assert_eq!(
            relative_group(&vec![b' '; MAX_MEMBERSHIP_BYTES + 1], STANDARD),
            Err(B::ProcessMetadataUnsupported)
        );
    }

    #[test]
    fn requires_all_controller_tokens_without_substrings_or_duplicates() {
        assert_eq!(check_controllers(b"pids cpuset cpu memory io\n"), Ok(()));
        assert_eq!(
            check_controllers(b"pids cpuset memory\n"),
            Err(B::RequiredControllersMissing)
        );
        assert_eq!(
            check_controllers(b"pids cpu cpu memory\n"),
            Err(B::RequiredControllersMissing)
        );
        assert_eq!(
            check_controllers(b"pids cpu memory\0"),
            Err(B::ControlUnavailable)
        );
    }
}
