//! Native Rust port of `open_fleet/solo_review.py`:
//! honest, build-blind solo-developer review lane using in-process `diff_scope` + `of_floor`.

use crate::ci_check::verify_child_timeout;
use crate::diff_scope::{scope_range_to_json, scope_to_json};
use crate::verify::authority::{run_bounded, strip_windows_verbatim_prefix};
use chrono::Utc;
use of_common::gitexec::{base_commit, driver_blanks, exit_code, run_git_repo};
use of_floor::{evaluate as eval_floor, FloorConfig};
use of_install::{which, HARNESS_PROFILES};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

pub const SCHEMA_VERSION: &str = "open-fleet-solo-review/v1";
const LIT_REQUIRED_FLAGS: &[&str] = &["AUTH", "SECURITY", "MIGRATIONS"];
const RISK_LENS_FLAGS: &[&str] = &["SECURITY", "AUTH", "PERF", "A11Y", "MIGRATIONS"];

struct GitMeta {
    head_sha: String,
    tree_sha: String,
    base_sha: String,
    changed_files: Vec<String>,
    diff_stat: String,
}

fn is_valid_commit_hex(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn validate_git_ref(label: &str, value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.starts_with('-')
        || value.contains('\0')
        || value.contains('\n')
        || value.contains('\r')
    {
        return Err(format!(
            "invalid {label} {value:?}: option-shaped or control characters refused"
        ));
    }
    Ok(())
}

fn confine_contract_path(repo_canon: &Path, raw: &str) -> Result<(PathBuf, String), String> {
    let raw_p = PathBuf::from(raw);
    if !raw_p.is_absolute()
        && raw_p
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(format!(
            "contract_path escapes repository root (parent-dir traversal refused): {raw:?}"
        ));
    }
    let joined = if raw_p.is_absolute() {
        raw_p
    } else {
        repo_canon.join(raw_p)
    };
    let canon = fs::canonicalize(&joined).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("contract file not found: {}", joined.display())
        } else {
            format!("cannot resolve contract file {}: {e}", joined.display())
        }
    })?;
    if !canon.starts_with(repo_canon) {
        return Err(format!(
            "contract_path {} escapes repository root {}",
            raw,
            repo_canon.display()
        ));
    }
    if !canon.is_file() {
        return Err(format!("contract file not found: {}", canon.display()));
    }
    let rel = canon
        .strip_prefix(repo_canon)
        .map_err(|_| format!("contract_path {} escapes repository root", raw))?;
    let rel_posix = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    Ok((canon, rel_posix))
}

fn read_manifest_head_sha(repo: &Path, manifest_arg: &str) -> Result<String, String> {
    let raw_p = PathBuf::from(manifest_arg);
    let mpath = if raw_p.is_absolute() {
        raw_p
    } else {
        repo.join(raw_p)
    };
    let text = fs::read_to_string(&mpath)
        .map_err(|e| format!("cannot read manifest {}: {e}", mpath.display()))?;
    let val: Value = serde_json::from_str(&text)
        .map_err(|e| format!("invalid manifest JSON {}: {e}", mpath.display()))?;
    let head = val
        .get("head_sha")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .unwrap_or("");
    if !is_valid_commit_hex(head) {
        return Err(format!(
            "manifest {} is missing a valid 40- or 64-hex head_sha",
            mpath.display()
        ));
    }
    let spec = format!("{head}^{{commit}}");
    let out = run_git_repo(
        repo,
        &["rev-parse", "--verify", "--end-of-options", &spec],
        &[],
    )?;
    let resolved = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.code != 0 || resolved.is_empty() {
        return Err(format!(
            "manifest head_sha {head:?} does not resolve to a commit in {}",
            repo.display()
        ));
    }
    Ok(resolved)
}

