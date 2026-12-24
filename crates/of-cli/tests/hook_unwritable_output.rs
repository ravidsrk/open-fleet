//! The installed deny hook, run as the host runs it, with an output stream it cannot write
//! (#811 AR-138). Whatever cannot be written, a refusal ends with exit 2: hosts let the call run
//! on any other failure status. The streams are pipes and devices, so this file is Unix-only.
#![cfg(unix)]

use std::io::PipeWriter;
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
