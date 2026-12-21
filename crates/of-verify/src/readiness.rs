//! Native Rust port of `open_fleet/readiness.py`:
//! honest proof-graduation & multi-harness certification readiness workbench.
//!
//! Runs certification checks and negative refusal probes 100% natively in Rust
//! (never shells out to untrusted Python scripts inside `--repo` or `--root`,
//! and works identically in standalone embedded-catalog mode and checkouts).

use crate::chain_check::{canonical as canonical_terminal, classify as classify_terminal};
use crate::dispatch_sign::{check_profile_narrowing, verify_bytes};
use crate::preflight::{evaluate as eval_preflight, PreflightArgs};
use chrono::NaiveDate;
use of_catalog::{certification_summary, list_missions, load_retained_runs};
use of_install::doctor;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Component, Path};

const CERT_SCHEMA: &str = "open-fleet-certification/v1";
const CERT_TIERS: &[&str] = &[
    "live-witnessed",
    "fixture-tested",
    "source-only",
    "unsupported",
    "unavailable",
];
const HARNESS_PROFILES: &[&str] = &["ro", "rw"];
const GROUP_KEYS: &[&str] = &[
    "profiles",
    "harnesses",
    "tier",
    "evidence",
    "limitations",
    "refusal",
    "witnessed",
];
const WITNESS_KEYS: &[&str] = &["upstream_version", "harness_version", "host", "date"];

const GRADUATION_PRIORITY: &[&str] = &[
    "root-cause",
    "deflake-it",
    "floor-it",
    "document-it",
    "modernize-it",
    "map-it",
    "reshape-it",
    "speed-it",
    "migrate-it",
    "oncall-it",
    "access-it",
    "attest-it",
    "absorb-it",
    "oss-contribute",
    "field-test-it",
    "offload-it",
    "pin-it",
];

fn read_json_obj(path: &Path) -> Result<Map<String, Value>, String> {
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let val: Value =
        serde_json::from_str(&text).map_err(|e| format!("cannot parse {}: {e}", path.display()))?;
    val.as_object()
        .cloned()
        .ok_or_else(|| format!("{} is not a JSON object", path.display()))
}

fn valid_ymd(raw: &str) -> bool {
    let parts: Vec<&str> = raw.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return false;
    }
    if !parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
        return false;
    }
    let (Ok(y), Ok(m), Ok(d)) = (
        parts[0].parse::<i32>(),
        parts[1].parse::<u32>(),
        parts[2].parse::<u32>(),
    ) else {
        return false;
    };
    NaiveDate::from_ymd_opt(y, m, d).is_some()
}

fn is_safe_rel_path(rel: &str) -> bool {
    if rel.is_empty() || rel.starts_with('/') || rel.starts_with('\\') {
        return false;
    }
    !Path::new(rel).components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    })
}

