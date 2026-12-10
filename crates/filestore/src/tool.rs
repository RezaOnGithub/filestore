//! Running an external program for an extractor (DESIGN.md §4.2, "External
//! programs"). The program receives the open handle of the file being read
//! as descriptor 3 and never its path: a path may denote another object by
//! now, while `/dev/fd/3` reaches the inode that was read, with an offset
//! of its own. There is no sandbox, but:
//!
//! * Each run gets a fresh directory in the catalog's scratch directory as
//!   its working directory, `TMPDIR`, and `MAGICK_TEMPORARY_PATH`, and the
//!   directory is removed afterwards, whatever the outcome. So a program
//!   that writes where it runs, as `pdftoppm` does when given an output
//!   prefix, cannot write into the scanned tree even if Filestore was
//!   started there (AGENTS.md invariant 10), and temporary files such as
//!   ImageMagick's disk pixel cache stay inside the catalog's privacy
//!   boundary and do not pile up.
//! * It runs in its own process group. At the deadline the group gets
//!   `SIGTERM`, so programs can remove their temporary files, and
//!   `SIGKILL` after a grace period. When the program exits, the rest of
//!   its group is killed, so nothing it started in the background
//!   outlives it.
//! * It gets `PR_SET_PDEATHSIG`, so a crashed or killed scanner leaves no
//!   program running without a deadline.
//! * It is stopped as at the deadline when the scan is cancelled
//!   (`Limits::cancelled`, checked about every 100 ms), so a cancelled
//!   scan, and a server shutting down, need not wait out a program.
//!
//! Synchronous, like the rest of the crate: one `poll` loop drains standard
//! output and standard error, so a program that writes more than a pipe
//! holds cannot stall, and no thread is needed.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use crate::ids::new_public_id;

/// How much of standard error is kept for a diagnostic.
const STDERR_TAIL: usize = 2048;
/// How often a running program's run looks for a cancellation.
const CANCEL_CHECK: Duration = Duration::from_millis(100);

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
    /// The scan was cancelled: it was stopped, or not started.
    Cancelled,
    /// It could not be started, or it wrote more than allowed.
    Failed(String),
}

/// What a run may use, and for how long.
pub struct Limits<'a> {
    /// The directory in which each run gets its own scratch directory.
    pub scratch: &'a Path,
    pub deadline: Instant,
    /// How long the program has to exit between `SIGTERM` and `SIGKILL`.
    pub grace: Duration,
    /// Standard output beyond this many bytes stops the program.
    pub max_output: usize,
    /// Whether the scan has been cancelled: the program is then stopped as
    /// at the deadline.
    pub cancelled: &'a dyn Fn() -> bool,
}

/// Run `cmd` to completion or until the deadline, with `file`, if any, as
/// its descriptor 3, no standard input, and a scratch directory of its own.
pub fn run(mut cmd: Command, file: Option<&File>, limits: &Limits) -> Result<Finished, ToolError> {
    if (limits.cancelled)() {
        return Err(ToolError::Cancelled);
    }
    let dir = scratch_dir(limits.scratch)
        .map_err(|e| ToolError::Failed(format!("cannot make a scratch directory in {}: {e}", limits.scratch.display())))?;
    cmd.current_dir(&dir).env("TMPDIR", &dir).env("MAGICK_TEMPORARY_PATH", &dir);
    let result = run_in(cmd, file, limits);
    // The program and its process group are gone by now.
    let _ = fs::remove_dir_all(&dir);
    result
}

