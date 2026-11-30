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

    pub(crate) fn abort_signal(&self, cancelled: &AtomicBool) -> verity_core::AbortSignal {
        if cancelled.load(Ordering::Relaxed) {
            verity_core::AbortSignal::Cancelled
        } else if self
            .timeout
            .checked_sub(self.started.elapsed())
            .is_none_or(|remaining| remaining.is_zero())
        {
            verity_core::AbortSignal::TimedOut
        } else {
            verity_core::AbortSignal::None
        }
    }

    pub(crate) fn remaining(&self, cancelled: &AtomicBool) -> Result<Duration, String> {
        match self.abort_signal(cancelled) {
            verity_core::AbortSignal::Cancelled => Err("cancelled".into()),
            verity_core::AbortSignal::TimedOut => Err("delegation wall-clock timeout".into()),
            verity_core::AbortSignal::None => self
                .timeout
                .checked_sub(self.started.elapsed())
                .filter(|remaining| !remaining.is_zero())
                .ok_or_else(|| "delegation wall-clock timeout".into()),
        }
    }
}

pub fn terminate(child: &mut Child) {
    #[cfg(unix)]
    {
        if let Ok(pgid) = i32::try_from(child.id()) {
            if pgid > 0 {
                unsafe extern "C" {
                    fn kill(pid: i32, sig: i32) -> i32;
                }
                unsafe {
                    kill(-pgid, 9);
                }
            }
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
    clean_environment_from(command, |key| std::env::var_os(key));
}

fn clean_environment_from(
    command: &mut Command,
    mut get_env: impl FnMut(&str) -> Option<std::ffi::OsString>,
) {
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
        #[cfg(windows)]
        "ProgramFiles",
        #[cfg(windows)]
        "ProgramFiles(x86)",
        #[cfg(windows)]
        "ProgramData",
        #[cfg(windows)]
        "ALLUSERSPROFILE",
    ] {
        if let Some(value) = get_env(key) {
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
    if result.is_err() {
        terminate(&mut child);
    }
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
    fn clean_environment_preserves_host_discovery_without_overrides_or_secrets() {
        use std::collections::BTreeMap;
        use std::ffi::OsString;

        let host = BTreeMap::from([
            ("PATH", "host-bin"),
            ("TEMP", "host-temp"),
            ("CARGO_HOME", "host-cargo"),
            ("RUSTUP_HOME", "host-rustup"),
            ("ProgramFiles", "host-programs"),
            ("ProgramFiles(x86)", "host-programs-x86"),
            ("ProgramData", "host-program-data"),
            ("ALLUSERSPROFILE", "host-all-users"),
            ("OPENAI_API_KEY", "secret"),
            ("ANTHROPIC_API_KEY", "secret"),
            ("GITHUB_TOKEN", "secret"),
            ("NODE_OPTIONS", "--require=untrusted"),
            ("PYTHONPATH", "untrusted"),
            ("RUSTFLAGS", "-Clinker=untrusted"),
            ("CARGO_ENCODED_RUSTFLAGS", "-Clinker=untrusted"),
            ("RUSTC_WRAPPER", "untrusted"),
            ("RUSTC_WORKSPACE_WRAPPER", "untrusted"),
            ("CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER", "untrusted"),
            ("LIB", "untrusted"),
            ("INCLUDE", "untrusted"),
            ("VSINSTALLDIR", "untrusted"),
            ("VCINSTALLDIR", "untrusted"),
        ]);
        let mut command = Command::new("not-spawned");
        command.envs(host.iter());
        clean_environment_from(&mut command, |key| host.get(key).map(OsString::from));
        let selected: BTreeMap<_, _> = command
            .get_envs()
            .map(|(key, value)| (key.to_str().unwrap(), value.unwrap().to_str().unwrap()))
            .collect();
        let mut expected = BTreeMap::from([
            ("PATH", "host-bin"),
            ("TEMP", "host-temp"),
            ("CARGO_HOME", "host-cargo"),
            ("RUSTUP_HOME", "host-rustup"),
            ("CI", "1"),
            ("NO_COLOR", "1"),
            ("TERM", "dumb"),
        ]);
        if cfg!(windows) {
            expected.insert("ProgramFiles", "host-programs");
            expected.insert("ProgramFiles(x86)", "host-programs-x86");
            expected.insert("ProgramData", "host-program-data");
            expected.insert("ALLUSERSPROFILE", "host-all-users");
        }
        assert_eq!(selected, expected);

        clean_environment_from(&mut command, |_| None);
        let selected: BTreeMap<_, _> = command
            .get_envs()
            .map(|(key, value)| (key.to_str().unwrap(), value.unwrap().to_str().unwrap()))
            .collect();
        assert_eq!(
            selected,
            BTreeMap::from([("CI", "1"), ("NO_COLOR", "1"), ("TERM", "dumb")])
        );
    }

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

    #[cfg(unix)]
    #[test]
    fn capture_records_stdout_stderr_and_reaps_timed_out_unix_grandchildren() {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }

        let dir = std::env::temp_dir().join(format!("verity-proc-capture-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cancelled = AtomicBool::new(false);

        // 1. Real spawn capturing stdout and stderr cleanly.
        let mut ok_cmd = Command::new("/bin/sh");
        ok_cmd.args(["-c", "printf 'hello-out\\n'; printf 'hello-err\\n' >&2"]);
        let out = capture(
            &mut ok_cmd,
            &dir.join("ok"),
            Duration::from_secs(5),
            &cancelled,
        )
        .expect("capture ok command");
        assert!(out.status.success());
        assert_eq!(out.stdout, "hello-out\n");
        assert_eq!(out.stderr, "hello-err\n");

        // 2. Timeout kills the entire process group, including a background grandchild.
        let pid_file = dir.join("grandchild.pid");
        let script = format!(
            "sleep 30 </dev/null >/dev/null 2>&1 & echo $! > '{}'; wait",
            pid_file.display()
        );
        let mut slow_cmd = Command::new("/bin/sh");
        slow_cmd.args(["-c", &script]);
        let err = capture(
            &mut slow_cmd,
            &dir.join("slow"),
            Duration::from_millis(250),
            &cancelled,
        )
        .err()
        .expect("slow command should time out");
        assert!(
            err.contains("wall-clock timeout"),
            "unexpected error: {err}"
        );

        let grandchild_pid: i32 = fs::read_to_string(&pid_file)
            .expect("grandchild pid file written")
            .trim()
            .parse()
            .expect("numeric grandchild pid");
        assert!(grandchild_pid > 0);

        // Wait briefly for kernel to finalize SIGKILL delivery to the grandchild
        // (in containers without a reaping PID 1, a killed orphan may briefly or
        // permanently appear as a zombie in /proc/<pid>/status).
        let mut terminated = false;
        for _ in 0..40 {
            if unsafe { kill(grandchild_pid, 0) } != 0 {
                terminated = true;
                break;
            }
            if let Ok(status) = fs::read_to_string(format!("/proc/{grandchild_pid}/status")) {
                if status
                    .lines()
                    .any(|l| l.starts_with("State:") && l.contains('Z'))
                {
                    terminated = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            terminated,
            "grandchild process {grandchild_pid} survived timeout termination"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
