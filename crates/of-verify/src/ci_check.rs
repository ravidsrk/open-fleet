//! Native Rust port of `open_fleet/ci_action.py`:
//! composable PR verification runner using native `of_floor` + `diff_scope` + `verify`.

use crate::diff_scope::scope_to_json;
use crate::verify::authority::run_bounded;
use crate::verify::execute_nc::NC_TIMEOUT_S;
use crate::verify::{run_auto_nc, AutoNcArgs};
use of_floor::{evaluate as eval_floor, write_sarif_file, FloorConfig};
use serde_json::{json, Value};
use std::env;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const RISK_LENS_FLAGS: &[&str] = &["SECURITY", "AUTH", "MIGRATIONS", "PERF", "A11Y"];

#[derive(Debug, Clone)]
pub struct CiCheckArgs {
    pub base: String,
    pub root: PathBuf,
    pub repo: PathBuf,
    pub run_floor_guard: bool,
    pub run_diff_scope: bool,
    pub strict_scope: bool,
    pub fail_on_risk_lenses: bool,
    pub sarif_out: String,
    pub auto_nc: bool,
    pub test_cmd: String,
    pub manifest: String,
    pub contract_source: String,
    pub contract_digest: String,
    pub execute_nc: bool,
    pub nc_command: String,
    pub allow_static_nc: bool,
    pub no_gh: bool,
    pub provenance: String,
    pub github_repo: String,
    pub unit_class: String,
    pub lighting: String,
    pub lane: String,
}

impl Default for CiCheckArgs {
    fn default() -> Self {
        Self {
            base: String::new(),
            root: PathBuf::new(),
            repo: PathBuf::new(),
            run_floor_guard: true,
            run_diff_scope: true,
            strict_scope: false,
            fail_on_risk_lenses: false,
            sarif_out: String::new(),
            auto_nc: false,
            test_cmd: String::new(),
            manifest: String::new(),
            contract_source: String::new(),
            contract_digest: String::new(),
            execute_nc: false,
            nc_command: String::new(),
            allow_static_nc: false,
            no_gh: false,
            provenance: String::new(),
            github_repo: String::new(),
            unit_class: String::new(),
            lighting: String::new(),
            lane: String::new(),
        }
    }
}

pub(crate) fn build_verify_args(args: &CiCheckArgs, base_ref: &str) -> Vec<String> {
    let mut v_cmd = vec![
        "verify".to_string(),
        "--manifest".to_string(),
        args.manifest.trim().to_string(),
        "--base".to_string(),
        base_ref.to_string(),
    ];
    if !args.contract_source.trim().is_empty() {
        v_cmd.extend([
            "--contract-source".to_string(),
            args.contract_source.trim().to_string(),
        ]);
    }
    if !args.contract_digest.trim().is_empty() {
        v_cmd.extend([
            "--contract-digest".to_string(),
            args.contract_digest.trim().to_string(),
        ]);
    }
    if args.execute_nc {
        v_cmd.push("--execute-nc".to_string());
    }
    if !args.nc_command.trim().is_empty() {
        v_cmd.extend([
            "--nc-command".to_string(),
            args.nc_command.trim().to_string(),
        ]);
    }
    if args.allow_static_nc {
        v_cmd.push("--allow-static-nc".to_string());
    }
    if args.no_gh {
        v_cmd.push("--no-gh".to_string());
    }
    if !args.provenance.trim().is_empty() {
        v_cmd.extend([
            "--provenance".to_string(),
            args.provenance.trim().to_string(),
        ]);
    }
    if !args.github_repo.trim().is_empty() {
        v_cmd.extend(["--repo".to_string(), args.github_repo.trim().to_string()]);
    }
    if !args.unit_class.trim().is_empty() {
        v_cmd.extend([
            "--unit-class".to_string(),
            args.unit_class.trim().to_string(),
        ]);
    }
    if !args.lighting.trim().is_empty() {
        v_cmd.extend(["--lighting".to_string(), args.lighting.trim().to_string()]);
    }
    if !args.lane.trim().is_empty() {
        v_cmd.extend(["--lane".to_string(), args.lane.trim().to_string()]);
    }
    v_cmd
}

