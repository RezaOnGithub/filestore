//! Running an external program for an extractor (DESIGN.md §4.2, "External
//! programs"). The program receives the open handle of the file being read
//! as descriptor 3 and never its path: a path may denote another object by
//! now, while `/dev/fd/3` reaches the inode that was read, with an offset
//! of its own. It runs in its own process group with no sandbox, and the
//! whole group is killed at the deadline, and also when the program exits,
//! so that nothing it started in the background outlives it. The program
//! itself is killed if the thread that started it dies, so that a crashed
//! or killed scanner leaves no program running without a deadline. Its
//! working directory is `/`, so
//! a program that writes a file where it runs, as `pdftoppm` does when
//! given an output prefix, cannot write into the scanned tree even if
//! Filestore was started there (AGENTS.md invariant 10).
//!
//! Synchronous, like the rest of the crate: one `poll` loop drains standard
//! output and standard error, so a program that writes more than a pipe
//! holds cannot stall, and no thread is needed.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// How much of standard error is kept for a diagnostic.
const STDERR_TAIL: usize = 2048;

#[derive(Debug)]
pub struct Finished {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    /// The end of what the program wrote to standard error.
    pub stderr: String,
}

impl Finished {
    /// A one-line description of an unsuccessful exit.
    pub fn failure(&self) -> String {
        let how = match (self.status.code(), self.status.signal()) {
            (Some(c), _) => format!("exit status {c}"),
            (None, Some(s)) => format!("signal {s}"),
            _ => "unknown status".into(),
        };
        let detail = self.stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        if detail.is_empty() { how } else { format!("{how}: {detail}") }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ToolError {
    /// The program does not exist.
    Missing,
    /// It was still running at the deadline and was killed.
    Timeout,
    /// It could not be started, or it wrote more than allowed.
    Failed(String),
}

/// Run `cmd` to completion or until `deadline`, with `file`, if any, as its
/// descriptor 3 and no standard input. Standard output is collected up to
/// `max_output` bytes; beyond that the program is killed.
pub fn run(mut cmd: Command, file: Option<&File>, deadline: Instant, max_output: usize) -> Result<Finished, ToolError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .current_dir("/");
    let parent = std::process::id() as libc::pid_t;
    let fd = file.map(|f| f.as_raw_fd());
    // SAFETY: prctl, getppid, dup2, and fcntl are async-signal-safe, and
    // this closure runs in the child between fork and exec, allocating
    // nothing and touching nothing else.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) < 0 {
                return Err(io::Error::last_os_error());
            }
            // The parent may have died before that took effect.
            if libc::getppid() != parent {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            if let Some(fd) = fd {
                // dup2 onto itself would keep FD_CLOEXEC; clear it instead.
                let r = if fd == 3 { libc::fcntl(3, libc::F_SETFD, 0) } else { libc::dup2(fd, 3) };
                if r < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(ToolError::Missing),
        Err(e) => return Err(ToolError::Failed(format!("cannot start it: {e}"))),
    };
    let collected = collect(&mut child, deadline, max_output);
    if collected.is_err() {
        kill_group(&mut child);
    }
    let (stdout, stderr) = collected?;
    // Both pipes are closed; the program normally exits at once.
    loop {
        match exited(&child) {
            Ok(true) => break,
            Ok(false) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            Ok(false) => {
                kill_group(&mut child);
                return Err(ToolError::Timeout);
            }
            Err(e) => {
                kill_group(&mut child);
                return Err(ToolError::Failed(format!("waiting for it failed: {e}")));
            }
        }
    }
    // What it left running in its group goes with it. The program is not
    // reaped yet, so its process group ID cannot have been reused.
    signal_group(&child, libc::SIGKILL);
    let status = child.wait().map_err(|e| ToolError::Failed(format!("waiting for it failed: {e}")))?;
    let tail = &stderr[stderr.len().saturating_sub(STDERR_TAIL)..];
    Ok(Finished {
        status,
        stdout,
        stderr: String::from_utf8_lossy(tail).into_owned(),
    })
}

/// One of the program's output pipes, and what came through it.
struct Pipe {
    /// `None` once closed.
    reader: Option<Box<dyn Read>>,
    fd: RawFd,
    data: Vec<u8>,
}

impl Pipe {
    fn new<R: Read + AsRawFd + 'static>(r: Option<R>) -> Pipe {
        Pipe {
            fd: r.as_ref().map_or(-1, |r| r.as_raw_fd()),
            reader: r.map(|r| Box::new(r) as Box<dyn Read>),
            data: Vec::new(),
        }
    }
}

