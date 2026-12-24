//! `open-fleet ci-check`, run as a CI job runs it: which exit code each outcome gives
//! (#811 AR-84). 0 every check passed, 1 a check failed, 2 a check could not run.

use std::path::Path;
use std::process::{Command, Output};

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn ci_check(repo: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_open-fleet"))
        .args(["ci-check", "--repo"])
        .arg(repo)
        .args(args)
        .env_remove("GITHUB_OUTPUT")
        .env_remove("GITHUB_STEP_SUMMARY")
        .current_dir(repo)
        .output()
        .expect("open-fleet")
}

#[test]
fn each_outcome_has_its_own_exit_code() {
    let tmp = tempfile::TempDir::new().expect("tmp");
    let repo = tmp.path().canonicalize().expect("path");
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("calc.py"), "def add(a, b):\n    return a - b\n").expect("write");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "base"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let base = base.as_str();
    std::fs::write(repo.join("calc.py"), "def add(a, b):\n    return a + b\n").expect("write");
    git(&repo, &["commit", "-qam", "change"]);

    let clean = ci_check(&repo, &["--base", base]);
    assert_eq!(clean.status.code(), Some(0), "{clean:?}");

    // A flag the run would drop, and a base no check can resolve: neither is a verdict.
    for (args, says) in [
        (
            vec!["--base", base, "--execute-nc", "--nc-command", "true"],
            "--execute-nc and --nc-command need --manifest",
        ),
        (
            vec!["--base", base, "--test-cmd", "true"],
            "--test-cmd needs --auto-nc",
        ),
        (vec!["--base", "origin/nope"], "origin/nope"),
        (vec!["--base", "origin/nope", "--skip-floor"], "origin/nope"),
        (
            vec!["--base", base, "--auto-nc", "--test-cmd", ""],
            "--auto-nc requires",
        ),
    ] {
        let out = ci_check(&repo, &args);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.status.code(), Some(2), "{args:?}: {text}");
        assert!(text.contains(says), "{args:?}: {text}");
    }

    let marker = ["# no", "qa"].concat();
    std::fs::write(
        repo.join("calc.py"),
        format!("def add(a, b):\n    return a + b  {marker}\n"),
    )
    .expect("write");
    git(&repo, &["commit", "-qam", "a suppression"]);
    let failed = ci_check(&repo, &["--base", base]);
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
}