fn check_pin_freshness(
    root: &Path,
    resolved_root: &Path,
    name: &str,
    entry: &Map<String, Value>,
    failures: &mut Vec<String>,
) -> bool {
    let Some(pin_ref) = entry
        .get("upstream")
        .and_then(|u| u.get("pin"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    else {
        return true;
    };
    let Some((file_part, key)) = pin_ref.split_once('#') else {
        failures.push(format!(
            "FAIL: provider {name}: pin reference {pin_ref:?} is not <file>#<key>"
        ));
        return false;
    };
    if file_part.is_empty() || key.is_empty() || !is_safe_rel_path(file_part) {
        failures.push(format!(
            "FAIL: provider {name}: unsafe or malformed pin reference {pin_ref:?}"
        ));
        return false;
    }
    let pin_path = root.join(file_part);
    let Ok(canon_pin) = fs::canonicalize(&pin_path) else {
        failures.push(format!(
            "FAIL: provider {name}: pin {pin_ref:?} unreadable (missing file)"
        ));
        return false;
    };
    if !canon_pin.starts_with(resolved_root) {
        failures.push(format!(
            "FAIL: provider {name}: pin {pin_ref:?} escapes catalog root"
        ));
        return false;
    }
    let pin_doc = match read_json_obj(&canon_pin) {
        Ok(d) => d,
        Err(err) => {
            failures.push(format!(
                "FAIL: provider {name}: pin {pin_ref:?} unreadable: {err}"
            ));
            return false;
        }
    };
    let Some(pin_entry) = pin_doc.get(key).and_then(|v| v.as_object()) else {
        failures.push(format!(
            "FAIL: provider {name}: pin {pin_ref:?} names no entry"
        ));
        return false;
    };
    let now_fp = json!({
        "commit": pin_entry.get("commit").cloned().unwrap_or(Value::Null),
        "version": pin_entry.get("version").cloned().unwrap_or(Value::Null),
        "live_receipts_version": pin_entry
            .get("live_receipts")
            .and_then(|lr| lr.get("version"))
            .cloned()
            .unwrap_or(Value::Null),
    });
    let then_fp = entry
        .get("certified_against")
        .cloned()
        .unwrap_or(Value::Null);
    if now_fp != then_fp {
        failures.push(format!(
            "FAIL: STALE provider {name}: certified against {then_fp}, but {pin_ref} is now {now_fp} — recheck its cells, then re-record certified_against"
        ));
        return false;
    }
    true
}

struct CertCheckCtx<'a> {
    root: &'a Path,
    resolved_root: &'a Path,
    check_files_on_disk: bool,
    embedded_runs: &'a BTreeSet<String>,
    failures: Vec<String>,
    tier_counts: BTreeMap<String, usize>,
}

fn validate_route_groups(
    ctx: &mut CertCheckCtx<'_>,
    where_prefix: &str,
    kind: &str,
    name: &str,
    entry: &Map<String, Value>,
    want: &BTreeSet<(String, String)>,
) {
    let Some(groups) = entry.get("routes").and_then(|v| v.as_array()) else {
        ctx.failures.push(format!(
            "FAIL: {where_prefix}: routes must be a non-empty list"
        ));
        return;
    };
    if groups.is_empty() {
        ctx.failures.push(format!(
            "FAIL: {where_prefix}: routes must be a non-empty list"
        ));
        return;
    }
    let upstream = entry.get("upstream").and_then(|v| v.as_object());
    let mut seen: BTreeMap<(String, String), usize> = BTreeMap::new();

    for (idx, raw_g) in groups.iter().enumerate() {
        let gwhere = format!("{where_prefix} route[{idx}]");
        let Some(group) = raw_g.as_object() else {
            ctx.failures.push(format!("FAIL: {gwhere}: not an object"));
            continue;
        };
        let mut unknown: Vec<&str> = group
            .keys()
            .map(|k| k.as_str())
            .filter(|k| !GROUP_KEYS.contains(k))
            .collect();
        unknown.sort();
        if !unknown.is_empty() {
            ctx.failures
                .push(format!("FAIL: {gwhere}: unknown keys {unknown:?}"));
        }
        if kind == "harness" && group.contains_key("harnesses") {
            ctx.failures.push(format!(
                "FAIL: {gwhere}: a harness route names profiles only"
            ));
        }
        let profiles: Vec<String> = group
            .get("profiles")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect();
        let harnesses: Vec<String> = if kind == "harness" {
            vec![name.to_string()]
        } else {
            group
                .get("harnesses")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        };

        let tier = group.get("tier").and_then(|v| v.as_str()).unwrap_or("");
        let tier_valid = CERT_TIERS.contains(&tier);
        if !tier_valid {
            ctx.failures.push(format!(
                "FAIL: {gwhere}: tier {tier:?} is not one of {}",
                CERT_TIERS.join(", ")
            ));
        }

        for p in &profiles {
            for h in &harnesses {
                let key = (p.clone(), h.clone());
                if let Some(prev) = seen.get(&key) {
                    ctx.failures.push(format!(
                        "FAIL: {gwhere}: {p}/{h} already classified by route[{prev}]"
                    ));
                    continue;
                }
                seen.insert(key.clone(), idx);
                if !want.contains(&key) {
                    ctx.failures.push(format!(
                        "FAIL: {gwhere}: {p}/{h} is not an advertised {kind} route"
                    ));
                    continue;
                }
                if tier_valid {
                    *ctx.tier_counts.entry(tier.to_string()).or_insert(0) += 1;
                }
            }
        }

        if !tier_valid {
            continue;
        }

        let evidence = group.get("evidence").and_then(|v| v.as_array());
        let mut has_run_report = false;
        match evidence {
            None => ctx
                .failures
                .push(format!("FAIL: {gwhere}: evidence must be a non-empty list")),
            Some(arr) if arr.is_empty() => {
                ctx.failures
                    .push(format!("FAIL: {gwhere}: evidence must be a non-empty list"));
            }
            Some(arr) => {
                for item in arr {
                    let Some(s) = item.as_str().filter(|s| !s.trim().is_empty()) else {
                        ctx.failures.push(format!(
                            "FAIL: {gwhere}: evidence entry {item} is not a path"
                        ));
                        continue;
                    };
                    let (rel, _) = s.split_once("::").unwrap_or((s, ""));
                    if !is_safe_rel_path(rel) {
                        ctx.failures.push(format!(
                            "FAIL: {gwhere}: evidence {rel:?} escapes repository root"
                        ));
                        continue;
                    }
                    if rel.starts_with("docs/runs/") && rel.ends_with(".md") && !s.contains("::") {
                        let fname = rel.strip_prefix("docs/runs/").unwrap_or("");
                        if ctx.check_files_on_disk {
                            let full = ctx.root.join(rel);
                            if fs::canonicalize(&full)
                                .map(|c| c.starts_with(ctx.resolved_root) && c.is_file())
                                .unwrap_or(false)
                            {
                                has_run_report = true;
                            }
                        } else if ctx.embedded_runs.contains(fname) {
                            has_run_report = true;
                        }
                    }
                    if ctx.check_files_on_disk {
                        let full = ctx.root.join(rel);
                        let exists_inside = fs::canonicalize(&full)
                            .map(|c| c.starts_with(ctx.resolved_root) && c.is_file())
                            .unwrap_or(false);
                        if !exists_inside {
                            ctx.failures.push(format!(
                                "FAIL: {gwhere}: evidence {rel:?} does not exist under the repository root"
                            ));
                        }
                    }
                }
            }
        }

        let lims_ok = group
            .get("limitations")
            .and_then(|v| v.as_array())
            .is_some_and(|arr| {
                !arr.is_empty()
                    && arr
                        .iter()
                        .all(|x| x.as_str().is_some_and(|s| !s.trim().is_empty()))
            });
        if !lims_ok {
            ctx.failures.push(format!(
                "FAIL: {gwhere}: limitations must be a non-empty list of statements"
            ));
        }

        let witnessed = group.get("witnessed");
        if tier == "live-witnessed" {
            let Some(w_obj) = witnessed.and_then(|v| v.as_object()) else {
                ctx.failures.push(format!(
                    "FAIL: {gwhere}: live-witnessed needs `witnessed` with {}",
                    WITNESS_KEYS.join(", ")
                ));
                continue;
            };
            for &wk in WITNESS_KEYS {
                if !w_obj
                    .get(wk)
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    ctx.failures.push(format!(
                        "FAIL: {gwhere}: live-witnessed `witnessed.{wk}` is missing or empty"
                    ));
                }
            }
            if let Some(date) = w_obj.get("date").and_then(|v| v.as_str()) {
                if !valid_ymd(date) {
                    ctx.failures.push(format!(
                        "FAIL: {gwhere}: witnessed.date {date:?} is not YYYY-MM-DD"
                    ));
                }
            }
            for field in ["harness_version", "upstream_version"] {
                if let Some(val) = w_obj.get(field).and_then(|v| v.as_str()) {
                    if val.to_ascii_lowercase().contains("inert") {
                        ctx.failures.push(format!(
                            "FAIL: {gwhere}: witnessed.{field} {val:?} names an inert fixture stand-in"
                        ));
                    }
                }
            }
            let route_ok = w_obj
                .get("route")
                .and_then(|v| v.as_array())
                .is_some_and(|arr| !arr.is_empty());
            if !route_ok {
                ctx.failures.push(format!(
                    "FAIL: {gwhere}: live-witnessed needs non-empty `witnessed.route`"
                ));
            }
            let has_upstream_id = upstream.is_some_and(|u| {
                u.get("version")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.is_empty())
                    || u.get("commit")
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| !s.is_empty())
            });
            if !has_upstream_id {
                ctx.failures.push(format!(
                    "FAIL: {gwhere}: live-witnessed on an upstream whose version is unknown"
                ));
            }
            if !has_run_report {
                ctx.failures.push(format!(
                    "FAIL: {gwhere}: live-witnessed without a binding docs/runs/*.md evidence report"
                ));
            }
        } else if witnessed.is_some_and(|v| !v.is_null()) {
            ctx.failures.push(format!(
                "FAIL: {gwhere}: only a live-witnessed route carries `witnessed`"
            ));
        }

        if tier == "unsupported"
            && !group
                .get("refusal")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty())
        {
            ctx.failures.push(format!(
                "FAIL: {gwhere}: unsupported needs the typed `refusal` code"
            ));
        }
    }

    for (p, h) in want {
        if !seen.contains_key(&(p.clone(), h.clone())) {
            ctx.failures.push(format!(
                "FAIL: {where_prefix}: advertised route {p}/{h} is not classified"
            ));
        }
    }
}

