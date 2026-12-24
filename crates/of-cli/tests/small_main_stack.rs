//! Every command starts on a 1 MiB main stack, the size a Windows program gets (#811 AR-84: the
//! exit-code test overflowed there). An unoptimised build needs more than that for the command
//! table alone, so it must not depend on the main thread's stack.
#![cfg(unix)]

use std::process::Command;

#[test]
fn a_command_starts_on_a_one_mebibyte_main_stack() {
    for command in ["--version", "quarantine --help"] {
        let out = Command::new("sh")
            .args([
                "-c",
                &format!("ulimit -s 1024 && exec \"$0\" {command}"),
                env!("CARGO_BIN_EXE_open-fleet"),
            ])
            .output()
            .expect("sh");
        assert_eq!(out.status.code(), Some(0), "{command}: {out:?}");
        assert!(!out.stdout.is_empty(), "{command}: {out:?}");
    }
}