/// Read standard output and standard error until both are closed.
fn collect(child: &mut Child, deadline: Instant, max_output: usize) -> Result<(Vec<u8>, Vec<u8>), ToolError> {
    let mut pipes = [Pipe::new(child.stdout.take()), Pipe::new(child.stderr.take())];
    let mut buf = vec![0u8; 64 * 1024];
    while pipes.iter().any(|p| p.reader.is_some()) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ToolError::Timeout);
        }
        let mut fds: Vec<libc::pollfd> = pipes
            .iter()
            .map(|p| libc::pollfd {
                fd: if p.reader.is_some() { p.fd } else { -1 },
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        let timeout = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
        // SAFETY: `fds` is a valid array of `fds.len()` pollfd structures.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(ToolError::Failed(format!("waiting for its output failed: {e}")));
        }
        for (p, fd) in pipes.iter_mut().zip(&fds) {
            if fd.revents == 0 {
                continue;
            }
            let Some(r) = p.reader.as_mut() else { continue };
            match r.read(&mut buf) {
                Ok(0) => p.reader = None,
                Ok(n) => p.data.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(ToolError::Failed(format!("reading its output failed: {e}"))),
            }
        }
        if pipes[0].data.len() > max_output {
            return Err(ToolError::Failed(format!("it wrote more than {max_output} bytes")));
        }
        // Keep only the tail of standard error.
        let err = &mut pipes[1].data;
        if err.len() > 4 * STDERR_TAIL {
            err.drain(..err.len() - STDERR_TAIL);
        }
    }
    let [out, err] = pipes;
    Ok((out.data, err.data))
}

/// Whether the program has exited, without reaping it: until it is reaped
/// its process ID, which is also its group's ID, stays taken.
fn exited(child: &Child) -> io::Result<bool> {
    // SAFETY: waitid fills the zeroed siginfo_t it is given; with WNOHANG
    // and no exited child, si_pid stays 0.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        if libc::waitid(libc::P_PID, child.id() as libc::id_t, &mut info, flags) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info.si_pid() != 0)
    }
}

fn signal_group(child: &Child, signal: libc::c_int) {
    // SAFETY: plain system call; the child leads its own process group.
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), signal);
    }
}