fn stage_pinned_checkout(repo: &Path, head_sha: &str) -> Result<tempfile::TempDir, String> {
    let common_out = run_git_repo(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        &[],
    )?;
    let common_raw = String::from_utf8_lossy(&common_out.stdout)
        .trim()
        .to_string();
    if common_out.code != 0 || common_raw.is_empty() {
        return Err(
            "cannot locate source repository object store for pinned floor-guard".to_string(),
        );
    }
    let fmt_out = run_git_repo(repo, &["rev-parse", "--show-object-format"], &[])?;
    let obj_fmt = String::from_utf8_lossy(&fmt_out.stdout).trim().to_string();
    let mut common_path = PathBuf::from(&common_raw);
    if !common_path.is_absolute() {
        common_path = repo.join(common_path);
    }
    let objects = fs::canonicalize(common_path.join("objects"))
        .unwrap_or_else(|_| common_path.join("objects"));
    let obj_clean = strip_windows_verbatim_prefix(&objects.to_string_lossy());
    if obj_clean.contains('\n') || obj_clean.contains('\r') || obj_clean.contains('\0') {
        return Err("object store path contains control/newline characters".to_string());
    }

    let tmp = tempfile::Builder::new()
        .prefix("of-solo-pinned-")
        .tempdir()
        .map_err(|e| format!("failed to create pinned checkout tempdir: {e}"))?;

    let init_args: Vec<&str> = if !obj_fmt.is_empty() && obj_fmt != "sha1" {
        vec!["init", "-q", "--object-format", &obj_fmt]
    } else {
        vec!["init", "-q"]
    };
    let init_res = run_git_repo(tmp.path(), &init_args, &[])?;
    if init_res.code != 0 {
        return Err(format!(
            "git init failed for pinned checkout: {}",
            String::from_utf8_lossy(&init_res.stderr).trim()
        ));
    }

    let alt = tmp.path().join(".git/objects/info/alternates");
    if let Some(parent) = alt.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&alt, format!("{obj_clean}\n")).map_err(|e| e.to_string())?;

    let blanks = driver_blanks(repo)?;
    let co_res = run_git_repo(
        tmp.path(),
        &["checkout", "-q", "--detach", head_sha],
        &blanks,
    )?;
    if co_res.code != 0 {
        return Err(format!(
            "cannot check out pinned manifest head_sha {head_sha}: {}",
            String::from_utf8_lossy(&co_res.stderr).trim()
        ));
    }
    Ok(tmp)
}

/// What a git call printed, or nothing when it failed.
fn git_text(repo: &Path, args: &[&str], blanks: &[(OsString, OsString)]) -> String {
    run_git_repo(repo, args, blanks)
        .ok()
        .filter(|o| o.code == 0)
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// The branch and commit checked out in `repo`, and the base a review of it most likely wants.
/// Each is empty when git cannot say: outside a repository, or, for the branch, on a detached HEAD.
pub fn review_defaults(repo: &Path) -> Value {
    const USUAL: [&str; 4] = ["origin/main", "origin/master", "main", "master"];
    let blanks = driver_blanks(repo).unwrap_or_default();
    let ask = |args: &[&str]| git_text(repo, args, &blanks);
    let mut base = ask(&[
        "symbolic-ref",
        "--quiet",
        "--short",
        "refs/remotes/origin/HEAD",
    ]);
    if base.is_empty() {
        // no remote, or a clone that never recorded its default branch
        let known = ask(&[
            "for-each-ref",
            "--format=%(refname:lstrip=2)",
            "refs/remotes/origin/main",
            "refs/remotes/origin/master",
            "refs/heads/main",
            "refs/heads/master",
        ]);
        base = USUAL
            .into_iter()
            .find(|usual| known.lines().any(|line| line == *usual))
            .unwrap_or_default()
            .to_string();
    }
    json!({
        "branch": ask(&["symbolic-ref", "--quiet", "--short", "HEAD"]),
        "head": ask(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]),
        "base": base,
    })
}