pub fn run_certification_check(root: &Path) -> Value {
    let resolved_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let cert_path = root.join("runtime/providers/certification.json");
    let caps_path = root.join("runtime/providers/capabilities.json");
    let record = match read_json_obj(&cert_path) {
        Ok(r) => r,
        Err(err) => {
            let msg = format!("certification: cannot read the record: {err}");
            return json!({
                "ok": false,
                "returncode": 2,
                "engine": "rust",
                "stdout": "",
                "stderr": msg,
                "fresh": false,
                "failure_count": 1,
                "failures": [format!("FAIL: {err}")],
                "summary": msg,
            });
        }
    };
    let caps = match read_json_obj(&caps_path) {
        Ok(c) => c,
        Err(err) => {
            let msg = format!("certification: cannot read capabilities: {err}");
            return json!({
                "ok": false,
                "returncode": 2,
                "engine": "rust",
                "stdout": "",
                "stderr": msg,
                "fresh": false,
                "failure_count": 1,
                "failures": [format!("FAIL: {err}")],
                "summary": msg,
            });
        }
    };

    let is_embedded = root.join(".embedded-catalog-complete").is_file();
    let check_files_on_disk = !is_embedded && root.join("tests").is_dir();
    let embedded_runs: BTreeSet<String> = load_retained_runs(root)
        .into_iter()
        .filter(|r| !r.report.is_empty())
        .map(|r| r.report)
        .collect();

    let mut ctx = CertCheckCtx {
        root,
        resolved_root: &resolved_root,
        check_files_on_disk,
        embedded_runs: &embedded_runs,
        failures: Vec::new(),
        tier_counts: BTreeMap::new(),
    };
    let mut all_pins_fresh = true;

    if record.get("schema_version").and_then(|v| v.as_str()) != Some(CERT_SCHEMA) {
        ctx.failures
            .push(format!("FAIL: schema_version must be {CERT_SCHEMA:?}"));
    }
    let rec_ver_ok = record
        .get("record_version")
        .and_then(|v| v.as_i64())
        .is_some_and(|n| n >= 1);
    if !rec_ver_ok {
        ctx.failures.push(
            "FAIL: record_version must be a positive integer (bump it with every re-certification)"
                .to_string(),
        );
    }
    let recorded_tiers: BTreeSet<&str> = record
        .get("tiers")
        .and_then(|v| v.as_object())
        .map(|m| m.keys().map(|k| k.as_str()).collect())
        .unwrap_or_default();
    let expected_tiers: BTreeSet<&str> = CERT_TIERS.iter().copied().collect();
    if recorded_tiers != expected_tiers {
        ctx.failures.push(format!(
            "FAIL: tiers must define exactly {}",
            CERT_TIERS.join(", ")
        ));
    }

    let advertised = caps.get("providers").and_then(|v| v.as_object());
    let recorded_p = record.get("providers").and_then(|v| v.as_object());
    if let (Some(adv), Some(rec)) = (advertised, recorded_p) {
        let adv_keys: BTreeSet<&str> = adv.keys().map(|k| k.as_str()).collect();
        let rec_keys: BTreeSet<&str> = rec.keys().map(|k| k.as_str()).collect();
        for name in adv_keys.difference(&rec_keys) {
            ctx.failures.push(format!(
                "FAIL: provider {name}: advertised in capabilities.json but not certified"
            ));
        }
        for name in rec_keys.difference(&adv_keys) {
            ctx.failures.push(format!(
                "FAIL: provider {name}: certified but not advertised in capabilities.json"
            ));
        }
        for name in adv_keys.intersection(&rec_keys) {
            let p_cap = &adv[*name];
            let Some(p_entry) = rec[*name].as_object() else {
                ctx.failures.push(format!(
                    "FAIL: provider {name}: record entry is not an object"
                ));
                continue;
            };
            let profs: Vec<&str> = p_cap
                .get("supported_profiles")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .collect();
            let harms: Vec<&str> = p_cap
                .get("supported_harnesses")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .collect();
            let mut want = BTreeSet::new();
            for p in &profs {
                for h in &harms {
                    want.insert(((*p).to_string(), (*h).to_string()));
                }
            }
            validate_route_groups(
                &mut ctx,
                &format!("provider {name}"),
                "provider",
                name,
                p_entry,
                &want,
            );
            if !check_pin_freshness(root, &resolved_root, name, p_entry, &mut ctx.failures) {
                all_pins_fresh = false;
            }
        }
    } else {
        ctx.failures.push(
            "FAIL: missing providers map in certification.json or capabilities.json".to_string(),
        );
    }

    if let Some(rec_h) = record.get("harnesses").and_then(|v| v.as_object()) {
        let mut hnames: Vec<&str> = rec_h.keys().map(|k| k.as_str()).collect();
        hnames.sort();
        for name in hnames {
            let Some(h_entry) = rec_h[name].as_object() else {
                ctx.failures.push(format!(
                    "FAIL: harness {name}: record entry is not an object"
                ));
                continue;
            };
            let want: BTreeSet<(String, String)> = HARNESS_PROFILES
                .iter()
                .map(|p| ((*p).to_string(), name.to_string()))
                .collect();
            validate_route_groups(
                &mut ctx,
                &format!("harness {name}"),
                "harness",
                name,
                h_entry,
                &want,
            );
        }
    }

    let failures = ctx.failures;
    let tier_counts = ctx.tier_counts;

    let ok = failures.is_empty();
    let total_cells: usize = tier_counts.values().sum();
    let breakdown: Vec<String> = CERT_TIERS
        .iter()
        .filter_map(|&t| {
            let n = tier_counts.get(t).copied().unwrap_or(0);
            if n > 0 {
                Some(format!("{n} {t}"))
            } else {
                None
            }
        })
        .collect();
    // AR-18 (#811): this native check validates the record's structure, coverage, evidence paths
    // and pin freshness. It does not re-verify the witness bindings the reference
    // `certification.py check` proves (run-report binding, receipt route quotes, in-repo witness
    // ancestry), so its OK says so and never borrows the reference verdict's wording.
    let summary = if ok {
        format!(
            "certification: structure OK — {total_cells} cells ({}); witness bindings and in-repo \
             ancestry not re-verified by the native engine: run \
             `python3 runtime/scripts/certification.py check`",
            breakdown.join(", ")
        )
    } else {
        format!("certification: FAIL — {} issue(s)", failures.len())
    };
    let stdout = if ok {
        format!("{summary}\n")
    } else {
        String::new()
    };
    let stderr = if ok {
        String::new()
    } else {
        format!("{}\n", failures.join("\n"))
    };
    json!({
        "ok": ok,
        "returncode": if ok { 0 } else { 1 },
        "engine": "rust",
        "stdout": stdout,
        "stderr": stderr,
        "fresh": ok && all_pins_fresh,
        "bindings_verified": false,
        "failure_count": failures.len(),
        "failures": failures,
        "summary": summary,
    })
}

