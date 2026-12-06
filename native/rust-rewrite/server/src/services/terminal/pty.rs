//! A pseudo-terminal with a shell as its session leader, built on rustix.
//!
//! The shell runs in its own session, so its process group and every job it
//! starts can be signalled without touching anything this server did not spawn.

use std::{ffi::OsString, io, os::fd::OwnedFd, path::Path, process::Stdio, sync::Arc};

use rustix::{
    fs::{Mode, OFlags},
    io::{Errno, FdFlags},
    process::{Pid, Signal},
    pty::OpenptFlags,
    termios::Winsize,
};
use tokio::{io::unix::AsyncFd, process::Child};

pub struct Pty {
    master: AsyncFd<OwnedFd>,
}

pub struct Spawned {
    pub pty: Arc<Pty>,
    pub child: Child,
    pub pid: u32,
}

fn winsize(cols: u16, rows: u16) -> Winsize {
    Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

/// Spawns `program` on a new PTY sized `cols` x `rows`, as its controlling terminal.
pub fn spawn(
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &[(String, String)],
    cols: u16,
    rows: u16,
) -> io::Result<Spawned> {
    let master = rustix::pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    rustix::io::fcntl_setfd(&master, FdFlags::CLOEXEC)?;
    rustix::pty::grantpt(&master)?;
    rustix::pty::unlockpt(&master)?;
    let name = rustix::pty::ptsname(&master, Vec::new())?;
    let slave = rustix::fs::open(
        name.as_c_str(),
        OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    rustix::termios::tcsetwinsize(&master, winsize(cols, rows))?;
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    {
        // node-pty reads input as UTF-8 so a line editor erases whole characters.
        let mut termios = rustix::termios::tcgetattr(&slave)?;
        termios.input_modes |= rustix::termios::InputModes::IUTF8;
        rustix::termios::tcsetattr(&slave, rustix::termios::OptionalActions::Now, &termios)?;
    }

    let controlling = slave.try_clone()?;
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(
            env.iter()
                .map(|(key, value)| (OsString::from(key), OsString::from(value))),
        )
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave))
        .kill_on_drop(false);
    // SAFETY: the hook runs in the forked child before exec and calls only setsid and
    // ioctl, which are async-signal-safe and allocate nothing.
    unsafe {
        command.pre_exec(move || {
            rustix::process::setsid()?;
            rustix::process::ioctl_tiocsctty(&controlling)?;
            Ok(())
        });
    }
    let child = command.spawn()?;
    // Dropping the command closes this process's copies of the slave, so a read
    // reports the end once the shell and its jobs have all closed it.
    drop(command);
    let pid = child
        .id()
        .ok_or_else(|| io::Error::other("the shell exited before it had a pid"))?;

    let flags = rustix::fs::fcntl_getfl(&master)?;
    rustix::fs::fcntl_setfl(&master, flags | OFlags::NONBLOCK)?;
    // SAFETY: an `OwnedFd` stays open and names the same descriptor until it drops.
    let master = unsafe { AsyncFd::register(master) }.map_err(|error| error.into_parts().1)?;
    Ok(Spawned {
        pty: Arc::new(Pty { master }),
        child,
        pid,
    })
}

impl Pty {
    /// Reads output; `Ok(0)` once every holder of the slave has closed it.
    pub async fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut ready = self.master.readable().await?;
            match ready
                .try_io(|fd| rustix::io::read(fd.get_ref(), &mut *buffer).map_err(io::Error::from))
            {
                // Linux reports a hung-up slave as EIO rather than end of file.
                Ok(Err(error)) if error.raw_os_error() == Some(Errno::IO.raw_os_error()) => {
                    return Ok(0);
                }
                Ok(result) => return result,
                Err(_would_block) => continue,
            }
        }
    }

    pub async fn write_all(&self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let mut ready = self.master.writable().await?;
            match ready.try_io(|fd| rustix::io::write(fd.get_ref(), bytes).map_err(io::Error::from))
            {
                Ok(Ok(written)) => bytes = &bytes[written..],
                Ok(Err(error)) => return Err(error),
                Err(_would_block) => continue,
            }
        }
        Ok(())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        rustix::termios::tcsetwinsize(self.master.get_ref(), winsize(cols, rows))?;
        Ok(())
    }

    /// The process group the terminal's foreground job runs in.
    pub fn foreground_group(&self) -> Option<i32> {
        rustix::termios::tcgetpgrp(self.master.get_ref())
            .ok()
            .map(Pid::as_raw_pid)
    }
}

