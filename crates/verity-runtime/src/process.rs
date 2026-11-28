use std::fs::{self, File};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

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
    let stdout_path = evidence.with_extension("stdout");
    let stderr_path = evidence.with_extension("stderr");
    let stdout = File::create(&stdout_path).map_err(|e| e.to_string())?;
    let stderr = File::create(&stderr_path).map_err(|e| e.to_string())?;
    command.stdin(Stdio::null()).stdout(stdout).stderr(stderr);
    prepare(command);
    let mut child = command.spawn().map_err(|e| format!("unavailable: {e}"))?;
    let started = Instant::now();
    let result = loop {
        if cancelled.load(Ordering::Relaxed) {
            break Err("cancelled".into());
        }
        if started.elapsed() >= timeout {
            break Err("timed out".into());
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
    Ok(Capture {
        status,
        stdout: fs::read_to_string(stdout_path).map_err(|e| e.to_string())?,
        stderr: fs::read_to_string(stderr_path).map_err(|e| e.to_string())?,
    })
}