/// The copy-ready workflow, byte for byte the one `open_fleet/ci_action.py` renders. Written as
/// raw text: `\n\` continuations dropped the next line's indentation, so every step sat at
/// column 0 and GitHub rejected the pasted file (AR-56, #811).
pub fn render_workflow_snippet(base_branch: &str, include_manifest: bool) -> String {
    let manifest_lines = if include_manifest {
        r#"          manifest: docs/reports/unit-manifest.json
          execute-nc: "true"
          nc-command: "pytest tests/"
"#
    } else {
        r#"          # Optional: bind an evidence manifest & executed negative control
          # manifest: docs/reports/unit-manifest.json
"#
    };
    let head = r#"name: open-fleet PR Verification

on:
  pull_request:
    branches: ["#;
    let body = r#"]

permissions:
  contents: read

jobs:
  open-fleet-verify:
    runs-on: ubuntu-latest
    timeout-minutes: 40
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 0
          persist-credentials: false
      - name: Run open-fleet PR verification gate
        # outside the open-fleet repository use: ravidsrk/open-fleet/.github/actions/open-fleet-verify@<release tag or commit SHA>
        uses: ./.github/actions/open-fleet-verify
        with:
          base-ref: origin/${{ github.base_ref }}
          run-floor-guard: "true"
          run-diff-scope: "true"
"#;
    format!("{head}{base_branch}{body}{manifest_lines}")
}

pub fn run_ci_verify(args: &CiCheckArgs) -> Result<Value, String> {
    let base_ref = args.base.trim();
    if base_ref.is_empty() {
        return Err("base ref is required".to_string());
    }
    if base_ref.starts_with('-')
        || base_ref.contains('\0')
        || base_ref.contains('\n')
        || base_ref.contains('\r')
    {
        return Err(format!(
            "invalid base ref {base_ref:?}: option-shaped or control characters refused"
        ));
    }
    if let Some(refusal) = dropped_control_flags(args) {
        return Err(refusal);
    }

    let (fg_ok, floor_result) = if args.run_floor_guard {
        let fg = eval_floor(&FloorConfig {
            base: Some(base_ref.to_string()),
            constraints: "CONSTRAINTS.md".to_string(),
            waivers: "docs/DECISIONS.md".to_string(),
            repo: args.repo.clone(),
            quiet: true,
            json: true,
        });
        let mut ok = fg.exit_code == 0;
        let mut sarif_err: Option<String> = None;
        let mut sarif_written = false;
        let sarif_path = args.sarif_out.trim();
        if !sarif_path.is_empty() && fg.exit_code == of_floor::EXIT_CANNOT_RUN {
            // A floor that could not run has no findings to report: a zero-result log would read
            // as a clean scan to an `always()` upload and close open alerts. Write none, as
            // `floor --sarif-out` writes none, and remove one an earlier run left (AR-52, #811).
            match std::fs::remove_file(sarif_path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => sarif_err = Some(format!("remove stale SARIF {sarif_path}: {err}")),
            }
        } else if !sarif_path.is_empty() {
            match write_sarif_file(Path::new(sarif_path), &fg, env!("CARGO_PKG_VERSION")) {
                Ok(()) => sarif_written = true,
                Err(err) => {
                    ok = false;
                    sarif_err = Some(err);
                }
            }
        }
        let mut output = if fg.findings.is_empty() {
            if fg.exit_code == 0 {
                "floor-guard: clean".to_string()
            } else {
                fg.status.clone()
            }
        } else {
            fg.findings
                .iter()
                .map(|f| format!("{}:{}: {} ({})", f.path, f.line, f.rule, f.detail))
                .collect::<Vec<_>>()
                .join("\n")
        };
        if let Some(ref serr) = sarif_err {
            output = format!("{output}\nsarif error: {serr}");
        } else if !sarif_path.is_empty() && !sarif_written {
            output = format!("{output}\nsarif: not written, the floor guard could not run");
        }
        (
            ok,
            json!({
                "skipped": false,
                "ok": ok,
                "returncode": if sarif_err.is_some() { 2 } else { fg.exit_code },
                "could_not_run": sarif_err.is_some() || !(0..=1).contains(&fg.exit_code),
                "status": if ok { "pass" } else { "fail" },
                "output": output,
                "sarif_out": if sarif_path.is_empty() { Value::Null } else { Value::String(sarif_path.to_string()) },
                "sarif_written": sarif_written,
            }),
        )
    } else {
        (
            true,
            json!({"skipped": true, "ok": true, "status": "skipped", "output": ""}),
        )
    };

    let (ds_ok, triggered_lenses, scope_result) = if args.run_diff_scope {
        let (code, parsed) = scope_to_json(&args.repo, Some(base_ref), args.strict_scope);
        let flags = parsed.get("flags").and_then(|v| v.as_object());
        let lenses: Vec<String> = RISK_LENS_FLAGS
            .iter()
            .filter(|&&f| {
                flags
                    .and_then(|m| m.get(f))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            })
            .map(|s| s.to_string())
            .collect();
        let err = parsed.get("error").and_then(|v| v.as_str());
        let mut ok = code == 0 && err.is_none();
        if args.fail_on_risk_lenses && !lenses.is_empty() {
            ok = false;
        }
        (
            ok,
            lenses.clone(),
            json!({
                "skipped": false,
                "ok": ok,
                "returncode": code,
                // Paths no rule matched are a finding; every other error means there is no verdict.
                "could_not_run": code != 0 && err != Some("unmatched"),
                "status": if ok { "pass" } else { "fail" },
                "flags": parsed.get("flags").cloned().unwrap_or_else(|| json!({})),
                "triggered_lenses": lenses,
                "unmatched": parsed.get("unmatched").cloned().unwrap_or_else(|| json!([])),
                "error": err,
                "fail_on_risk_lenses_triggered": args.fail_on_risk_lenses && !lenses.is_empty(),
            }),
        )
    } else {
        (
            true,
            Vec::new(),
            json!({
                "skipped": true,
                "ok": true,
                "status": "skipped",
                "flags": {},
                "triggered_lenses": [],
                "unmatched": [],
                "error": Value::Null,
            }),
        )
    };

    let (ver_ok, verify_result) = if !args.manifest.trim().is_empty() {
        let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("open-fleet"));
        let v_cmd = build_verify_args(args, base_ref);
        let mut cmd = Command::new(exe);
        cmd.args(&v_cmd)
            .current_dir(&args.repo)
            .env("OPEN_FLEET_ROOT", &args.root)
            .stdin(Stdio::null());
        if !args.github_repo.trim().is_empty() {
            cmd.env("GITHUB_REPOSITORY", args.github_repo.trim());
        }
        match run_verify_child(&mut cmd, verify_child_timeout(args.execute_nc)) {
            Ok((code, out)) => {
                let ok = code == 0;
                (
                    ok,
                    json!({
                        "skipped": false,
                        "ok": ok,
                        "returncode": code,
                        // `verify` exits 2 for a unit that is NOT done; anything else but 0 is
                        // no verdict.
                        "could_not_run": !matches!(code, 0 | 2),
                        "status": if ok { "pass" } else { "fail" },
                        "output": out,
                    }),
                )
            }
            Err(err) => (
                false,
                json!({
                    "skipped": false,
                    "ok": false,
                    "returncode": 127,
                    "could_not_run": true,
                    "status": "fail",
                    "output": err.to_string(),
                }),
            ),
        }
    } else if args.auto_nc {
        let cmd_str = if !args.test_cmd.trim().is_empty() {
            args.test_cmd.trim().to_string()
        } else {
            args.nc_command.trim().to_string()
        };
        let (code, payload) = run_auto_nc(&AutoNcArgs {
            base: base_ref.to_string(),
            head: "HEAD".to_string(),
            test_cmd: cmd_str,
            paths: Vec::new(),
            git_dir: Some(args.repo.display().to_string()),
            json: true,
        });
        let ok = code == 0;
        let mut lines: Vec<String> = Vec::new();
        if let Some(err) = payload.get("error").and_then(|v| v.as_str()) {
            lines.push(err.to_string());
        }
        if let Some(arr) = payload.get("fatal").and_then(|v| v.as_array()) {
            for f in arr.iter().filter_map(|v| v.as_str()) {
                lines.push(format!("FAIL: {f}"));
            }
        }
        if let Some(arr) = payload.get("notes").and_then(|v| v.as_array()) {
            for n in arr.iter().filter_map(|v| v.as_str()) {
                lines.push(n.to_string());
            }
        }
        let status_detail = payload
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or(if ok { "pass" } else { "fail" });
        if lines.is_empty() {
            lines.push(format!("auto-nc: {status_detail}"));
        }
        // A `skipped_*` outcome exits 0 but ran no control: it is reported `skipped`, never
        // `pass`, and says so first (AR-30, #811). The overall verdict is unchanged.
        let skip_reason = status_detail
            .strip_prefix("skipped_")
            .filter(|_| ok)
            .map(|r| r.replace('_', " "));
        if let Some(reason) = &skip_reason {
            lines.insert(0, format!("SKIPPED ({reason}): no control was executed"));
        }
        let status = match (&skip_reason, ok) {
            (Some(_), _) => "skipped",
            (None, true) => "pass",
            (None, false) => "fail",
        };
        (
            ok,
            json!({
                "skipped": false,
                "mode": "auto-nc",
                "ok": ok,
                "returncode": code,
                "could_not_run": !ok && matches!(status_detail, "usage_error" | "error"),
                "status": status,
                "skip_reason": skip_reason,
                "auto_nc_status": status_detail,
                "reverted_paths": payload.get("reverted_paths").cloned().unwrap_or_else(|| json!([])),
                "output": lines.join("\n"),
            }),
        )
    } else {
        (
            true,
            json!({"skipped": true, "ok": true, "status": "skipped", "output": ""}),
        )
    };

    let overall_ok = fg_ok && ds_ok && ver_ok;
    let res = json!({
        "ok": overall_ok,
        "base": base_ref,
        "repo": args.repo.display().to_string(),
        "floor_guard": floor_result,
        "diff_scope": scope_result,
        "verify": verify_result,
        "triggered_lenses": triggered_lenses,
    });
    write_github_outputs(&res);
    Ok(res)
}