/// The process groups of the session `shell_pid` leads: the shell's own, the
/// terminal's foreground job, and on Linux every job the shell started.
pub fn session_groups(shell_pid: u32, pty: Option<&Pty>) -> Vec<i32> {
    let Ok(leader) = i32::try_from(shell_pid) else {
        return Vec::new();
    };
    let mut groups = vec![leader];
    groups.extend(pty.and_then(Pty::foreground_group));
    #[cfg(target_os = "linux")]
    groups.extend(linux_session_groups(leader));
    let own = rustix::process::getpgrp().as_raw_pid();
    groups.retain(|group| *group > 1 && *group != own);
    groups.sort_unstable();
    groups.dedup();
    groups
}

#[cfg(target_os = "linux")]
fn linux_session_groups(session: i32) -> Vec<i32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .bytes()
                .all(|byte| byte.is_ascii_digit())
        })
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("stat")).ok())
        .filter_map(|stat| {
            // Fields after the parenthesized command: state ppid pgrp session ...
            let fields: Vec<&str> = stat.get(stat.rfind(')')? + 2..)?.split(' ').collect();
            let group = fields.get(2)?.parse::<i32>().ok()?;
            let owner = fields.get(3)?.parse::<i32>().ok()?;
            (owner == session).then_some(group)
        })
        .collect()
}

/// The running foreground command's name, for the terminal's label.
pub fn command_name(group: i32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let name = std::fs::read_to_string(format!("/proc/{group}/comm")).ok()?;
        let name = name.trim();
        (!name.is_empty()).then(|| name.to_owned())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = group;
        None
    }
}

pub fn signal_groups(groups: &[i32], signal: Signal) {
    for group in groups {
        if let Some(pid) = Pid::from_raw(*group) {
            let _ = rustix::process::kill_process_group(pid, signal);
        }
    }
}

pub fn any_group_alive(groups: &[i32]) -> bool {
    groups.iter().any(|group| {
        Pid::from_raw(*group)
            .is_some_and(|pid| rustix::process::test_kill_process_group(pid).is_ok())
    })
}

/// Decodes PTY output as UTF-8 across reads, as node-pty's string decoder does.
#[derive(Default)]
pub struct Utf8Stream {
    carry: Vec<u8>,
}

impl Utf8Stream {
    pub fn push(&mut self, bytes: &[u8]) -> String {
        self.carry.extend_from_slice(bytes);
        let mut out = String::new();
        let mut rest: &[u8] = &self.carry;
        loop {
            match std::str::from_utf8(rest) {
                Ok(text) => {
                    out.push_str(text);
                    rest = &[];
                    break;
                }
                Err(error) => {
                    let (valid, after) = rest.split_at(error.valid_up_to());
                    out.push_str(std::str::from_utf8(valid).unwrap_or_default());
                    match error.error_len() {
                        Some(length) => {
                            out.push('\u{fffd}');
                            rest = &after[length..];
                        }
                        None => {
                            rest = after;
                            break;
                        }
                    }
                }
            }
        }
        self.carry = rest.to_vec();
        out
    }

    pub fn finish(&mut self) -> String {
        if self.carry.is_empty() {
            return String::new();
        }
        self.carry.clear();
        "\u{fffd}".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::Utf8Stream;

    #[test]
    fn utf8_stream_joins_split_characters() {
        let mut stream = Utf8Stream::default();
        let bytes = "aé".as_bytes();
        assert_eq!(stream.push(&bytes[..2]), "a");
        assert_eq!(stream.push(&bytes[2..]), "é");
        assert_eq!(stream.push(&[0xff, b'b']), "\u{fffd}b");
        assert_eq!(stream.push(&[0xe2]), "");
        assert_eq!(stream.finish(), "\u{fffd}");
    }
}
