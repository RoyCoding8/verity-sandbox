use std::fs::{self, File};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(crate) struct Deadline {
    started: Instant,
    timeout: Duration,
}

impl Deadline {
    pub(crate) fn new(started: Instant, timeout: Duration) -> Self {
        Self { started, timeout }
    }

    pub(crate) fn remaining(&self, cancelled: &AtomicBool) -> Result<Duration, String> {
        if cancelled.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        self.timeout
            .checked_sub(self.started.elapsed())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| "delegation wall-clock timeout".into())
    }
}

pub fn terminate(child: &mut Child) {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        unsafe {
            kill(-(child.id() as i32), 9);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .creation_flags(0x0800_0000)
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub fn prepare(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
}

pub fn clean_environment(command: &mut Command) {
    command.env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
        "TEMP",
        "TMP",
        "TMPDIR",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "CARGO_HOME",
        "RUSTUP_HOME",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .env("CI", "1");
}

pub struct Capture {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

pub fn capture(
    command: &mut Command,
    evidence: &Path,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<Capture, String> {
    let deadline = Deadline::new(Instant::now(), timeout);
    deadline.remaining(cancelled)?;
    let stdout_path = evidence.with_extension("stdout");
    let stderr_path = evidence.with_extension("stderr");
    let stdout = File::create(&stdout_path).map_err(|e| e.to_string())?;
    let stderr = File::create(&stderr_path).map_err(|e| e.to_string())?;
    command.stdin(Stdio::null()).stdout(stdout).stderr(stderr);
    prepare(command);
    let mut child = command.spawn().map_err(|e| format!("unavailable: {e}"))?;
    let result = loop {
        if let Err(reason) = deadline.remaining(cancelled) {
            break Err(reason);
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => break Err(e.to_string()),
        }
    };
    terminate(&mut child);
    let status = result?;
    for path in [&stdout_path, &stderr_path] {
        if fs::metadata(path).map_err(|e| e.to_string())?.len() > 16 * 1024 * 1024 {
            return Err("checker output exceeds supported 16 MiB capture limit".into());
        }
    }
    let captured = Capture {
        status,
        stdout: fs::read_to_string(stdout_path).map_err(|e| e.to_string())?,
        stderr: fs::read_to_string(stderr_path).map_err(|e| e.to_string())?,
    };
    deadline.remaining(cancelled)?;
    Ok(captured)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_spends_one_budget_across_phases_and_cancellation_has_precedence() {
        let cancelled = AtomicBool::new(false);
        let deadline = Deadline::new(
            Instant::now() - Duration::from_secs(7),
            Duration::from_secs(10),
        );
        let baseline_remaining = deadline.remaining(&cancelled).unwrap();
        let worker_remaining = deadline.remaining(&cancelled).unwrap();
        let check_remaining = deadline.remaining(&cancelled).unwrap();
        assert!(baseline_remaining <= Duration::from_secs(3));
        assert!(worker_remaining <= baseline_remaining);
        assert!(check_remaining <= worker_remaining);
        let expired = Deadline::new(
            Instant::now() - Duration::from_secs(11),
            Duration::from_secs(10),
        );
        assert!(expired
            .remaining(&cancelled)
            .unwrap_err()
            .contains("wall-clock timeout"));
        cancelled.store(true, Ordering::Relaxed);
        assert_eq!(expired.remaining(&cancelled).unwrap_err(), "cancelled");
    }

    #[test]
    fn cancelled_or_expired_capture_does_not_spawn_a_checker() {
        let evidence = Path::new("this-directory-must-not-be-created/checker");
        let mut command = Command::new("this-program-must-not-run");
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            capture(&mut command, evidence, Duration::from_secs(1), &cancelled)
                .err()
                .unwrap(),
            "cancelled"
        );
        cancelled.store(false, Ordering::Relaxed);
        assert!(capture(&mut command, evidence, Duration::ZERO, &cancelled)
            .err()
            .unwrap()
            .contains("wall-clock timeout"));
    }
}
