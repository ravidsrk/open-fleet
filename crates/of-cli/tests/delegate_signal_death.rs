//! A Python delegate that a signal ended reached no verdict: `open-fleet` exits 2 and says so
//! (#811 AR-91). It exited 1, the status of a failed check.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

#[test]
fn a_python_delegate_ended_by_a_signal_is_not_a_verdict() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tmp = tempfile::TempDir::new().expect("tmp");
    let python = tmp.path().join("python3");
    for (script, want) in [
        ("exit 0", 0),
        ("exit 1", 1),
        ("kill -9 $$", 2),
        ("kill -15 $$", 2),
    ] {
        std::fs::write(&python, format!("#!/bin/sh\n{script}\n")).expect("write");
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let out = Command::new(env!("CARGO_BIN_EXE_open-fleet"))
            .args(["queue", "status"])
            .env("PATH", format!("{}:/usr/bin:/bin", tmp.path().display()))
            .env("OPEN_FLEET_ROOT", &root)
            .current_dir(&root)
            .output()
            .expect("open-fleet");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(want), "{script}: {stderr}");
        assert_eq!(
            stderr.contains("was ended before it finished"),
            want == 2,
            "{script}: {stderr}"
        );
    }
}
