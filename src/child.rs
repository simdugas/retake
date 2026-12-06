//! Running the wrapped command.

use std::ffi::OsString;
use std::process::{ExitStatus, Stdio};

/// Exit code reported when the command cannot be found (shell convention).
pub const NOT_FOUND: i32 = 127;
/// Exit code reported when the command exists but cannot be executed.
pub const NOT_EXECUTABLE: i32 = 126;

/// How the wrapped command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// It ran and exited with this code.
    Exited(i32),
    /// It could not be started at all (not found: [`NOT_FOUND`], or not executable:
    /// [`NOT_EXECUTABLE`]); the error was printed. It made no requests.
    NotStarted(i32),
}

impl Exit {
    /// The exit code to report, by shell convention for a command that did not start.
    pub fn code(self) -> i32 {
        match self {
            Exit::Exited(c) | Exit::NotStarted(c) => c,
        }
    }
}

/// Runs `command` with extra environment variables, inheriting stdio, and returns how
/// it ended.
///
/// Signals (Unix):
/// - `SIGTERM` and `SIGHUP` sent to `retake` are forwarded to the command.
/// - `SIGINT` is forwarded only when `retake` is not in its controlling terminal's
///   foreground process group, or has no controlling terminal. Interactive Ctrl-C is
///   delivered by the kernel to the whole foreground process group, which includes the
///   command, so forwarding it as well would deliver it twice. Either way `retake`
///   itself does not die on it; it keeps waiting for the command to exit.
///
/// A command killed by a signal is reported as `128 + signal number`.
pub async fn run(command: &[OsString], env: &[(&str, String)]) -> anyhow::Result<Exit> {
    let (program, args) = command
        .split_first()
        .ok_or_else(|| anyhow::anyhow!("no command given"))?;

    #[cfg(unix)]
    let mut signals = unix::Signals::new()?;
    #[cfg(not(unix))]
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(not(unix))]
    tokio::pin!(ctrl_c);

    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let code = match e.kind() {
                std::io::ErrorKind::NotFound => NOT_FOUND,
                std::io::ErrorKind::PermissionDenied => NOT_EXECUTABLE,
                _ => return Err(e.into()),
            };
            eprintln!("retake: cannot run {}: {e}", program.to_string_lossy());
            return Ok(Exit::NotStarted(code));
        }
    };

    loop {
        #[cfg(unix)]
        tokio::select! {
            status = child.wait() => return Ok(Exit::Exited(exit_code(status?))),
            sig = signals.next() => {
                if let (Some(sig), Some(pid)) = (sig, child.id()) {
                    unix::forward(pid, sig);
                }
            }
        }
        #[cfg(not(unix))]
        tokio::select! {
            status = child.wait() => return Ok(Exit::Exited(exit_code(status?))),
            _ = &mut ctrl_c => {
                // Windows delivers Ctrl-C to every process on the console; keep waiting.
                ctrl_c.set(tokio::signal::ctrl_c());
            }
        }
    }
}

fn exit_code(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return 128 + sig;
        }
    }
    1
}

#[cfg(unix)]
mod unix {
    use tokio::signal::unix::{Signal, SignalKind, signal};

    pub struct Signals {
        int: Signal,
        term: Signal,
        hup: Signal,
    }

    impl Signals {
        /// Installs handlers so these signals no longer terminate `retake` itself.
        pub fn new() -> std::io::Result<Signals> {
            Ok(Signals {
                int: signal(SignalKind::interrupt())?,
                term: signal(SignalKind::terminate())?,
                hup: signal(SignalKind::hangup())?,
            })
        }

        /// The next signal to forward (`None` for one that is only absorbed).
        pub async fn next(&mut self) -> Option<i32> {
            tokio::select! {
                _ = self.int.recv() => (!in_terminal_foreground()).then_some(libc::SIGINT),
                _ = self.term.recv() => Some(libc::SIGTERM),
                _ = self.hup.recv() => Some(libc::SIGHUP),
            }
        }
    }

    /// Whether this process is in the foreground process group of its controlling
    /// terminal, i.e. a terminal Ctrl-C already reached the command directly.
    fn in_terminal_foreground() -> bool {
        use std::os::fd::AsRawFd;
        // Opening /dev/tty fails when there is no controlling terminal.
        let Ok(tty) = std::fs::File::open("/dev/tty") else {
            return false;
        };
        // SAFETY: plain syscalls on a file descriptor we own for the duration of the call.
        let (foreground, ours) = unsafe { (libc::tcgetpgrp(tty.as_raw_fd()), libc::getpgrp()) };
        foreground != -1 && foreground == ours
    }

    pub fn forward(pid: u32, sig: i32) {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return;
        };
        // SAFETY: kill(2) has no memory-safety preconditions; the pid is our child's,
        // which has not been reaped yet (`child.id()` returned it).
        unsafe {
            libc::kill(pid, sig);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> Vec<OsString> {
        ["sh", "-c", script].map(OsString::from).to_vec()
    }

    #[tokio::test]
    async fn propagates_exit_codes() {
        assert_eq!(run(&sh("exit 0"), &[]).await.unwrap(), Exit::Exited(0));
        assert_eq!(run(&sh("exit 7"), &[]).await.unwrap(), Exit::Exited(7));
        // A command that runs but is not found by the shell is not "not started".
        assert_eq!(
            run(&sh("exec retake-no-such-command-xyz"), &[])
                .await
                .unwrap(),
            Exit::Exited(NOT_FOUND)
        );
    }

    #[tokio::test]
    async fn reports_signal_deaths_as_128_plus_signal() {
        assert_eq!(
            run(&sh("kill -KILL $$"), &[]).await.unwrap(),
            Exit::Exited(128 + 9)
        );
    }

    #[tokio::test]
    async fn missing_command_is_127_and_not_started() {
        let cmd = vec![OsString::from("retake-no-such-command-xyz")];
        assert_eq!(run(&cmd, &[]).await.unwrap(), Exit::NotStarted(NOT_FOUND));
    }

    #[tokio::test]
    async fn passes_environment() {
        let env = [("RETAKE_TEST_VALUE", "hello".to_owned())];
        let exit = run(&sh(r#"test "$RETAKE_TEST_VALUE" = hello"#), &env)
            .await
            .unwrap();
        assert_eq!(exit, Exit::Exited(0));
    }
}