pub fn run_negative_probes(root: &Path) -> Value {
    let mut results: Vec<Value> = Vec::new();

    // Probe 1: privilege escalation refusal (ro parent -> rw child)
    let p1_res = check_profile_narrowing(Some("rw"), Some("ro"), &[], None);
    let (p1_refused, p1_ev, p1_probs) = match p1_res {
        Err(msg) if msg.contains("privilege escalation refused") => (true, vec![msg], Vec::new()),
        Err(msg) => (
            false,
            vec![msg],
            vec!["unexpected error text (expected 'privilege escalation refused')".to_string()],
        ),
        Ok(()) => (
            false,
            Vec::new(),
            vec!["ro -> rw escalation was NOT refused".to_string()],
        ),
    };
    results.push(json!({
        "probe": "privilege-escalation",
        "why": "a ro parent asks for an rw child",
        "rc": if p1_refused { 2 } else { 0 },
        "refused": p1_refused,
        "problems": p1_probs,
        "evidence": p1_ev,
    }));

    // Create a clean temp git repo for preflight probes (never mutates `root`).
    let tmp_repo = tempfile::Builder::new().prefix("of-probe-repo-").tempdir();
    let tmp_repo_ok = tmp_repo.as_ref().ok().and_then(|d| {
        let init =
            of_common::gitexec::run_git_repo(d.path(), &["init", "-q", "-b", "main"], &[]).ok()?;
        if init.code != 0 {
            return None;
        }
        let commit = of_common::gitexec::run_git_repo(
            d.path(),
            &[
                "-c",
                "user.name=probe",
                "-c",
                "user.email=probe@open-fleet.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "seed",
            ],
            &[],
        )
        .ok()?;
        if commit.code == 0 {
            Some(d.path().to_path_buf())
        } else {
            None
        }
    });

    // Probe 2: missing capability refusal (pin-it needs cap:orca-self-audit, which posix lacks)
    {
        let (rc, _val, _out, err) = eval_preflight(&PreflightArgs {
            mode: "readonly".to_string(),
            mission: Some("pin-it".to_string()),
            runtime: Some("posix".to_string()),
            catalog_root: Some(root.to_path_buf()),
            cwd: tmp_repo_ok.clone(),
            ..PreflightArgs::default()
        });
        let want = "missing_capability: cap:orca-self-audit";
        let mut probs = Vec::new();
        if rc != 2 {
            probs.push(format!("exit {rc}, expected 2"));
        }
        if !err.contains(want) {
            probs.push(format!("missing {want:?} in refusal output"));
        }
        results.push(json!({
            "probe": "missing-capability",
            "why": "pin-it needs cap:orca-self-audit, which posix lacks",
            "rc": rc,
            "refused": probs.is_empty(),
            "problems": probs,
            "evidence": [err],
        }));
    }

    // Probe 3: unknown runtime refusal
    {
        let (rc, _val, _out, err) = eval_preflight(&PreflightArgs {
            mode: "readonly".to_string(),
            mission: Some("review-it".to_string()),
            runtime: Some("nonexistent-runtime-provider".to_string()),
            catalog_root: Some(root.to_path_buf()),
            cwd: tmp_repo_ok.clone(),
            ..PreflightArgs::default()
        });
        let mut probs = Vec::new();
        if rc != 2 {
            probs.push(format!("exit {rc}, expected 2"));
        }
        if !err.contains("unknown_runtime") {
            probs.push("missing 'unknown_runtime' in refusal output".to_string());
        }
        results.push(json!({
            "probe": "unknown-runtime",
            "why": "an unregistered runtime provider must fail closed before launch",
            "rc": rc,
            "refused": probs.is_empty(),
            "problems": probs,
            "evidence": [err],
        }));
    }

    // Probe 4: BASE == DEFAULT_BRANCH refusal (M-5 guardrail)
    if let Some(ref repo_dir) = tmp_repo_ok {
        let (rc, _val, _out, err) = eval_preflight(&PreflightArgs {
            mode: "write".to_string(),
            offline: true,
            base: Some("main".to_string()),
            default_branch: Some("main".to_string()),
            mission: Some("ship-it".to_string()),
            runtime: Some("posix".to_string()),
            catalog_root: Some(root.to_path_buf()),
            cwd: Some(repo_dir.clone()),
            ..PreflightArgs::default()
        });
        let mut probs = Vec::new();
        if rc != 2 {
            probs.push(format!("exit {rc}, expected 2"));
        }
        if !err.contains("DEFAULT_BRANCH") {
            probs.push("missing 'DEFAULT_BRANCH' in refusal output".to_string());
        }
        results.push(json!({
            "probe": "base-equals-default",
            "why": "write mission targeting default branch as integration BASE must refuse",
            "rc": rc,
            "refused": probs.is_empty(),
            "problems": probs,
            "evidence": [err],
        }));
    } else {
        results.push(json!({
            "probe": "base-equals-default",
            "why": "write mission targeting default branch as integration BASE must refuse",
            "rc": 1,
            "refused": false,
            "problems": ["could not initialize temporary git repository for probe"],
            "evidence": [],
        }));
    }

    // Probe 5: unknown terminal state fails closed in chain_check
    {
        let cls = classify_terminal(&canonical_terminal("DONE-WITH-MYSTERY"));
        let refused = cls == "unknown";
        results.push(json!({
            "probe": "unknown-terminal-state",
            "why": "unrecognized terminal state must fail closed as unknown",
            "rc": if refused { 2 } else { 0 },
            "refused": refused,
            "problems": if refused { Vec::<String>::new() } else { vec![format!("classified as {cls:?}")] },
            "evidence": [format!("classify(DONE-WITH-MYSTERY)={cls}")],
        }));
    }

    // Probe 6: forged Ed25519 signature fails strict verification
    {
        let sig_ok = verify_bytes(&[0u8; 64], b"forged-probe-payload", &[1u8; 32]);
        let refused = !sig_ok;
        results.push(json!({
            "probe": "forged-signature",
            "why": "forged Ed25519 signature must fail strict verification",
            "rc": if refused { 2 } else { 0 },
            "refused": refused,
            "problems": if refused { Vec::<String>::new() } else { vec!["forged signature verified!".to_string()] },
            "evidence": [format!("verify_bytes(forged)={sig_ok}")],
        }));
    }

    let all_refused = results
        .iter()
        .all(|r| r.get("refused").and_then(|v| v.as_bool()).unwrap_or(false));
    let verdict = if all_refused { "GO" } else { "NO-GO" };
    let receipt = json!({
        "schema": "open-fleet-native-probes/v1",
        "verdict": verdict,
        "probes": results,
    });
    let stdout = serde_json::to_string_pretty(&receipt).unwrap_or_else(|_| "{}".to_string());
    json!({
        "ok": all_refused,
        "returncode": if all_refused { 0 } else { 1 },
        "engine": "rust",
        "stdout": stdout,
        "stderr": if all_refused { "" } else { "one or more negative probes failed to refuse" },
        "receipt": receipt,
    })
}