/// Why this combination would run no negative control that it asks for, or `None` (AR-84, #811).
/// The `verify` leg runs only on a manifest and `--auto-nc` only without one: the flag that did
/// not apply was dropped, and the run said PASS.
fn dropped_control_flags(args: &CiCheckArgs) -> Option<String> {
    let given = |s: &str| !s.trim().is_empty();
    let manifest = given(&args.manifest);
    if manifest && args.auto_nc {
        return Some("--auto-nc is the negative control for a change without a manifest, and --manifest is given: drop one of the two (with a manifest, use --execute-nc --nc-command).".to_string());
    }
    if given(&args.test_cmd) && !args.auto_nc {
        return Some("--test-cmd needs --auto-nc, whose test command it is. Add --auto-nc or drop the flag; a check that would not run is refused, not skipped.".to_string());
    }
    if given(&args.test_cmd) && given(&args.nc_command) {
        return Some("--test-cmd and --nc-command both name the command of --auto-nc, which runs one: drop one of the two.".to_string());
    }
    if manifest {
        return None;
    }
    let asked: Vec<&str> = [
        ("--execute-nc", args.execute_nc),
        ("--nc-command", given(&args.nc_command) && !args.auto_nc),
    ]
    .into_iter()
    .filter_map(|(flag, asked)| asked.then_some(flag))
    .collect();
    if asked.is_empty() {
        return None;
    }
    Some(format!(
        "{} {} --manifest: the negative control is part of the verify leg, which runs only on a manifest. Name one or drop the flag; a check that would not run is refused, not skipped.",
        asked.join(" and "),
        if asked.len() == 1 { "needs" } else { "need" },
    ))
}