/// Kill the program's process group, which also ends programs it started,
/// and reap the program.
fn kill_group(child: &mut Child) {
    signal_group(child, libc::SIGKILL);
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut c = Command::new("sh");
        c.args(["-c", script]);
        c
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }

    #[test]
    fn the_program_reads_the_file_as_descriptor_3() {
        let tmp = crate::test_tmp();
        let path = tmp.path().join("f");
        std::fs::write(&path, b"content").unwrap();
        let file = File::open(&path).unwrap();
        // Read through descriptor 3 itself, and by reopening it.
        let r = run(sh("cat <&3; cat /dev/fd/3"), Some(&file), soon(), 1024).unwrap();
        assert!(r.status.success(), "{r:?}");
        assert_eq!(r.stdout, b"contentcontent");
        // Without a file, descriptor 3 is not open in the program.
        let r = run(sh("cat <&3"), None, soon(), 1024).unwrap();
        assert!(!r.status.success());
    }

    #[test]
    fn output_larger_than_a_pipe_is_collected_and_capped() {
        let r = run(sh("head -c 300000 /dev/zero; echo done >&2"), None, soon(), 1 << 20).unwrap();
        assert_eq!(r.stdout.len(), 300_000);
        assert_eq!(r.stderr.trim(), "done");
        let r = run(sh("head -c 300000 /dev/zero"), None, soon(), 1000);
        assert!(matches!(r, Err(ToolError::Failed(m)) if m.contains("more than 1000 bytes")));
    }

    #[test]
    fn a_failure_reports_its_status_and_the_end_of_stderr() {
        let r = run(sh("echo first >&2; echo 'last words' >&2; exit 3"), None, soon(), 1024).unwrap();
        assert_eq!(r.status.code(), Some(3));
        assert_eq!(r.failure(), "exit status 3: last words");
    }

    #[test]
    fn the_program_runs_in_the_root_directory() {
        let r = run(sh("pwd"), None, soon(), 1024).unwrap();
        assert_eq!(r.stdout, b"/\n");
    }

    #[test]
    fn a_missing_program_is_reported_as_missing() {
        let r = run(Command::new("/nonexistent/filestore-tool"), None, soon(), 1024);
        assert_eq!(r.unwrap_err(), ToolError::Missing);
    }

    /// Whether process `pid` has ended: gone, or a zombie waiting to be
    /// reaped by whoever adopted it. Waits up to two seconds for it.
    fn ends(pid: u32) -> bool {
        let dead = || match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => true,
            Ok(stat) => stat.rsplit_once(") ").is_some_and(|(_, rest)| rest.starts_with('Z')),
        };
        (0..200).any(|_| {
            dead() || {
                std::thread::sleep(Duration::from_millis(10));
                false
            }
        })
    }

    fn pid_in(file: &std::path::Path) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(pid) = std::fs::read_to_string(file).ok().and_then(|s| s.trim().parse().ok()) {
                return pid;
            }
            assert!(Instant::now() < deadline, "no process ID in {}", file.display());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn what_the_program_leaves_running_ends_with_it() {
        let tmp = crate::test_tmp();
        let pidfile = tmp.path().join("pid");
        let script = format!("sleep 30 > /dev/null 2>&1 & echo $! > {}; echo ok", pidfile.display());
        let r = run(sh(&script), None, soon(), 1024).unwrap();
        assert_eq!(r.stdout, b"ok\n");
        let pid = pid_in(&pidfile);
        assert!(ends(pid), "the background child {pid} outlived the program");
    }

    /// Not a test of its own: `a_program_dies_with_the_process_that_ran_it`
    /// runs it in a separate process, which it then kills.
    #[test]
    #[ignore = "a helper process for a_program_dies_with_the_process_that_ran_it"]
    fn helper_runs_a_long_program() {
        let Some(pidfile) = std::env::var_os("FILESTORE_TOOL_HELPER_PIDFILE") else {
            return;
        };
        let script = format!("echo $$ > '{}'; exec sleep 30", std::path::Path::new(&pidfile).display());
        let _ = run(sh(&script), None, Instant::now() + Duration::from_secs(60), 1024);
    }

    #[test]
    fn a_program_dies_with_the_process_that_ran_it() {
        let tmp = crate::test_tmp();
        let pidfile = tmp.path().join("pid");
        let mut helper = Command::new(std::env::current_exe().unwrap())
            .args(["tool::tests::helper_runs_a_long_program", "--exact", "--ignored"])
            .env("FILESTORE_TOOL_HELPER_PIDFILE", &pidfile)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = pid_in(&pidfile);
        // SIGKILL: the helper cannot clean up after itself.
        helper.kill().unwrap();
        helper.wait().unwrap();
        assert!(ends(pid), "the program {pid} outlived the process that ran it");
    }

    #[test]
    fn the_deadline_kills_the_program_and_what_it_started() {
        let tmp = crate::test_tmp();
        let pidfile = tmp.path().join("pid");
        let script = format!("sleep 30 & echo $! > {}; wait", pidfile.display());
        let started = Instant::now();
        let r = run(sh(&script), None, Instant::now() + Duration::from_millis(300), 1024);
        assert_eq!(r.unwrap_err(), ToolError::Timeout);
        assert!(started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
        let pid = pid_in(&pidfile);
        assert!(ends(pid), "the program's child {pid} survived the deadline");
    }
}
