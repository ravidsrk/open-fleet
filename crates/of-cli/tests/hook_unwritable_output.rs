//! The installed deny hook, run as the host runs it, with an output stream it cannot write
//! (#811 AR-137, AR-138, AR-140). Whatever cannot be written, a refusal ends with exit 2: hosts let the call run
//! on any other failure status. The streams are pipes and devices, so this file is Unix-only.
#![cfg(unix)]

use std::io::{PipeWriter, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Far above the 200 ms budgets below, and only reached when the hook does not end by itself.
const HANG: Duration = Duration::from_secs(30);

fn open_fleet(args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_open-fleet"));
    cmd.args(args).current_dir(std::env::temp_dir());
    for var in [
        "ORCA_HOOK_STRICT_EXIT",
        "OPEN_FLEET_HOOK_STRICT_EXIT",
        "OPEN_FLEET_HOOK_EXIT2",
        "OPEN_FLEET_HEADLESS_STRICT",
        "OPEN_FLEET_HOOK_DEADLINE_MS",
        "JCODE_HOOK_TOOL_NAME",
        "CODEX_CI",
        "CODEX_SANDBOX",
        "GOOSE_MODE",
    ] {
        cmd.env_remove(var);
    }
    cmd
}

/// The write end of a pipe nobody reads: every write to it fails.
fn no_reader() -> PipeWriter {
    let (reader, writer) = std::io::pipe().expect("pipe");
    drop(reader);
    writer
}

/// The child's status, or `None` (and the child killed) when it is still running after `HANG`.
fn wait_or_kill(child: &mut Child) -> Option<ExitStatus> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return Some(status);
        }
        if started.elapsed() > HANG {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// AR-138: the deadline's report went through `eprintln!`, which panicked on the watchdog's own
/// thread, so with stdin held open the hook never ended.
#[test]
fn the_deadline_refuses_when_stderr_cannot_be_written() {
    let mut child = open_fleet(&["hook", "--mode", "deny"])
        .env("OPEN_FLEET_HOOK_DEADLINE_MS", "200")
        .stdin(Stdio::piped()) // held open and never written: only the deadline can end the hook
        .stdout(Stdio::piped())
        .stderr(no_reader())
        .spawn()
        .expect("spawn");
    let status = wait_or_kill(&mut child);
    assert_eq!(
        status.and_then(|s| s.code()),
        Some(2),
        "the hook did not refuse at its deadline (None: it was still running)"
    );
}

/// Run the hook over one Bash call with its stdout on the null device.
fn judged_into_the_null_device(command: &str, lane: Option<&str>) -> std::process::Output {
    let mut cmd = open_fleet(&["hook", "--mode", "deny"]);
    if let Some(var) = lane {
        cmd.env(var, "1");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    let event = format!(
        r#"{{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{{"command":"{command}"}}}}"#
    );
    let mut stdin = child.stdin.take().expect("stdin");
    stdin.write_all(event.as_bytes()).expect("payload");
    drop(stdin);
    child.wait_with_output().expect("wait")
}

/// AR-137: exit 0 tells the host to read stdout. On the null device there is nothing to read, so
/// the refused call ran.
#[test]
fn a_decision_into_the_null_device_is_a_refusal_where_exit_zero_would_carry_it() {
    for (command, lane) in [
        ("git push --force origin main", None),
        ("git reset --hard", None),
        ("git push --force origin main", Some("GOOSE_MODE")),
        ("git reset --hard", Some("GOOSE_MODE")),
    ] {
        let out = judged_into_the_null_device(command, lane);
        assert_eq!(out.status.code(), Some(2), "{lane:?}: {command}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("Fail-closed"), "{lane:?}: {command}: {err}");
    }
    let allowed = judged_into_the_null_device("ls", None);
    assert_eq!(
        allowed.status.code(),
        Some(0),
        "an allowed call says nothing and stays allowed"
    );
    assert!(allowed.stderr.is_empty());
}

/// AR-140: a wrong `--mode` in an installed hook is refused before any mode runs, outside the
/// fail-closed wrapper, so the panic on its report ended with 101.
#[test]
fn an_unknown_mode_refuses_when_stderr_cannot_be_written() {
    let mut child = open_fleet(&["hook", "--mode", "bogus"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(no_reader())
        .spawn()
        .expect("spawn");
    let status = wait_or_kill(&mut child);
    assert_eq!(status.and_then(|s| s.code()), Some(2));
    let healthy = open_fleet(&["hook", "--mode", "bogus"])
        .output()
        .expect("spawn");
    assert_eq!(healthy.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&healthy.stderr),
        "open-fleet hook: unknown --mode \"bogus\" (expected 'floor' or 'deny')\n"
    );
}