/// 0 pass, 1 a check failed, 2 a check could not run (which outranks a failed one).
pub fn exit_code(result: &Value) -> i32 {
    let could_not_run = ["floor_guard", "diff_scope", "verify"]
        .iter()
        .any(|leg| result[*leg]["could_not_run"] == true);
    if could_not_run {
        2
    } else if result["ok"] == true {
        0
    } else {
        1
    }
}

/// How long the `verify` leg may run without the executed negative control, as the Python twin
/// allows (AR-33, #811).
const VERIFY_CHILD_TIMEOUT_S: u64 = 180;
/// With `--execute-nc` the child runs the bound command three times under its own `NC_TIMEOUT_S`
/// each, so the bound sits above that: the child then times its own run out first, says which,
/// and removes its scratch checkouts. 2100 s, what `verify-gate.sh` allows the same verifier
/// (AR-123, #811).
const VERIFY_CHILD_EXECUTE_NC_TIMEOUT_S: u64 = 3 * NC_TIMEOUT_S + 300;

/// The bound on a `verify` child, by whether it executes the negative control; `solo-review`
/// uses the same pair.
pub(crate) fn verify_child_timeout(execute_nc: bool) -> Duration {
    Duration::from_secs(if execute_nc {
        VERIFY_CHILD_EXECUTE_NC_TIMEOUT_S
    } else {
        VERIFY_CHILD_TIMEOUT_S
    })
}

/// Run the `verify` child under `run_bounded`: `(returncode, stdout + stderr)`, 124 with a
/// `timed out` line when it, or a process it left holding a pipe, outlasts `timeout`.
fn run_verify_child(cmd: &mut Command, timeout: Duration) -> std::io::Result<(i32, String)> {
    let (status, out, err) = run_bounded(cmd, None, timeout)?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out),
        String::from_utf8_lossy(&err)
    );
    Ok(match status {
        Some(st) => (of_common::gitexec::exit_code(&st), text.trim().to_string()),
        None => (
            124,
            format!("{}\ntimed out after {}s", text.trim(), timeout.as_secs())
                .trim()
                .to_string(),
        ),
    })
}

