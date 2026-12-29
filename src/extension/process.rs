use command_group::{CommandGroup, GroupChild};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

pub const MAX_STDIN_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug)]
pub struct ProcessRequest {
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Option<Vec<u8>>,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
}

#[derive(Debug)]
pub struct ProcessOutput {
    pub status: i32,
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
    pub truncated: bool,
}

fn spawn_reader<R: Read + Send + 'static>(
    reader: R,
    cap: usize,
) -> mpsc::Receiver<(Vec<u8>, bool)> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(read_capped(reader, cap));
    });
    receiver
}

fn collect_reader(
    receiver: mpsc::Receiver<(Vec<u8>, bool)>,
    deadline: Instant,
) -> Option<(Vec<u8>, bool)> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    receiver.recv_timeout(remaining).ok()
}

fn read_capped(mut reader: impl Read, cap: usize) -> (Vec<u8>, bool) {
    let mut output = Vec::new();
    let mut truncated = false;
    let mut buffer = [0_u8; 8192];

    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                if output.len() >= cap {
                    truncated = true;
                    continue;
                }
                let take = read.min(cap - output.len());
                output.extend_from_slice(&buffer[..take]);
                if take < read {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }

    (output, truncated)
}

fn inherited_env_keys() -> &'static [&'static str] {
    &[
        "PATH",
        "PATHEXT",
        "HOME",
        "USERPROFILE",
        "TEMP",
        "TMP",
        "TMPDIR",
        "SYSTEMROOT",
        "WINDIR",
        "LANG",
        "LC_ALL",
    ]
}

fn poll_child(
    child: &mut GroupChild,
    deadline: Instant,
) -> Result<Option<std::process::ExitStatus>, String> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("failed to wait for process: {}", error));
            }
        }

        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }

        thread::sleep(Duration::from_millis(10));
    }
}

pub fn execute(request: ProcessRequest) -> Result<ProcessOutput, String> {
    if request.program.trim().is_empty() {
        return Err("program must not be empty".to_string());
    }
    if request.program.contains('\0') || request.args.iter().any(|arg| arg.contains('\0')) {
        return Err("program and arguments must not contain NUL bytes".to_string());
    }
    if request.args.len() > 256 {
        return Err("too many arguments (maximum is 256)".to_string());
    }
    if request.args.iter().any(|arg| arg.len() > 64 * 1024) {
        return Err("an argument exceeds the 64 KiB limit".to_string());
    }
    if let Some(stdin) = &request.stdin
        && stdin.len() > MAX_STDIN_BYTES
    {
        return Err(format!(
            "stdin is {} bytes, maximum is {}",
            stdin.len(),
            MAX_STDIN_BYTES
        ));
    }

    let mut command = std::process::Command::new(&request.program);
    command
        .args(&request.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();

    for key in inherited_env_keys() {
        if let Ok(value) = std::env::var(key) {
            command.env(key, value);
        }
    }
    for (key, value) in &request.env {
        command.env(key, value);
    }
    if let Some(cwd) = &request.cwd {
        command.current_dir(cwd);
    }

    let mut child = command
        .group_spawn()
        .map_err(|e| format!("failed to start '{}': {}", request.program, e))?;

    let stdout = child
        .inner()
        .stdout
        .take()
        .ok_or_else(|| "failed to capture stdout".to_string())?;
    let stderr = child
        .inner()
        .stderr
        .take()
        .ok_or_else(|| "failed to capture stderr".to_string())?;
    let stdin = child.inner().stdin.take();

    let cap = request.max_output_bytes.clamp(1024, MAX_OUTPUT_BYTES);
    let stdout_reader = spawn_reader(stdout, cap);
    let stderr_reader = spawn_reader(stderr, cap);

    let stdin_writer = if let Some(data) = request.stdin {
        let mut stdin = stdin;
        Some(thread::spawn(move || {
            if let Some(stdin) = stdin.as_mut() {
                let _ = stdin.write_all(&data);
            }
        }))
    } else {
        drop(stdin);
        None
    };

    let deadline = Instant::now() + Duration::from_millis(request.timeout_ms.max(1));
    let status = poll_child(&mut child, deadline)?;
    let child_timed_out = status.is_none();

    if let Some(writer) = stdin_writer {
        let _ = writer.join();
    }

    let stdout_result = collect_reader(stdout_reader, deadline);
    let stderr_result = collect_reader(stderr_reader, deadline);
    let drain_timed_out = stdout_result.is_none() || stderr_result.is_none();
    if drain_timed_out {
        let _ = child.kill();
    }
    let (stdout, stdout_truncated) = stdout_result.unwrap_or_default();
    let (stderr, stderr_truncated) = stderr_result.unwrap_or_default();
    let timed_out = child_timed_out || drain_timed_out;

    let (status, success) = match status {
        Some(status) if !timed_out => (status.code().unwrap_or(-1), status.success()),
        _ => (-1, false),
    };

    Ok(ProcessOutput {
        status,
        success,
        stdout,
        stderr,
        timed_out,
        truncated: stdout_truncated || stderr_truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn echo_command() -> (String, Vec<String>) {
        if cfg!(windows) {
            (
                "cmd".to_string(),
                vec!["/C".to_string(), "echo hello".to_string()],
            )
        } else {
            (
                "sh".to_string(),
                vec!["-c".to_string(), "echo hello".to_string()],
            )
        }
    }

    #[test]
    fn runs_a_short_command_and_captures_output() {
        let (program, args) = echo_command();
        let output = execute(ProcessRequest {
            program,
            args,
            stdin: None,
            timeout_ms: 5_000,
            max_output_bytes: 1024,
            cwd: None,
            env: Vec::new(),
        })
        .expect("command should run");

        assert!(output.success);
        assert!(String::from_utf8_lossy(&output.stdout).contains("hello"));
    }

    #[cfg(unix)]
    #[test]
    fn timeout_covers_background_pipe_holders() {
        let started = Instant::now();
        let output = execute(ProcessRequest {
            program: "sh".to_string(),
            args: vec!["-c".to_string(), "sleep 5 &".to_string()],
            stdin: None,
            timeout_ms: 100,
            max_output_bytes: 1024,
            cwd: None,
            env: Vec::new(),
        })
        .expect("command should start");

        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(output.timed_out);
    }

    #[test]
    fn timeout_kills_the_process() {
        let (program, args) = if cfg!(windows) {
            (
                "cmd".to_string(),
                vec!["/C".to_string(), "ping -n 10 127.0.0.1 >nul".to_string()],
            )
        } else {
            (
                "sh".to_string(),
                vec!["-c".to_string(), "sleep 5".to_string()],
            )
        };

        let output = execute(ProcessRequest {
            program,
            args,
            stdin: None,
            timeout_ms: 100,
            max_output_bytes: 1024,
            cwd: None,
            env: Vec::new(),
        })
        .expect("command should start");

        assert!(output.timed_out);
        assert!(!output.success);
    }
}