fn git_info(repo: &Path, base: &str, pinned_head: Option<&str>) -> GitMeta {
    let blanks = driver_blanks(repo).unwrap_or_default();
    let run_s = |args: &[&str]| git_text(repo, args, &blanks);
    let head_target = pinned_head.unwrap_or("HEAD");
    let base_spec = format!("{base}^{{commit}}");
    let head_commit_spec = format!("{head_target}^{{commit}}");
    let head_tree_spec = format!("{head_target}^{{tree}}");
    let range = format!("{base}...{head_target}");
    let files_raw = run_s(&[
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--name-only",
        &range,
        "--",
    ]);
    let changed_files: Vec<String> = files_raw
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    GitMeta {
        head_sha: run_s(&[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &head_commit_spec,
        ]),
        tree_sha: run_s(&["rev-parse", "--verify", "--end-of-options", &head_tree_spec]),
        base_sha: run_s(&["rev-parse", "--verify", "--end-of-options", &base_spec]),
        changed_files,
        diff_stat: run_s(&[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--stat",
            &range,
            "--",
        ]),
    }
}

fn harness_binary(id: &str) -> &'static str {
    match id {
        "claude" => "claude",
        "codex" => "codex",
        "gemini" => "gemini",
        "opencode" => "opencode",
        "cursor" => "cursor",
        "antigravity" => "agy",
        _ => "",
    }
}

fn cross_model_reviewers(builder_harness: &str) -> Vec<Value> {
    let builder = builder_harness.trim().to_ascii_lowercase();
    let mut out = Vec::new();
    for h in HARNESS_PROFILES {
        if h.id == builder {
            continue;
        }
        let binary = harness_binary(h.id);
        if binary.is_empty() {
            continue;
        }
        let Some(path) = which(binary) else {
            continue;
        };
        let cmd = match h.id {
            "codex" => "codex exec --sandbox read-only - < solo-review-prompt.md".to_string(),
            "claude" => "claude -p --permission-mode plan < solo-review-prompt.md".to_string(),
            "gemini" => "gemini -p \"$(cat solo-review-prompt.md)\"".to_string(),
            "opencode" => "opencode run \"$(cat solo-review-prompt.md)\"".to_string(),
            _ => format!("{binary} < solo-review-prompt.md"),
        };
        out.push(json!({
            "harness": h.id,
            "binary": binary,
            "path": path.display().to_string(),
            "command": cmd,
        }));
    }
    out
}