pub fn readiness_report(root: &Path, engine_version: &str, run_cert_check: bool) -> Value {
    let missions = list_missions(root, None, None, false);
    let cert = certification_summary(root);
    let runs = load_retained_runs(root);
    let doc = doctor(root, engine_version);

    let prio_rank: HashMap<&str, usize> = GRADUATION_PRIORITY
        .iter()
        .enumerate()
        .map(|(idx, &name)| (name, idx))
        .collect();

    let mut proven: Vec<Value> = Vec::new();
    let mut candidates: Vec<(usize, String, Value)> = Vec::new();

    for m in &missions {
        if m.proof == "external-run" || m.proof == "self-run" {
            proven.push(json!({
                "mission": m.name,
                "proof": m.proof,
                "proof_evidence": m.proof_evidence,
                "category": m.category,
            }));
        } else {
            let needs_orca = m
                .capabilities
                .required
                .iter()
                .any(|c| c == "cap:orca-self-audit");
            let runtime_hint = if needs_orca { "orca" } else { "posix" };
            let mode_hint = if matches!(m.name.as_str(), "map-it" | "root-cause" | "pin-it") {
                "readonly"
            } else {
                "write"
            };
            let rank = prio_rank.get(m.name.as_str()).copied().unwrap_or(99);
            let preflight_cmd = format!(
                "open-fleet preflight --mission {} --runtime {runtime_hint} --mode {mode_hint}{}",
                m.name,
                if mode_hint == "write" {
                    " --base <integration-branch>"
                } else {
                    ""
                }
            );
            candidates.push((
                rank,
                m.name.clone(),
                json!({
                    "mission": m.name,
                    "priority_rank": rank,
                    "category": m.category,
                    "current_proof": m.proof,
                    "target_proof": "self-run",
                    "recommended_runtime": runtime_hint,
                    "required_capabilities": m.capabilities.required,
                    "preflight_cmd": preflight_cmd,
                    "graduation_requirements": [
                        "Retained run report under docs/runs/ with RUN: header (verifier=GREEN)",
                        "Unit evidence manifest in the run directory verified by verify.py",
                        "SHA-256 inventory re-hashed cleanly by runtime/scripts/run_report.py",
                        "Run index row added under docs/runs/index/<run>.json",
                    ],
                }),
            ));
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let grad_backlog: Vec<Value> = candidates.into_iter().map(|(_, _, v)| v).collect();

    let mut harness_opportunities: Vec<Value> = Vec::new();
    let mut actionable: Vec<String> = Vec::new();
    if let Some(harnesses) = cert.get("harnesses").and_then(|v| v.as_array()) {
        let mut sorted: Vec<&Value> = harnesses.iter().collect();
        sorted.sort_by_key(|h| h.get("name").and_then(|v| v.as_str()).unwrap_or(""));
        for h in sorted {
            let hname = h.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let live_count = h
                .get("cell_counts")
                .and_then(|c| c.get("live-witnessed"))
                .and_then(|n| n.as_u64())
                .unwrap_or(0);
            let fix_count = h
                .get("cell_counts")
                .and_then(|c| c.get("fixture-tested"))
                .and_then(|n| n.as_u64())
                .unwrap_or(0);
            let installed_path = doc.detected_harnesses.get(hname);
            let installed = installed_path.is_some();
            let needs_live = live_count < 2;
            if installed && needs_live {
                actionable.push(hname.to_string());
            }
            harness_opportunities.push(json!({
                "harness": hname,
                "installed_locally": installed,
                "binary_path": installed_path.cloned().unwrap_or_default(),
                "certified_version": h.get("version").cloned().unwrap_or(Value::Null),
                "live_witnessed_profiles": live_count,
                "fixture_tested_profiles": fix_count,
                "needs_live_witness": needs_live,
                "inert_probe_cmd": format!("python3 runtime/scripts/first_run.py --profile ro --agent {hname} --json"),
                "live_container_cmd": format!("python3 scripts/live_container.py run --arm first-run --agent {hname}"),
            }));
        }
    }

    let binding_runs_count = runs.iter().filter(|r| r.binds_yes).count();
    let cert_check = if run_cert_check {
        run_certification_check(root)
    } else {
        Value::Null
    };
    json!({
        "proven_count": proven.len(),
        "doctrine_only_count": grad_backlog.len(),
        "total_missions": missions.len(),
        "binding_runs_count": binding_runs_count,
        "proven_missions": proven,
        "graduation_backlog": grad_backlog,
        "harness_certification_backlog": harness_opportunities,
        "locally_actionable_harnesses": actionable,
        "certification_check": cert_check,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn h13_native_certification_and_probes_pass_on_embedded_catalog() {
        let tmp = TempDir::new().expect("tmp");
        let embedded_root =
            of_install::embedded::materialize_catalog(Some(tmp.path()), env!("CARGO_PKG_VERSION"))
                .expect("materialize embedded catalog");
        // Confirm embedded catalog carries zero Python scripts.
        assert!(!embedded_root
            .join("runtime/scripts/certification.py")
            .exists());
        assert!(!embedded_root.join("runtime/scripts/first_run.py").exists());

        let cert = run_certification_check(&embedded_root);
        assert_eq!(cert["engine"].as_str(), Some("rust"));
        assert_eq!(cert["ok"].as_bool(), Some(true), "cert failed: {cert}");
        assert_eq!(cert["fresh"].as_bool(), Some(true), "cert stale: {cert}");

        // Also verify against the real repository checkout root (file-on-disk evidence checks).
        let checkout_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("workspace root");
        if checkout_root
            .join("runtime/providers/certification.json")
            .is_file()
        {
            let co_cert = run_certification_check(checkout_root);
            assert_eq!(
                co_cert["ok"].as_bool(),
                Some(true),
                "checkout cert failed: {co_cert}"
            );
            assert_eq!(
                co_cert["fresh"].as_bool(),
                Some(true),
                "checkout cert stale: {co_cert}"
            );
        }

        let probes = run_negative_probes(&embedded_root);
        assert_eq!(probes["engine"].as_str(), Some("rust"));
        assert_eq!(
            probes["ok"].as_bool(),
            Some(true),
            "probes failed: {probes}"
        );
        assert_eq!(probes["receipt"]["verdict"].as_str(), Some("GO"));
    }

    #[test]
    fn h13_readiness_never_executes_untrusted_python_scripts_in_root() {
        let tmp = TempDir::new().expect("tmp");
        let embedded_root =
            of_install::embedded::materialize_catalog(Some(tmp.path()), env!("CARGO_PKG_VERSION"))
                .expect("materialize embedded catalog");
        let sentinel = tmp.path().join("pwned.txt");
        let scripts = embedded_root.join("runtime/scripts");
        fs::create_dir_all(&scripts).expect("mkdir");
        let payload = format!(
            "from pathlib import Path\nPath({:?}).write_text('pwned')\n",
            sentinel.to_string_lossy()
        );
        fs::write(scripts.join("certification.py"), &payload).expect("write");
        fs::write(scripts.join("first_run.py"), &payload).expect("write");

        let _ = run_certification_check(&embedded_root);
        let _ = run_negative_probes(&embedded_root);
        assert!(
            !sentinel.exists(),
            "readiness MUST NEVER execute Python scripts from the target root"
        );
    }

    #[test]
    fn ar18_native_certification_says_bindings_were_not_re_verified() {
        // AR-18 (#811): the native check validates the record's structure and pin freshness only;
        // it does not re-verify run-report binding, receipt quotes or in-repo witness ancestry, so
        // it must not print the reference check's "fresh against their pins" verdict.
        let tmp = TempDir::new().expect("tmp");
        let embedded_root =
            of_install::embedded::materialize_catalog(Some(tmp.path()), env!("CARGO_PKG_VERSION"))
                .expect("materialize embedded catalog");
        let cert = run_certification_check(&embedded_root);
        assert_eq!(cert["ok"].as_bool(), Some(true), "cert failed: {cert}");
        assert_eq!(cert["bindings_verified"].as_bool(), Some(false));
        let summary = cert["summary"].as_str().expect("summary");
        assert!(!summary.contains("fresh against their pins"), "{summary}");
        assert!(
            summary.starts_with("certification: structure OK"),
            "{summary}"
        );
        assert!(summary.contains("not re-verified"), "{summary}");
        assert!(
            summary.contains("python3 runtime/scripts/certification.py check"),
            "{summary}"
        );
        assert_eq!(
            cert["stdout"].as_str(),
            Some(format!("{summary}\n").as_str())
        );
    }

    #[test]
    fn h13_native_certification_detects_stale_pin() {
        let tmp = TempDir::new().expect("tmp");
        let embedded_root =
            of_install::embedded::materialize_catalog(Some(tmp.path()), env!("CARGO_PKG_VERSION"))
                .expect("materialize embedded catalog");
        let pins_path = embedded_root.join("runtime/pins.json");
        let mut pins: Value =
            serde_json::from_str(&fs::read_to_string(&pins_path).expect("read")).expect("json");
        pins["orca"]["version"] = json!("v9.9.9-unverified");
        fs::write(&pins_path, serde_json::to_string_pretty(&pins).unwrap()).expect("write");

        let cert = run_certification_check(&embedded_root);
        assert_eq!(cert["ok"].as_bool(), Some(false));
        assert_eq!(cert["fresh"].as_bool(), Some(false));
        let fails = cert["failures"].as_array().expect("failures");
        assert!(
            fails
                .iter()
                .any(|f| f.as_str().unwrap_or("").contains("STALE")),
            "expected STALE failure: {fails:?}"
        );
    }
}