pub fn render_step_summary(result: &Value) -> String {
    let ok = result.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    let overall = if ok { "PASS" } else { "FAIL" };
    let base = result.get("base").and_then(|v| v.as_str()).unwrap_or("");
    let lenses: Vec<&str> = result
        .get("triggered_lenses")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .collect();
    let lenses_s = if lenses.is_empty() {
        "none".to_string()
    } else {
        lenses.join(", ")
    };
    let fg = result.get("floor_guard");
    let ds = result.get("diff_scope");
    let vr = result.get("verify");

    let status_up = |v: Option<&Value>| {
        v.and_then(|o| o.get("status"))
            .and_then(|s| s.as_str())
            .unwrap_or("skipped")
            .to_ascii_uppercase()
    };
    let first_line = |v: Option<&Value>, fallback: &str| {
        v.and_then(|o| o.get("output"))
            .and_then(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .and_then(|s| s.lines().next())
            .unwrap_or(fallback)
            .chars()
            .take(120)
            .collect::<String>()
    };
    let ds_err = ds
        .and_then(|o| o.get("error"))
        .and_then(|s| s.as_str())
        .map(|e| format!(" · error={e}"))
        .unwrap_or_default();

    let mut lines = vec![
        format!("## open-fleet PR Verification — `{overall}`"),
        String::new(),
        format!("- **Base ref:** `{base}`"),
        format!("- **Triggered risk lenses:** `{lenses_s}`"),
        String::new(),
        "| Gate | Status | Detail |".to_string(),
        "|---|---|---|".to_string(),
        format!(
            "| `floor_guard` | `{}` | {} |",
            status_up(fg),
            first_line(fg, "skipped")
        ),
        format!(
            "| `diff_scope` | `{}` | lenses={lenses_s}{ds_err} |",
            status_up(ds)
        ),
        format!(
            "| `verify` | `{}` | {} |",
            status_up(vr),
            first_line(vr, "skipped (no manifest provided)")
        ),
        String::new(),
    ];
    if !fg
        .and_then(|o| o.get("ok"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
    {
        if let Some(out) = fg.and_then(|o| o.get("output")).and_then(|s| s.as_str()) {
            if !out.is_empty() {
                let cap: String = out.chars().take(3000).collect();
                lines.extend([
                    "### Floor Guard Findings".to_string(),
                    "```text".to_string(),
                    cap,
                    "```".to_string(),
                    String::new(),
                ]);
            }
        }
    }
    lines.join("\n")
}

/// Where a runner collects this step's outputs or summary; unset or blank means nowhere.
fn runner_file(name: &str) -> Option<PathBuf> {
    let path = env::var(name).ok()?;
    let path = path.trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// Append `text` to a file the runner reads, in one write. The file belongs to the whole step, so
/// another `ci-check` may be appending too, and `writeln!` straight to a file writes piece by piece.
fn append_whole(path: &Path, text: &str) {
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = fh.write_all(text.as_bytes());
    }
}

fn render_outputs(res: &Value) -> String {
    let status = |check: &str| {
        res.get(check)
            .and_then(|o| o.get("status"))
            .and_then(|s| s.as_str())
            .unwrap_or("skipped")
    };
    let ok = res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    let lenses: Vec<&str> = res
        .get("triggered_lenses")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .collect();
    format!(
        "overall-ok={ok}\nfloor-guard-status={}\ndiff-scope-status={}\nverify-status={}\ntriggered-lenses={}\n",
        status("floor_guard"),
        status("diff_scope"),
        status("verify"),
        lenses.join(",")
    )
}

fn write_github_outputs(res: &Value) {
    if let Some(path) = runner_file("GITHUB_OUTPUT") {
        append_whole(&path, &render_outputs(res));
    }
    if let Some(path) = runner_file("GITHUB_STEP_SUMMARY") {
        append_whole(&path, &format!("{}\n", render_step_summary(res)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c04_build_verify_args_forwards_all_soundness_flags() {
        let args = CiCheckArgs {
            base: "origin/main".to_string(),
            manifest: "docs/u1.json".to_string(),
            provenance: "ci".to_string(),
            github_repo: "owner/repo".to_string(),
            unit_class: "mutation".to_string(),
            lighting: "dark-eligible".to_string(),
            lane: "A".to_string(),
            execute_nc: true,
            nc_command: "pytest".to_string(),
            ..CiCheckArgs::default()
        };
        let argv = build_verify_args(&args, "origin/main");
        assert!(argv.windows(2).any(|w| w == ["--base", "origin/main"]));
        assert!(argv.windows(2).any(|w| w == ["--provenance", "ci"]));
        assert!(argv.windows(2).any(|w| w == ["--repo", "owner/repo"]));
        assert!(argv.windows(2).any(|w| w == ["--unit-class", "mutation"]));
        assert!(argv
            .windows(2)
            .any(|w| w == ["--lighting", "dark-eligible"]));
        assert!(argv.windows(2).any(|w| w == ["--lane", "A"]));

        // Empty optional fields must not emit dangling flags.
        let minimal = CiCheckArgs {
            base: "origin/main".to_string(),
            manifest: "docs/u1.json".to_string(),
            ..CiCheckArgs::default()
        };
        let min_argv = build_verify_args(&minimal, "origin/main");
        for flag in [
            "--provenance",
            "--repo",
            "--unit-class",
            "--lighting",
            "--lane",
        ] {
            assert!(!min_argv.iter().any(|a| a == flag), "unexpected {flag}");
        }
    }

    #[test]
    fn run_ci_verify_rejects_option_shaped_base() {
        let args = CiCheckArgs {
            base: "--all".to_string(),
            ..CiCheckArgs::default()
        };
        let err = run_ci_verify(&args).expect_err("must reject leading dash");
        assert!(err.contains("option-shaped"), "{err}");
    }

    /// AR-84 (#811): a control the run would not execute is refused, whichever flag asks for it.
    #[test]
    fn ar84_a_control_that_would_not_run_is_refused() {
        let run = |set: &dyn Fn(&mut CiCheckArgs)| {
            let mut args = CiCheckArgs {
                base: "origin/main".to_string(),
                ..CiCheckArgs::default()
            };
            set(&mut args);
            dropped_control_flags(&args)
        };
        type Set = Box<dyn Fn(&mut CiCheckArgs)>;
        let refused: Vec<(&str, Set)> = vec![
            ("--execute-nc needs", Box::new(|a| a.execute_nc = true)),
            (
                "--nc-command needs",
                Box::new(|a| a.nc_command = "pytest".into()),
            ),
            (
                "--execute-nc and --nc-command need",
                Box::new(|a| {
                    a.execute_nc = true;
                    a.nc_command = "pytest".into();
                }),
            ),
            (
                "--auto-nc",
                Box::new(|a| {
                    a.auto_nc = true;
                    a.manifest = "unit.json".into();
                }),
            ),
            (
                "--execute-nc needs",
                Box::new(|a| {
                    a.auto_nc = true;
                    a.execute_nc = true;
                }),
            ),
            (
                "--test-cmd needs --auto-nc",
                Box::new(|a| a.test_cmd = "pytest".into()),
            ),
            (
                "--test-cmd and --nc-command",
                Box::new(|a| {
                    a.auto_nc = true;
                    a.test_cmd = "pytest".into();
                    a.nc_command = "pytest -q".into();
                }),
            ),
        ];
        for (names, set) in &refused {
            let why = run(set.as_ref()).unwrap_or_else(|| panic!("{names} was accepted"));
            assert!(why.contains(names), "{names}: {why}");
        }
        let accepted: Vec<Set> = vec![
            Box::new(|_| {}),
            Box::new(|a| a.nc_command = "  ".into()),
            Box::new(|a| {
                a.manifest = "unit.json".into();
                a.execute_nc = true;
                a.nc_command = "pytest".into();
            }),
            Box::new(|a| {
                a.auto_nc = true;
                a.test_cmd = "pytest".into();
            }),
            Box::new(|a| {
                a.auto_nc = true;
                a.nc_command = "pytest".into();
            }),
        ];
        for (i, set) in accepted.iter().enumerate() {
            assert_eq!(run(set.as_ref()), None, "accepted case {i}");
        }
    }

    /// AR-84 (#811): 1 is a failed check, 2 a check that could not run, and 2 outranks 1.
    #[test]
    fn ar84_exit_codes_tell_a_failed_check_from_one_that_could_not_run() {
        let leg = |ok: bool, could_not_run: bool| json!({"ok": ok, "could_not_run": could_not_run});
        let skipped = json!({"skipped": true, "ok": true});
        for (floor, scope, verify, want) in [
            (leg(true, false), leg(true, false), skipped.clone(), 0),
            (leg(false, false), leg(true, false), skipped.clone(), 1),
            (leg(true, false), leg(false, true), skipped.clone(), 2),
            (leg(false, false), leg(true, false), leg(false, true), 2),
            (skipped.clone(), skipped.clone(), leg(false, false), 1),
        ] {
            let ok = [&floor, &scope, &verify].iter().all(|l| l["ok"] == true);
            let result =
                json!({"ok": ok, "floor_guard": floor, "diff_scope": scope, "verify": verify});
            assert_eq!(exit_code(&result), want, "{result}");
        }
        assert_eq!(exit_code(&json!({})), 1, "no verdict is not a pass");
    }

    #[test]
    fn run_ci_verify_emits_sarif_and_runs_auto_nc() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "of-ci-sarif-auto-nc-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(["-C", &dir.to_string_lossy()])
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@x",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .expect("run git");
            assert!(out.status.success(), "git {:?} failed", args);
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-b", "main"]);
        std::fs::write(dir.join("README.md"), "# demo\n").expect("write");
        git(&["add", "-A"]);
        git(&["commit", "-m", "base"]);
        let base_sha = git(&["rev-parse", "HEAD"]);

        // Docs-only change: clean floor SARIF + auto-nc skips cleanly.
        std::fs::write(dir.join("README.md"), "# demo v2\n").expect("write");
        git(&["add", "-A"]);
        git(&["commit", "-m", "docs"]);

        let sarif_path = dir.join("floor.sarif");
        let args = CiCheckArgs {
            base: base_sha,
            repo: dir.clone(),
            run_floor_guard: true,
            run_diff_scope: true,
            sarif_out: sarif_path.display().to_string(),
            auto_nc: true,
            test_cmd: "pytest -q".to_string(),
            ..CiCheckArgs::default()
        };
        let res = run_ci_verify(&args).expect("ci_verify");
        assert_eq!(res["ok"], json!(true), "{res}");
        assert_eq!(res["verify"]["mode"], json!("auto-nc"));
        assert_eq!(
            res["verify"]["auto_nc_status"],
            json!("skipped_no_production_diff")
        );
        let sarif_raw = std::fs::read_to_string(&sarif_path).expect("read sarif");
        let sarif: Value = serde_json::from_str(&sarif_raw).expect("parse sarif");
        assert_eq!(sarif["version"], json!("2.1.0"));
        assert_eq!(sarif["runs"][0]["results"], json!([]));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ar141_checks_that_share_an_output_file_never_split_a_line() {
        // GitHub fails a step whose output file holds one line without a `key=`, whatever the checks said.
        let res = json!({"ok": true, "triggered_lenses": ["security", "tests"], "floor_guard": {"status": "passed"},
                         "diff_scope": {"status": "passed"}, "verify": {"status": "skipped"}});
        let block = render_outputs(&res);
        assert_eq!(
            block,
            "overall-ok=true\nfloor-guard-status=passed\ndiff-scope-status=passed\nverify-status=skipped\ntriggered-lenses=security,tests\n"
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("output");
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..200 {
                        append_whole(&path, &block);
                    }
                });
            }
        });
        let written = std::fs::read_to_string(&path).expect("read the output file");
        assert!(
            written == block.repeat(8 * 200),
            "a line was split or a block interleaved"
        );
    }

    #[test]
    fn ar56_the_workflow_snippet_keeps_its_steps_inside_the_job() {
        let snippet = render_workflow_snippet("main", false);
        assert!(snippet.starts_with(
            "name: open-fleet PR Verification\n\non:\n  pull_request:\n    branches: [main]\n"
        ));
        let lines: Vec<&str> = snippet.lines().collect();
        let steps = lines
            .iter()
            .position(|l| *l == "    steps:")
            .expect("a steps key");
        assert_eq!(lines[steps + 1], "      - uses: actions/checkout@v4");
        for line in &lines[steps + 1..] {
            assert!(
                line.starts_with("      "),
                "a step line left its job: {line:?}"
            );
        }
        assert!(lines.contains(&"          base-ref: origin/${{ github.base_ref }}"));
        assert!(lines.contains(&"        # outside the open-fleet repository use: ravidsrk/open-fleet/.github/actions/open-fleet-verify@<release tag or commit SHA>"));
        assert!(snippet.ends_with("          # manifest: docs/reports/unit-manifest.json\n"));
        assert!(render_workflow_snippet("dev", true)
            .ends_with("          nc-command: \"pytest tests/\"\n"));
    }

    #[test]
    fn ar52_no_sarif_is_written_when_the_floor_could_not_run() {
        // AR-52 (#811): an unresolvable base left a valid SARIF log with zero results, which an
        // `always()` upload reads as a clean scan and uses to close open alerts.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "of-ci-sarif-cannot-run-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(["-C", &dir.to_string_lossy()])
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@x",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .expect("run git");
            assert!(out.status.success(), "git {:?} failed", args);
        };
        git(&["init", "-b", "main"]);
        std::fs::write(dir.join("README.md"), "# demo\n").expect("write");
        git(&["add", "-A"]);
        git(&["commit", "-m", "base"]);

        let sarif_path = dir.join("floor.sarif");
        for stale in [false, true] {
            if stale {
                // A log left by an earlier run must not survive to be uploaded as this one.
                std::fs::write(&sarif_path, "{\"version\":\"2.1.0\",\"runs\":[]}\n")
                    .expect("write stale sarif");
            }
            let args = CiCheckArgs {
                base: "origin/no-such-branch".to_string(),
                repo: dir.clone(),
                run_floor_guard: true,
                run_diff_scope: false,
                sarif_out: sarif_path.display().to_string(),
                ..CiCheckArgs::default()
            };
            let res = run_ci_verify(&args).expect("ci_verify");
            assert_eq!(res["ok"], json!(false), "{res}");
            assert_eq!(res["floor_guard"]["returncode"], json!(2), "{res}");
            assert_eq!(res["floor_guard"]["sarif_written"], json!(false), "{res}");
            assert!(
                !sarif_path.exists(),
                "a SARIF log was left although the floor could not run (stale={stale})"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ar30_a_skipped_auto_nc_is_reported_skipped_not_pass() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "of-ci-auto-nc-skipped-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(["-C", &dir.to_string_lossy()])
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@x",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .expect("run git");
            assert!(out.status.success(), "git {:?} failed", args);
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-b", "main"]);
        std::fs::write(dir.join("README.md"), "# demo\n").expect("write");
        git(&["add", "-A"]);
        git(&["commit", "-m", "base"]);
        let base_sha = git(&["rev-parse", "HEAD"]);
        // Only new files, with a test that can never fail: no control can run.
        std::fs::write(dir.join("app.py"), "def f():\n    return 1\n").expect("write");
        std::fs::create_dir_all(dir.join("tests")).expect("mkdir");
        std::fs::write(
            dir.join("tests/test_app.py"),
            "def test_f():\n    assert True\n",
        )
        .expect("write");
        git(&["add", "-A"]);
        git(&["commit", "-m", "new files"]);

        let args = CiCheckArgs {
            base: base_sha,
            repo: dir.clone(),
            auto_nc: true,
            test_cmd: "pytest -q".to_string(),
            ..CiCheckArgs::default()
        };
        let res = run_ci_verify(&args).expect("ci_verify");
        assert_eq!(
            res["verify"]["auto_nc_status"],
            json!("skipped_new_files_only"),
            "{res}"
        );
        assert_eq!(res["verify"]["status"], json!("skipped"), "{res}");
        assert_eq!(
            res["ok"],
            json!(true),
            "a skip does not fail the check: {res}"
        );
        let out = res["verify"]["output"].as_str().unwrap_or("");
        assert!(
            out.starts_with("SKIPPED (new files only): no control was executed"),
            "{out}"
        );
        let summary = render_step_summary(&res);
        assert!(summary.contains("| `verify` | `SKIPPED` |"), "{summary}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ar123_the_verify_child_bound_covers_three_runs_of_the_executed_control() {
        assert_eq!(verify_child_timeout(false), Duration::from_secs(180));
        assert!(
            verify_child_timeout(true) > Duration::from_secs(3 * NC_TIMEOUT_S),
            "the verifier is stopped before three runs of the bound command can finish"
        );
        let snippet = render_workflow_snippet("main", true);
        let minutes: u64 = snippet
            .split("timeout-minutes:")
            .nth(1)
            .and_then(|rest| rest.lines().next())
            .and_then(|m| m.trim().parse().ok())
            .expect("the snippet names a job timeout");
        assert!(
            Duration::from_secs(minutes * 60) > verify_child_timeout(true),
            "the job is cancelled before the verify child's own bound: {minutes} min"
        );
    }

    #[cfg(unix)]
    #[test]
    fn ar33_the_verify_child_is_bounded() {
        let started = std::time::Instant::now();
        let mut slow = Command::new("/bin/sh");
        slow.args(["-c", "echo started; sleep 30"]);
        let (code, out) = run_verify_child(&mut slow, Duration::from_secs(1)).expect("spawn");
        assert_eq!(code, 124, "{out}");
        assert!(
            out.contains("started") && out.contains("timed out after 1s"),
            "{out}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(25),
            "the bound was not kept"
        );
        let mut quick = Command::new("/bin/sh");
        quick.args(["-c", "echo fine; echo warn >&2; exit 2"]);
        assert_eq!(
            run_verify_child(&mut quick, Duration::from_secs(20)).expect("spawn"),
            (2, "fine\n\nwarn".to_string())
        );
    }
}