fn build_blind_prompt(
    base: &str,
    git_meta: &GitMeta,
    criteria_text: &str,
    contract_digest: &str,
    triggered_lenses: &[&str],
    floor_ok: bool,
) -> String {
    let lenses_str = if triggered_lenses.is_empty() {
        "none (acceptance axes only)".to_string()
    } else {
        triggered_lenses.join(", ")
    };
    let files_str = if git_meta.changed_files.is_empty() {
        "  - (working-tree or empty range)".to_string()
    } else {
        git_meta
            .changed_files
            .iter()
            .take(60)
            .map(|f| format!("  - {f}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let criteria_block = if criteria_text.trim().is_empty() {
        "(No frozen contract file supplied — judge against the repo's tests, contracts, and diff scope.)"
    } else {
        criteria_text.trim()
    };
    let base_sha = if git_meta.base_sha.is_empty() {
        "unknown"
    } else {
        &git_meta.base_sha
    };
    let head_sha = if git_meta.head_sha.is_empty() {
        "unknown"
    } else {
        &git_meta.head_sha
    };
    let tree_sha = if git_meta.tree_sha.is_empty() {
        "unknown"
    } else {
        &git_meta.tree_sha
    };
    let digest_show = if contract_digest.is_empty() {
        "none"
    } else {
        contract_digest
    };
    let diff_base = if git_meta.base_sha.is_empty() {
        base
    } else {
        &git_meta.base_sha
    };
    let diff_head = if git_meta.head_sha.is_empty() {
        "HEAD"
    } else {
        &git_meta.head_sha
    };
    format!(
        "# Build-Blind Solo Acceptance Review Packet\n\n\
You are an independent, read-only reviewer in a FRESH session. Do NOT edit files.\n\
Builder narration has been deliberately stripped to prevent anchoring.\n\n\
- **Base ref / SHA:** `{base}` (`{base_sha}`)\n\
- **Pinned `reviewed_sha`:** `{head_sha}` (tree `{tree_sha}`)\n\
- **Contract digest:** `{digest_show}`\n\
- **Floor guard status:** `{}`\n\
- **Triggered risk lenses:** {lenses_str}\n\n\
## Frozen Acceptance Criteria\n\n\
{criteria_block}\n\n\
## Changed Files (`git diff --name-only <base>...HEAD`)\n\n\
{files_str}\n\n\
## Mandatory Protocol (`playbooks/acceptance-review.md`)\n\n\
1. **Blind-fix first (anti-anchoring):** BEFORE inspecting the diff, write 3–5 bullets stating where you expect the change to live, its shape, and your confidence.\n\
2. **Inspect the exact diff:** Run `git diff {diff_base}...{diff_head}`.\n\
3. **Three isolated axes (no cross-rerank):**\n   \
- **Standards:** repo conventions + code smells (skip what linters already enforce).\n   \
- **Spec:** every criterion met? Any scope creep or missing edge case?\n   \
- **Test-adequacy:** would reverting the production change fail a test?\n\
4. **Anti-false-positive gate:** Every Critical/Required finding MUST quote its verbatim motivating code line (`path:line`). Findings without a quoted line go to an appendix.\n\
5. **Verdict (under 400 words):** Emit `GO` (0 Critical, 0 Required) or `NO-GO`, bound explicitly to `reviewed_sha={diff_head}`.\n",
        if floor_ok {
            "CLEAN"
        } else {
            "VIOLATION — BLOCKING"
        }
    )
}

pub struct SoloReviewArgs {
    pub base: String,
    pub root: PathBuf,
    pub repo: PathBuf,
    pub contract_path: String,
    pub builder_harness: String,
    pub manifest: String,
    pub lighting: String,
    pub nc_command: String,
    pub no_gh: bool,
    pub transcript_out: String,
    pub transcript_key: String,
    pub packet_out: String,
}

pub fn run_solo_review(args: &SoloReviewArgs) -> Result<Value, String> {
    let base_ref = args.base.trim();
    if base_ref.is_empty() {
        return Err(
            "base ref is required (e.g. origin/main or an integration BASE branch)".to_string(),
        );
    }
    validate_git_ref("base ref", base_ref)?;

    let repo_canon = fs::canonicalize(&args.repo)
        .map_err(|e| format!("cannot canonicalize repo {}: {e}", args.repo.display()))?;

    let mut criteria_text = String::new();
    let mut contract_digest = String::new();
    let mut contract_rel_source = String::new();
    if !args.contract_path.trim().is_empty() {
        let (cpath, rel_posix) = confine_contract_path(&repo_canon, args.contract_path.trim())?;
        let raw_bytes =
            fs::read(&cpath).map_err(|e| format!("cannot read {}: {e}", cpath.display()))?;
        contract_digest = format!("sha256:{}", hex::encode(Sha256::digest(&raw_bytes)));
        criteria_text = String::from_utf8_lossy(&raw_bytes).into_owned();
        contract_rel_source = rel_posix;
    }

    let pinned_head = if !args.manifest.trim().is_empty() {
        Some(read_manifest_head_sha(&repo_canon, args.manifest.trim())?)
    } else {
        None
    };

    // 1. Native in-process diff_scope (pinned to base..head_sha when manifest is supplied)
    let (ds_code, scope_data) = if let Some(ref head_sha) = pinned_head {
        scope_range_to_json(&repo_canon, Some(base_ref), head_sha, false)
    } else {
        scope_to_json(&repo_canon, Some(base_ref), false)
    };
    let flags_obj = scope_data.get("flags").and_then(|v| v.as_object());
    let flag_true = |f: &str| {
        flags_obj
            .and_then(|m| m.get(f))
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    };
    let triggered_lenses: Vec<&str> = RISK_LENS_FLAGS
        .iter()
        .copied()
        .filter(|&f| flag_true(f))
        .collect();
    let lit_triggers: Vec<&str> = LIT_REQUIRED_FLAGS
        .iter()
        .copied()
        .filter(|&f| flag_true(f))
        .collect();

    // 2. Native in-process floor_guard (pinned to base..head_sha when manifest is supplied)
    let fg = if let Some(ref head_sha) = pinned_head {
        let base_res = base_commit(&repo_canon, Some(base_ref))?;
        let pinned_tmp = stage_pinned_checkout(&repo_canon, head_sha)?;
        eval_floor(&FloorConfig {
            base: Some(base_res.commit),
            constraints: "CONSTRAINTS.md".to_string(),
            waivers: "docs/DECISIONS.md".to_string(),
            repo: pinned_tmp.path().to_path_buf(),
            quiet: true,
            json: true,
        })
    } else {
        eval_floor(&FloorConfig {
            base: Some(base_ref.to_string()),
            constraints: "CONSTRAINTS.md".to_string(),
            waivers: "docs/DECISIONS.md".to_string(),
            repo: repo_canon.clone(),
            quiet: true,
            json: true,
        })
    };
    let floor_ok = fg.exit_code == 0;
    let floor_output = if fg.findings.is_empty() {
        if floor_ok {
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

    // 3. Git metadata (pinned to head_sha when manifest is supplied)
    let git_meta = git_info(&repo_canon, base_ref, pinned_head.as_deref());

    // 4. Honest lighting eligibility
    let scope_err = scope_data.get("error").and_then(|v| v.as_str());
    let scope_ok = ds_code == 0 && scope_err.is_none();
    let has_nc = !args.nc_command.trim().is_empty();
    let dark_eligible = scope_ok && lit_triggers.is_empty() && has_nc;
    let requested = {
        let l = args.lighting.trim().to_ascii_lowercase();
        if l.is_empty() {
            "auto".to_string()
        } else {
            l
        }
    };
    if !matches!(requested.as_str(), "auto" | "lit" | "dark-eligible") {
        return Err(format!(
            "invalid lighting {:?}; choose auto, lit, or dark-eligible",
            args.lighting
        ));
    }
    if requested == "dark-eligible" && (!scope_ok || !lit_triggers.is_empty()) {
        let why = if !lit_triggers.is_empty() {
            format!(
                "diff touches lit-required surfaces ({})",
                lit_triggers.join(", ")
            )
        } else {
            format!("diff_scope failed ({})", scope_err.unwrap_or("unknown"))
        };
        return Err(format!(
            "cannot use --lighting dark-eligible: {why} — independent review cannot be waived"
        ));
    }
    if requested == "dark-eligible" && !has_nc {
        return Err(
            "--lighting dark-eligible requires --nc-command (an unfakeable executed negative control)"
                .to_string(),
        );
    }

    let effective_lighting =
        if requested == "dark-eligible" || (requested == "auto" && dark_eligible) {
            "dark-eligible"
        } else {
            "lit"
        };
    let eligibility_reason = if !lit_triggers.is_empty() {
        format!(
            "Diff touches lit-required surface ({}). Dark-eligible review waiver is forbidden; run a fresh cross-model or human reviewer before merge.",
            lit_triggers.join(", ")
        )
    } else if !scope_ok {
        "diff_scope did not succeed; failing closed to lit review mode.".to_string()
    } else if has_nc {
        "Diff is off the irreversibility stop-list (no AUTH/SECURITY/MIGRATIONS) and carries an executed negative-control command: eligible for solo Lane-A `--lighting dark-eligible --execute-nc`.".to_string()
    } else {
        "Diff is off the irreversibility stop-list, but no `--nc-command` was provided; provide `--nc-command` for Lane-A executed-control verification or dispatch a fresh cross-model reviewer.".to_string()
    };

    let blind_prompt = build_blind_prompt(
        base_ref,
        &git_meta,
        &criteria_text,
        &contract_digest,
        &triggered_lenses,
        floor_ok,
    );
    if !args.packet_out.trim().is_empty() {
        let p_out = PathBuf::from(args.packet_out.trim());
        if let Some(parent) = p_out.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        fs::write(&p_out, &blind_prompt).map_err(|e| e.to_string())?;
    }

    // 5. Optional independent native `open-fleet verify` invocation
    let mut verify_result: Value = Value::Null;
    let mut verify_ok = true;
    let review_mode: &str;
    if !args.manifest.trim().is_empty() {
        let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("open-fleet"));
        let mut cmd_args = vec![
            "verify".to_string(),
            "--manifest".to_string(),
            args.manifest.trim().to_string(),
            "--base".to_string(),
            base_ref.to_string(),
            "--lighting".to_string(),
            effective_lighting.to_string(),
        ];
        if effective_lighting == "dark-eligible" {
            cmd_args.extend([
                "--lane".to_string(),
                "A".to_string(),
                "--execute-nc".to_string(),
                "--nc-command".to_string(),
                args.nc_command.trim().to_string(),
            ]);
            review_mode = "solo-dark-eligible-executed-nc";
        } else {
            review_mode = if args.no_gh {
                "solo-no-gh-lit"
            } else {
                "solo-lit-github-required"
            };
            if has_nc {
                cmd_args.extend([
                    "--execute-nc".to_string(),
                    "--nc-command".to_string(),
                    args.nc_command.trim().to_string(),
                ]);
            }
        }
        if args.no_gh {
            cmd_args.push("--no-gh".to_string());
        }
        if !contract_rel_source.is_empty() && !contract_digest.is_empty() {
            cmd_args.extend([
                "--contract-source".to_string(),
                contract_rel_source.clone(),
                "--contract-digest".to_string(),
                contract_digest.clone(),
            ]);
        }
        if !args.transcript_out.trim().is_empty() {
            cmd_args.extend([
                "--transcript-out".to_string(),
                args.transcript_out.trim().to_string(),
            ]);
        }
        if !args.transcript_key.trim().is_empty() {
            cmd_args.extend([
                "--transcript-key".to_string(),
                args.transcript_key.trim().to_string(),
            ]);
        }
        // Bounded as the Python twin bounds it: 180 s, or 2100 s with the executed control (AR-123).
        let timeout = verify_child_timeout(cmd_args.iter().any(|a| a == "--execute-nc"));
        let mut cmd = Command::new(exe);
        cmd.args(&cmd_args)
            .current_dir(&args.repo)
            .env("OPEN_FLEET_ROOT", &args.root);
        verify_result = match run_bounded(&mut cmd, None, timeout) {
            Ok((Some(status), stdout, stderr)) => {
                let code = exit_code(&status);
                verify_ok = code == 0;
                json!({
                    "ok": verify_ok,
                    "returncode": code,
                    "stdout": String::from_utf8_lossy(&stdout).into_owned(),
                    "stderr": String::from_utf8_lossy(&stderr).into_owned(),
                })
            }
            Ok((None, _, _)) => {
                verify_ok = false;
                json!({
                    "ok": false,
                    "returncode": 124,
                    "stdout": "",
                    "stderr": format!("timed out after {}s", timeout.as_secs()),
                })
            }
            Err(err) => {
                verify_ok = false;
                json!({
                    "ok": false,
                    "returncode": 127,
                    "stdout": "",
                    "stderr": err.to_string(),
                })
            }
        };
    } else if effective_lighting == "dark-eligible" {
        review_mode = "solo-dark-eligible-ready";
    } else {
        review_mode = "solo-lit-packet-only";
    }

    let overall_ok = scope_ok && floor_ok && verify_ok;
    Ok(json!({
        "schema_version": SCHEMA_VERSION,
        "ts": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "ok": overall_ok,
        "review_mode": review_mode,
        "base": base_ref,
        "git": {
            "head_sha": git_meta.head_sha,
            "tree_sha": git_meta.tree_sha,
            "base_sha": git_meta.base_sha,
            "changed_files": git_meta.changed_files,
            "diff_stat": git_meta.diff_stat,
        },
        "diff_scope": {
            "ok": scope_ok,
            "error": scope_err,
            "flags": scope_data.get("flags").cloned().unwrap_or_else(|| json!({})),
            "unmatched": scope_data.get("unmatched").cloned().unwrap_or_else(|| json!([])),
            "triggered_risk_lenses": triggered_lenses,
            "lit_required_triggers": lit_triggers,
        },
        "floor_guard": {
            "ok": floor_ok,
            "returncode": fg.exit_code,
            "output": floor_output,
        },
        "lighting": {
            "requested": requested,
            "effective": effective_lighting,
            "dark_eligible": dark_eligible,
            "reason": eligibility_reason,
        },
        "contract_digest": contract_digest,
        "cross_model_reviewers": cross_model_reviewers(&args.builder_harness),
        "blind_review_packet": blind_prompt,
        "packet_out": if args.packet_out.trim().is_empty() { Value::Null } else { json!(args.packet_out.trim()) },
        "verify": verify_result,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn git_ok(repo: &Path, args: &[&str]) -> String {
        let out = run_git_repo(repo, args, &[]).expect("git");
        assert_eq!(
            out.code,
            0,
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn init_repo(dir: &Path) -> String {
        git_ok(dir, &["init", "-q", "-b", "main"]);
        fs::write(dir.join("app.py"), "def add(a, b):\n    return a + b\n").expect("write");
        git_ok(dir, &["add", "-A"]);
        git_ok(
            dir,
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@t.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "base",
            ],
        );
        git_ok(dir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn review_defaults_name_the_branch_and_the_base_it_would_merge_into() {
        let tmp = TempDir::new().expect("tmp");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).expect("mkdir");
        let base_sha = init_repo(&repo);
        git_ok(&repo, &["checkout", "-q", "-b", "feat/x"]);
        assert_eq!(
            review_defaults(&repo),
            json!({"branch": "feat/x", "head": base_sha, "base": "main"})
        );
        // A remote's copy of the default branch wins over the local one.
        git_ok(
            &repo,
            &["update-ref", "refs/remotes/origin/main", &base_sha],
        );
        assert_eq!(review_defaults(&repo)["base"], "origin/main");
        // What the remote itself calls its default branch wins over a usual name.
        git_ok(
            &repo,
            &["update-ref", "refs/remotes/origin/develop", &base_sha],
        );
        git_ok(
            &repo,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/develop",
            ],
        );
        git_ok(&repo, &["checkout", "-q", "--detach"]);
        assert_eq!(
            review_defaults(&repo),
            json!({"branch": "", "head": base_sha, "base": "origin/develop"})
        );
        assert_eq!(
            review_defaults(&tmp.path().join("nowhere")),
            json!({"branch": "", "head": "", "base": ""})
        );
    }

    #[test]
    fn h04_confines_contract_path_and_rejects_option_base() {
        let tmp = TempDir::new().expect("tmp");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).expect("mkdir");
        let base_sha = init_repo(&repo);

        let outside = tmp.path().join("outside-secret.md");
        fs::write(&outside, "# Secret\n").expect("write");
        let inside = repo.join("spec.md");
        fs::write(&inside, "# Spec\n- AC-1: ok\n").expect("write");

        let mk_args = |base: &str, contract: &str| SoloReviewArgs {
            base: base.to_string(),
            root: tmp.path().to_path_buf(),
            repo: repo.clone(),
            contract_path: contract.to_string(),
            builder_harness: String::new(),
            manifest: String::new(),
            lighting: "auto".to_string(),
            nc_command: String::new(),
            no_gh: true,
            transcript_out: String::new(),
            transcript_key: String::new(),
            packet_out: String::new(),
        };

        // Option-like base rejected.
        assert!(run_solo_review(&mk_args("--all", "")).is_err());
        // Absolute path outside repo rejected.
        assert!(run_solo_review(&mk_args(&base_sha, &outside.to_string_lossy())).is_err());
        // Parent-dir traversal rejected.
        assert!(run_solo_review(&mk_args(&base_sha, "../outside-secret.md")).is_err());

        // Symlink inside repo escaping outside repo rejected.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, repo.join("link-spec.md")).expect("symlink");
            assert!(run_solo_review(&mk_args(&base_sha, "link-spec.md")).is_err());
        }

        // Valid relative and absolute in-repo contract paths succeed.
        assert!(run_solo_review(&mk_args(&base_sha, "spec.md")).is_ok());
        assert!(run_solo_review(&mk_args(&base_sha, &inside.to_string_lossy())).is_ok());
    }

    #[test]
    fn h04_manifest_pins_diff_scope_floor_guard_and_lighting_to_head_sha() {
        let tmp = TempDir::new().expect("tmp");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).expect("mkdir");
        let base_sha = init_repo(&repo);

        // Commit B (manifest.head_sha): touches AUTH surface AND adds a floor-guard violation!
        fs::write(
            repo.join("auth_guard.py"),
            "def authorize(tok):\n    return bool(tok)  # no\x71a\n",
        )
        .expect("write");
        git_ok(&repo, &["add", "-A"]);
        git_ok(
            &repo,
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@t.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "commit B with AUTH and floor violation",
            ],
        );
        let commit_b = git_ok(&repo, &["rev-parse", "HEAD"]);

        // Commit C (current HEAD): removes auth_guard.py so unpinned HEAD looks completely clean!
        fs::remove_file(repo.join("auth_guard.py")).expect("rm");
        fs::write(
            repo.join("app.py"),
            "def add(a, b):\n    return a + b + 0\n",
        )
        .expect("write");
        git_ok(&repo, &["add", "-A"]);
        git_ok(
            &repo,
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@t.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "commit C clean decoy HEAD",
            ],
        );

        let manifest_path = tmp.path().join("m.json");
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&json!({
                "unit": "u1",
                "head_sha": commit_b,
                "base_sha": base_sha,
            }))
            .unwrap(),
        )
        .expect("write manifest");

        // Auto lighting with manifest pinned to commit B must inspect base..B (not clean HEAD C):
        // - AUTH must be triggered in diff_scope
        // - floor_guard must FAIL on commit B's silenced checker
        // - effective lighting must be "lit" (not dark-eligible)
        let res = run_solo_review(&SoloReviewArgs {
            base: base_sha.clone(),
            root: tmp.path().to_path_buf(),
            repo: repo.clone(),
            contract_path: String::new(),
            builder_harness: String::new(),
            manifest: manifest_path.to_string_lossy().into_owned(),
            lighting: "auto".to_string(),
            nc_command: "pytest".to_string(),
            no_gh: true,
            transcript_out: String::new(),
            transcript_key: String::new(),
            packet_out: String::new(),
        })
        .expect("run_solo_review");

        assert_eq!(res["git"]["head_sha"].as_str(), Some(commit_b.as_str()));
        assert_eq!(res["lighting"]["effective"].as_str(), Some("lit"));
        assert_eq!(res["lighting"]["dark_eligible"].as_bool(), Some(false));
        let lit = res["diff_scope"]["lit_required_triggers"]
            .as_array()
            .expect("array");
        assert!(lit.iter().any(|v| v.as_str() == Some("AUTH")), "{lit:?}");
        assert_eq!(
            res["floor_guard"]["ok"].as_bool(),
            Some(false),
            "floor_guard must evaluate commit B, not clean decoy HEAD C: {}",
            res["floor_guard"]
        );

        // Forcing dark-eligible on pinned commit B must fail closed!
        let forced = run_solo_review(&SoloReviewArgs {
            base: base_sha,
            root: tmp.path().to_path_buf(),
            repo,
            contract_path: String::new(),
            builder_harness: String::new(),
            manifest: manifest_path.to_string_lossy().into_owned(),
            lighting: "dark-eligible".to_string(),
            nc_command: "pytest".to_string(),
            no_gh: true,
            transcript_out: String::new(),
            transcript_key: String::new(),
            packet_out: String::new(),
        });
        assert!(
            forced.is_err(),
            "dark-eligible must fail closed on AUTH commit B"
        );
    }
}