/// A new, private directory in `base`.
fn scratch_dir(base: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(base)?;
    let dir = base.join(new_public_id("run"));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

/// Remove every scratch directory under `base`: those of runs that the
/// process running them did not live to remove.
pub fn clear(base: &Path) -> io::Result<()> {
    match fs::remove_dir_all(base) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn run_in(mut cmd: Command, file: Option<&File>, limits: &Limits) -> Result<Finished, ToolError> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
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
    let (stdout, stderr) = match collect(&mut child, limits) {
        Ok(out) => out,
        Err(e) => {
            stop(&mut child, limits.grace);
            return Err(e);
        }
    };
    // Both pipes are closed; the program normally exits at once.
    loop {
        match exited(&child) {
            Ok(true) => break,
            Ok(false) if (limits.cancelled)() => {
                stop(&mut child, limits.grace);
                return Err(ToolError::Cancelled);
            }
            Ok(false) if Instant::now() < limits.deadline => std::thread::sleep(Duration::from_millis(2)),
            Ok(false) => {
                stop(&mut child, limits.grace);
                return Err(ToolError::Timeout);
            }
            Err(e) => {
                stop(&mut child, limits.grace);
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

/// Read standard output and standard error until both are closed, the
/// deadline passes, or the scan is cancelled.
fn collect(child: &mut Child, limits: &Limits) -> Result<(Vec<u8>, Vec<u8>), ToolError> {
    let (deadline, max_output) = (limits.deadline, limits.max_output);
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
        if (limits.cancelled)() {
            return Err(ToolError::Cancelled);
        }
        let timeout = remaining.min(CANCEL_CHECK).as_millis().clamp(1, i32::MAX as u128) as i32;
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

/// Stop the program's process group, which also ends programs it started:
/// `SIGTERM`, then `SIGKILL` once the program has exited or `grace` has
/// passed. Reap the program.
fn stop(child: &mut Child, grace: Duration) {
    signal_group(child, libc::SIGTERM);
    let until = Instant::now() + grace;
    while Instant::now() < until && !exited(child).unwrap_or(true) {
        std::thread::sleep(Duration::from_millis(5));
    }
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

    const SOON: Duration = Duration::from_secs(10);
    const GRACE: Duration = Duration::from_millis(200);

    /// Run with a deadline `after` from now, and scratch directories in a
    /// directory of the test's own, which must be empty afterwards.
    fn run_for(cmd: Command, file: Option<&File>, after: Duration, grace: Duration, max_output: usize) -> Result<Finished, ToolError> {
        let tmp = crate::test_tmp();
        let scratch = tmp.path().join("scratch");
        let limits = Limits {
            scratch: &scratch,
            deadline: Instant::now() + after,
            grace,
            max_output,
            cancelled: &|| false,
        };
        let r = run(cmd, file, &limits);
        let left = fs::read_dir(&scratch).map(|d| d.count()).unwrap_or(0);
        assert_eq!(left, 0, "a run left its scratch directory behind");
        r
    }

    #[test]
    fn the_program_reads_the_file_as_descriptor_3() {
        let tmp = crate::test_tmp();
        let path = tmp.path().join("f");
        std::fs::write(&path, b"content").unwrap();
        let file = File::open(&path).unwrap();
        // Read through descriptor 3 itself, and by reopening it.
        let r = run_for(sh("cat <&3; cat /dev/fd/3"), Some(&file), SOON, GRACE, 1024).unwrap();
        assert!(r.status.success(), "{r:?}");
        assert_eq!(r.stdout, b"contentcontent");
        // Without a file, descriptor 3 is not open in the program.
        let r = run_for(sh("cat <&3"), None, SOON, GRACE, 1024).unwrap();
        assert!(!r.status.success());
    }

    #[test]
    fn output_larger_than_a_pipe_is_collected_and_capped() {
        let r = run_for(sh("head -c 300000 /dev/zero; echo done >&2"), None, SOON, GRACE, 1 << 20).unwrap();
        assert_eq!(r.stdout.len(), 300_000);
        assert_eq!(r.stderr.trim(), "done");
        let r = run_for(sh("head -c 300000 /dev/zero"), None, SOON, GRACE, 1000);
        assert!(matches!(r, Err(ToolError::Failed(m)) if m.contains("more than 1000 bytes")));
    }

    #[test]
    fn a_failure_reports_its_status_and_the_end_of_stderr() {
        let r = run_for(sh("echo first >&2; echo 'last words' >&2; exit 3"), None, SOON, GRACE, 1024).unwrap();
        assert_eq!(r.status.code(), Some(3));
        assert_eq!(r.failure(), "exit status 3: last words");
    }

    #[test]
    fn the_program_runs_in_a_scratch_directory_of_its_own() {
        let tmp = crate::test_tmp();
        let scratch = tmp.path().join("scratch");
        let limits = Limits {
            scratch: &scratch,
            deadline: Instant::now() + SOON,
            grace: GRACE,
            max_output: 4096,
            cancelled: &|| false,
        };
        let script = "pwd; echo \"$TMPDIR\"; echo \"$MAGICK_TEMPORARY_PATH\"; echo x > here; echo y > \"$TMPDIR/cache\"";
        let r = run(sh(script), None, &limits).unwrap();
        let out = String::from_utf8(r.stdout).unwrap();
        let lines: Vec<&Path> = out.lines().map(Path::new).collect();
        assert_eq!(lines.len(), 3, "{out}");
        // `pwd` gives the physical path; the variables keep the given one.
        let (cwd, tmpdir) = (lines[0], lines[1]);
        assert_eq!(lines[2], tmpdir, "{out}");
        assert_eq!(tmpdir.parent(), Some(scratch.as_path()), "{out}");
        assert_eq!(cwd, scratch.canonicalize().unwrap().join(tmpdir.file_name().unwrap()), "{out}");
        assert!(!tmpdir.exists(), "it is removed afterwards, with what the program wrote");
        assert_eq!(fs::read_dir(&scratch).unwrap().count(), 0);
    }

    #[test]
    fn a_missing_program_is_reported_as_missing() {
        let r = run_for(Command::new("/nonexistent/filestore-tool"), None, SOON, GRACE, 1024);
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
        let r = run_for(sh(&script), None, SOON, GRACE, 1024).unwrap();
        assert_eq!(r.stdout, b"ok\n");
        let pid = pid_in(&pidfile);
        assert!(ends(pid), "the background child {pid} outlived the program");
    }

    /// Not a test of its own: `a_program_dies_with_the_process_that_ran_it`
    /// runs it in a separate process, which it then kills.
    #[test]
    #[ignore = "a helper process for a_program_dies_with_the_process_that_ran_it"]
    fn helper_runs_a_long_program() {
        let Some(dir) = std::env::var_os("FILESTORE_TOOL_HELPER_DIR") else {
            return;
        };
        let dir = Path::new(&dir);
        let script = format!("echo $$ > '{}'; exec sleep 30", dir.join("pid").display());
        let limits = Limits {
            scratch: &dir.join("scratch"),
            deadline: Instant::now() + Duration::from_secs(60),
            grace: GRACE,
            max_output: 1024,
            cancelled: &|| false,
        };
        let _ = run(sh(&script), None, &limits);
    }

    #[test]
    fn a_program_dies_with_the_process_that_ran_it() {
        let tmp = crate::test_tmp();
        let pidfile = tmp.path().join("pid");
        let mut helper = Command::new(std::env::current_exe().unwrap())
            .args(["tool::tests::helper_runs_a_long_program", "--exact", "--ignored"])
            .env("FILESTORE_TOOL_HELPER_DIR", tmp.path())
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
        let r = run_for(sh(&script), None, Duration::from_millis(300), GRACE, 1024);
        assert_eq!(r.unwrap_err(), ToolError::Timeout);
        assert!(started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
        let pid = pid_in(&pidfile);
        assert!(ends(pid), "the program's child {pid} survived the deadline");
    }

    #[test]
    fn at_the_deadline_the_program_is_asked_to_stop_first() {
        let tmp = crate::test_tmp();
        let log = tmp.path().join("log");
        // `wait`, unlike a foreground command, lets the trap run at once.
        let script = format!("trap 'echo stopping > {}; exit 1' TERM; sleep 30 & wait", log.display());
        let started = Instant::now();
        let r = run_for(sh(&script), None, Duration::from_millis(300), Duration::from_secs(10), 1024);
        assert_eq!(r.unwrap_err(), ToolError::Timeout);
        assert_eq!(fs::read_to_string(&log).unwrap(), "stopping\n", "it got SIGTERM");
        assert!(started.elapsed() < Duration::from_secs(5), "it was not kept for the grace period");
    }

    #[test]
    fn a_cancellation_stops_the_program_and_what_it_started() {
        let tmp = crate::test_tmp();
        let pidfile = tmp.path().join("pid");
        let scratch = tmp.path().join("scratch");
        let script = format!("trap '' TERM; sleep 30 & echo $! > {}; wait", pidfile.display());
        let started = Instant::now();
        let cancel_at = started + Duration::from_millis(300);
        let cancelled = || Instant::now() >= cancel_at;
        let limits = Limits {
            scratch: &scratch,
            deadline: started + Duration::from_secs(60),
            grace: Duration::from_millis(300),
            max_output: 1024,
            cancelled: &cancelled,
        };
        assert_eq!(run(sh(&script), None, &limits).unwrap_err(), ToolError::Cancelled);
        let took = started.elapsed();
        assert!(took < Duration::from_secs(3), "took {took:?}: not until the deadline");
        assert!(ends(pid_in(&pidfile)), "the program's child survived the cancellation");
        assert_eq!(fs::read_dir(&scratch).unwrap().count(), 0);
        // Once cancelled, nothing more starts.
        let marker = tmp.path().join("ran");
        let r = run(sh(&format!("touch {}", marker.display())), None, &limits);
        assert_eq!(r.unwrap_err(), ToolError::Cancelled);
        assert!(!marker.exists());
    }

    #[test]
    fn a_program_that_ignores_sigterm_is_killed_after_the_grace_period() {
        let tmp = crate::test_tmp();
        let pidfile = tmp.path().join("pid");
        let script = format!("trap '' TERM; sleep 30 & echo $! > {}; wait", pidfile.display());
        let started = Instant::now();
        let r = run_for(sh(&script), None, Duration::from_millis(200), Duration::from_millis(300), 1024);
        assert_eq!(r.unwrap_err(), ToolError::Timeout);
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(450) && took < Duration::from_secs(5), "took {took:?}");
        let pid = pid_in(&pidfile);
        assert!(ends(pid), "{pid} survived");
    }
}
