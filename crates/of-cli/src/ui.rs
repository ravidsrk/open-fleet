//! Native zero-Python HTTP + SSE Mission Control server (`open-fleet ui`).
//!
//! Uses only Rust's standard library (`std::net::TcpListener`, `std::thread`)
//! and composes `of-catalog`, `of-floor`, `of-install`, `of-ledgers`,
//! `of-verify`, and `of-mcp` directly in-process — zero Python runtime and
//! zero external HTTP crate dependencies.

use of_catalog::{
    catalog_overview, certification_summary, get_mission, list_missions, load_one_way_doors,
    load_quarantine, load_retained_runs, route_intent,
};
use of_floor::{evaluate as eval_floor, FloorConfig};
use of_install::{
    discover_missions, doctor, embedded, install, which, CatalogSource, InstallConfig,
    HARNESS_PROFILES,
};
use of_mcp::{
    read_decisions_summary, read_workspace_status as mcp_read_workspace_status, OpenFleetMcpServer,
};
use of_verify::ci_check::render_workflow_snippet;
use of_verify::demo::run_negative_control_demo;
use of_verify::dispatch_sign::check_profile_narrowing;
use of_verify::preflight::{evaluate as eval_preflight, PreflightArgs};
use of_verify::quarantine::{catalog_view, load_quarantine as load_strict_quarantine, violations};
use of_verify::readiness::{readiness_report, run_certification_check, run_negative_probes};
use of_verify::sessions::{
    advance_session, approve_gate, benchmark_progressive_savings, build_phase_packet,
    list_sessions, load_session, start_session, AdvanceSessionArgs, ApproveGateArgs,
    StartSessionArgs,
};
use of_verify::solo_review::{review_defaults, run_solo_review, SoloReviewArgs};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_POST_BYTES: usize = 16 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;
const MAX_HEADERS: usize = 64;
const MAX_TOTAL_HEADER_BYTES: usize = 32 * 1024;
const MAX_CONCURRENT_CONNECTIONS: usize = 32;

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(0);

const UI_HARNESS_BINS: &[(&str, &str)] = &[
    ("claude", "claude"),
    ("codex", "codex"),
    ("gemini", "gemini"),
    ("opencode", "opencode"),
    ("omp", "omp"),
    ("pi", "pi"),
    ("jcode", "jcode"),
    ("goose", "goose"),
    ("hermes", "hermes"),
    ("crush", "crush"),
    ("cursor", "cursor"),
    ("antigravity", "agy"),
    ("grok", "grok"),
    ("droid", "droid"),
    ("copilot", "gh"),
    ("windsurf", "windsurf"),
];

#[derive(Debug, Clone)]
pub struct ServerBind {
    pub host: String,
    pub port: u16,
}

pub struct MissionControlApp {
    pub root: PathBuf,
    pub repo: PathBuf,
    pub engine_version: String,
    pub catalog_source: CatalogSource,
    pub csrf_token: String,
    mcp: OpenFleetMcpServer,
    demo_lock: Mutex<()>,
    sse_keepalive_interval: Duration,
    sse_max_ticks: usize,
}

fn generate_csrf_token() -> String {
    let mut hasher = Sha256::new();
    #[cfg(unix)]
    {
        if let Ok(mut f) = fs::File::open("/dev/urandom") {
            let mut buf = [0u8; 32];
            if f.read_exact(&mut buf).is_ok() {
                hasher.update(buf);
            }
        }
    }
    for i in 0u64..8 {
        let rs = RandomState::new();
        let mut h = rs.build_hasher();
        h.write_u64(i);
        hasher.update(h.finish().to_le_bytes());
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.update(nanos.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    hex::encode(hasher.finalize())
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let ha = Sha256::digest(a);
    let hb = Sha256::digest(b);
    let mut diff: u8 = 0;
    for (x, y) in ha.iter().zip(hb.iter()) {
        diff |= x ^ y;
    }
    diff == 0 && a.len() == b.len()
}

fn inject_csrf_meta(raw: &[u8], token: &str) -> Vec<u8> {
    let meta = format!("  <meta name=\"open-fleet-csrf\" content=\"{token}\" />\n");
    let html = String::from_utf8_lossy(raw);
    if let Some(pos) = html.find("</head>") {
        let mut out = String::with_capacity(html.len() + meta.len());
        out.push_str(&html[..pos]);
        out.push_str(&meta);
        out.push_str(&html[pos..]);
        return out.into_bytes();
    }
    let lower = html.to_ascii_lowercase();
    if let Some(pos) = lower.find("</head>") {
        let mut out = String::with_capacity(html.len() + meta.len());
        out.push_str(&html[..pos]);
        out.push_str(&meta);
        out.push_str(&html[pos..]);
        return out.into_bytes();
    }
    raw.to_vec()
}

impl MissionControlApp {
    pub fn new(
        root: PathBuf,
        repo: PathBuf,
        engine_version: String,
        catalog_source: CatalogSource,
    ) -> Self {
        let mcp = OpenFleetMcpServer::new(root.clone(), repo.clone());
        Self {
            root,
            repo,
            engine_version,
            catalog_source,
            csrf_token: generate_csrf_token(),
            mcp,
            demo_lock: Mutex::new(()),
            sse_keepalive_interval: Duration::from_secs(1),
            sse_max_ticks: 2,
        }
    }

    pub fn index_html(&self) -> Vec<u8> {
        let raw = if self.catalog_source == CatalogSource::Checkout {
            let on_disk = self.root.join("open_fleet/ui_assets/index.html");
            fs::read(&on_disk)
                .ok()
                .or_else(|| {
                    embedded::embedded_file("open_fleet/ui_assets/index.html").map(|b| b.to_vec())
                })
                .unwrap_or_else(|| {
                    b"<!doctype html><html><head><title>open-fleet Mission Control</title></head><body><h1>open-fleet Mission Control</h1></body></html>\n".to_vec()
                })
        } else {
            embedded::embedded_file("open_fleet/ui_assets/index.html")
                .map(|b| b.to_vec())
                .unwrap_or_else(|| {
                    b"<!doctype html><html><head><title>open-fleet Mission Control</title></head><body><h1>open-fleet Mission Control</h1></body></html>\n".to_vec()
                })
        };
        inject_csrf_meta(&raw, &self.csrf_token)
    }

    fn enriched_doctor_json(&self) -> Value {
        let rep = doctor(&self.repo, &self.engine_version);
        let mut obj = serde_json::to_value(&rep)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();

        let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
        let orca_bin = if cfg!(target_os = "linux") {
            "orca-ide"
        } else {
            "orca"
        };
        let orca_available = which(orca_bin).is_some() || which("orca").is_some();
        let configured_low = rep.runtime_configured.trim().to_ascii_lowercase();
        let effective_auto = match configured_low.as_str() {
            "" | "auto" => {
                if orca_available {
                    "orca"
                } else {
                    "posix"
                }
            }
            other => other,
        };

        let mut checks: Vec<Value> = Vec::new();
        let mut next_actions: Vec<String> = Vec::new();

        checks.push(json!({
            "id": "engine",
            "status": "ok",
            "detail": format!("open-fleet rust v{} ({})", rep.engine_version, rep.catalog_source),
        }));

        checks.push(json!({
            "id": "git",
            "status": if rep.git_available { "ok" } else { "fail" },
            "detail": rep.git_path.as_deref().unwrap_or("git missing from PATH"),
        }));
        if !rep.git_available {
            next_actions.push("install git and ensure it is on PATH".to_string());
        }

        checks.push(json!({
            "id": "catalog",
            "status": if rep.missions_count > 0 { "ok" } else { "fail" },
            "detail": format!(
                "{} mission(s) ({}, {} embedded files)",
                rep.missions_count, rep.catalog_source, rep.embedded_catalog_files
            ),
        }));

        let rt_status = if configured_low == "orca" && !orca_available {
            "warn"
        } else {
            "ok"
        };
        checks.push(json!({
            "id": "runtime",
            "status": rt_status,
            "detail": format!(
                "configured={} · auto_effective={} · orca={}",
                rep.runtime_configured,
                effective_auto,
                if orca_available { "found" } else { "not installed" }
            ),
        }));

        let q = load_quarantine(&self.root);
        let q_valid = q.get("valid").and_then(Value::as_bool).unwrap_or(false);
        let q_count = q
            .get("quarantined")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        let q_status = if !q_valid {
            "fail"
        } else if q_count > 0 {
            "warn"
        } else {
            "ok"
        };
        let q_detail = if !q_valid {
            q.get("error")
                .and_then(Value::as_str)
                .unwrap_or("invalid runtime/quarantine.json")
                .to_string()
        } else {
            format!("{q_count} quarantined component(s)")
        };
        checks.push(json!({
            "id": "quarantine",
            "status": q_status,
            "detail": q_detail,
        }));

        let mut harnesses: Vec<Value> = Vec::with_capacity(UI_HARNESS_BINS.len());
        let mut installed_names: Vec<&str> = Vec::new();
        for &(name, bin) in UI_HARNESS_BINS {
            let found = rep
                .detected_harnesses
                .get(name)
                .cloned()
                .or_else(|| which(bin).map(|p| p.to_string_lossy().into_owned()));
            let installed = found.is_some();
            if installed {
                installed_names.push(name);
            }
            harnesses.push(json!({
                "name": name,
                "binary": bin,
                "installed": installed,
                "path": found.unwrap_or_default(),
            }));
        }
        checks.push(json!({
            "id": "harnesses",
            "status": if installed_names.is_empty() { "warn" } else { "ok" },
            "detail": if installed_names.is_empty() {
                "no coding-agent CLI found on PATH (standalone verifier & UI still work)".to_string()
            } else {
                format!("detected: {}", installed_names.join(", "))
            },
        }));

        let hooks_ok = rep.claude_floor_hook_wired && rep.claude_deny_hook_wired;
        let claude_present = installed_names.contains(&"claude");
        let hook_status = if hooks_ok {
            "ok"
        } else if claude_present {
            "warn"
        } else {
            "info"
        };
        checks.push(json!({
            "id": "claude-hooks",
            "status": hook_status,
            "detail": format!(
                "floor-guard {} · deny-hook {}",
                if rep.claude_floor_hook_wired { "wired" } else { "not wired" },
                if rep.claude_deny_hook_wired { "wired" } else { "not wired" }
            ),
        }));
        if !hooks_ok {
            next_actions.push("open-fleet init --harness claude --with-hooks".to_string());
        }

        let overall = if checks.iter().any(|c| c["status"] == "fail") {
            "fail"
        } else if checks.iter().any(|c| c["status"] == "warn") {
            "warn"
        } else {
            "ok"
        };

        obj.insert("overall".to_string(), json!(overall));
        obj.insert("platform".to_string(), json!(platform));
        obj.insert(
            "runtime".to_string(),
            json!({
                "configured": rep.runtime_configured,
                "effective_auto": effective_auto,
                "orca_available": orca_available,
                "git_available": rep.git_available,
            }),
        );
        obj.insert("checks".to_string(), Value::Array(checks));
        obj.insert("harnesses".to_string(), Value::Array(harnesses));
        obj.insert("next_actions".to_string(), json!(next_actions));

        Value::Object(obj)
    }

    fn run_native_first_run(&self, profile: &str) -> Value {
        let start = Instant::now();
        let mut checks: Vec<Value> = Vec::new();

        // Prepare an isolated ephemeral temp git repository so first-run works
        // cleanly even when `--repo` is an empty non-git directory.
        let tmp_repo = tempfile::Builder::new()
            .prefix("of-first-run-")
            .tempdir()
            .ok();
        let tmp_git_dir = tmp_repo.as_ref().and_then(|d| {
            let init =
                of_common::gitexec::run_git_repo(d.path(), &["init", "-q", "-b", "main"], &[])
                    .ok()?;
            if init.code != 0 {
                return None;
            }
            let commit = of_common::gitexec::run_git_repo(
                d.path(),
                &[
                    "-c",
                    "user.name=open-fleet",
                    "-c",
                    "user.email=witness@open-fleet.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-q",
                    "--allow-empty",
                    "-m",
                    "first-run witness seed",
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

        // 1. Standalone posix preflight check (review-it readonly)
        let (pf_code, _pf_val, pf_out, pf_err) = eval_preflight(&PreflightArgs {
            mode: "readonly".to_string(),
            mission: Some("review-it".to_string()),
            runtime: Some("posix".to_string()),
            catalog_root: Some(self.root.clone()),
            cwd: tmp_git_dir.clone().or_else(|| Some(self.repo.clone())),
            ..PreflightArgs::default()
        });
        checks.push(json!({
            "id": "preflight-posix-readonly",
            "ok": pf_code == 0,
            "returncode": pf_code,
            "detail": if pf_code == 0 { pf_out } else { pf_err },
        }));

        // 2. Quarantine deny-list validation
        let (q_entries, q_errors, q_present) = load_strict_quarantine(&self.root);
        let q_ok = if !q_errors.is_empty() || !q_present {
            false
        } else {
            catalog_view(&self.root)
                .map(|mut v| {
                    v.missions.clear();
                    violations(&q_entries, &v).is_empty()
                })
                .unwrap_or(false)
        };
        checks.push(json!({
            "id": "quarantine",
            "ok": q_ok,
            "detail": if q_ok {
                "catalog quarantine check passed".to_string()
            } else if !q_present {
                "runtime/quarantine.json not found — failing closed".to_string()
            } else {
                format!("quarantine errors: {}", q_errors.join("; "))
            },
        }));

        // 3. Monotonic profile narrowing policy check
        let same_ok = check_profile_narrowing(Some(profile), Some(profile), &[], None).is_ok();
        let esc_refused = check_profile_narrowing(Some("rw"), Some("ro"), &[], None).is_err();
        let profile_ok = same_ok && esc_refused;
        checks.push(json!({
            "id": "profile-policy",
            "ok": profile_ok,
            "detail": format!("profile={profile} accepted={same_ok}, ro->rw escalation refused={esc_refused}"),
        }));

        // 4. Native negative safety probes
        let probes = run_negative_probes(&self.root);
        let probes_ok = probes.get("ok").and_then(Value::as_bool).unwrap_or(false);
        checks.push(json!({
            "id": "negative-probes",
            "ok": probes_ok,
            "detail": probes["receipt"]["verdict"].as_str().unwrap_or("NO-GO"),
        }));

        // 5. Certification record structure & pin freshness. The native check does not
        // re-verify witness bindings (AR-18): its summary says so, and the entry carries
        // `bindings_verified: false` so a GO here is never read as the reference check's.
        let cert = run_certification_check(&self.root);
        let cert_ok = cert.get("ok").and_then(Value::as_bool).unwrap_or(false)
            && cert.get("fresh").and_then(Value::as_bool).unwrap_or(false);
        checks.push(json!({
            "id": "certification",
            "ok": cert_ok,
            "detail": cert["summary"].as_str().unwrap_or(""),
            "bindings_verified": cert.get("bindings_verified").and_then(Value::as_bool).unwrap_or(false),
        }));

        let all_ok = checks
            .iter()
            .all(|c| c.get("ok").and_then(Value::as_bool).unwrap_or(false));
        let elapsed_s = (start.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
        let verdict = if all_ok { "GO" } else { "NO-GO" };
        let receipt = json!({
            "schema": "open-fleet-native-first-run/v1",
            "engine": "rust",
            "verdict": verdict,
            "route": "posix",
            "profile": profile,
            "elapsed_s": elapsed_s,
            "checks": checks,
        });
        let stdout = serde_json::to_string_pretty(&receipt).unwrap_or_else(|_| "{}".to_string());
        let stderr = if all_ok {
            ""
        } else {
            "one or more standalone first-run checks failed"
        };
        json!({
            "ok": all_ok,
            "returncode": if all_ok { 0 } else { 1 },
            "engine": "rust",
            "receipt": receipt,
            "stdout": stdout,
            "stderr": stderr,
        })
    }

    fn read_decisions_summary(&self, limit: usize) -> Value {
        read_decisions_summary(&self.repo, limit)
    }

    fn workspace_status(&self) -> Value {
        read_workspace_status(&self.repo, None)
    }

    fn build_mcp_snippet(&self, host: &str, runtime: &str) -> Value {
        build_mcp_snippet(host, runtime)
    }

    pub fn handle_get(
        &self,
        path: &str,
        query: &HashMap<String, String>,
    ) -> (u16, &'static str, Vec<u8>) {
        if path == "/" || path == "/index.html" {
            return (200, "text/html; charset=utf-8", self.index_html());
        }
        if path == "/api/health" {
            return json_resp(
                200,
                &json!({
                    "ok": true,
                    "engine": "rust",
                    "version": self.engine_version,
                    "root": self.root.to_string_lossy(),
                    "repo": self.repo.to_string_lossy(),
                }),
            );
        }
        if path == "/api/overview" {
            let tools: Vec<Value> = self
                .mcp
                .tool_definitions()
                .into_iter()
                .map(|t| {
                    json!({
                        "name": t.get("name").cloned().unwrap_or(Value::Null),
                        "description": t.get("description").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect();
            return json_resp(
                200,
                &json!({
                    "catalog": catalog_overview(&self.root),
                    "doctor": self.enriched_doctor_json(),
                    "workspace": self.workspace_status(),
                    "git": review_defaults(&self.repo),
                    "one_way_doors": load_one_way_doors(&self.root),
                    "mcp_tools": tools,
                    "mcp_resources": self.mcp.resource_definitions(),
                }),
            );
        }
        if path == "/api/doctor" {
            return json_resp(200, &self.enriched_doctor_json());
        }
        if path == "/api/missions" {
            let proof = query
                .get("proof")
                .map(|s| s.as_str())
                .filter(|s| !s.is_empty());
            let category = query
                .get("category")
                .map(|s| s.as_str())
                .filter(|s| !s.is_empty());
            let missions = list_missions(&self.root, proof, category, false);
            return json_resp(200, &json!({"missions": missions}));
        }
        if let Some(raw_name) = path.strip_prefix("/api/missions/") {
            let name = percent_decode(raw_name).trim().to_string();
            return match get_mission(&self.root, &name) {
                Some(m) => json_resp(200, &serde_json::to_value(m).unwrap_or_else(|_| json!({}))),
                None => json_resp(404, &json!({"error": format!("unknown mission: {name}")})),
            };
        }
        if path == "/api/route" {
            let goal = query.get("q").map(|s| s.as_str()).unwrap_or("");
            let top_k = query
                .get("top")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(5)
                .clamp(1, 10);
            let res = route_intent(&self.root, goal, top_k);
            return json_resp(
                200,
                &serde_json::to_value(res).unwrap_or_else(|_| json!({})),
            );
        }
        if path == "/api/certification" {
            return json_resp(200, &certification_summary(&self.root));
        }
        if path == "/api/runs" {
            return json_resp(200, &json!({"runs": load_retained_runs(&self.root)}));
        }
        if path == "/api/state" {
            return json_resp(200, &self.workspace_status());
        }
        if path == "/api/decisions" {
            return json_resp(200, &self.read_decisions_summary(100));
        }
        if path == "/api/sessions" {
            return json_resp(
                200,
                &json!({
                    "sessions": list_sessions(&self.repo, None),
                    "benchmark": benchmark_progressive_savings(&self.root),
                }),
            );
        }
        if let Some(raw_sid) = path.strip_prefix("/api/sessions/") {
            let sid = percent_decode(raw_sid).trim().to_string();
            return match load_session(&sid, &self.repo, None) {
                Ok(st) => {
                    let pkt = build_phase_packet(&st, &self.root);
                    json_resp(200, &json!({"session": st, "packet": pkt}))
                }
                Err(err) => json_resp(404, &json!({"error": err})),
            };
        }
        if path == "/api/readiness" {
            return json_resp(
                200,
                &readiness_report(&self.root, &self.engine_version, false),
            );
        }
        if path == "/api/ci-workflow" {
            let base = query.get("base").map(|s| s.as_str()).unwrap_or("main");
            let inc_manifest = query
                .get("manifest")
                .map(|s| matches!(s.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false);
            return json_resp(
                200,
                &json!({
                    "action_path": ".github/actions/open-fleet-verify/action.yml",
                    "workflow_yaml": render_workflow_snippet(base, inc_manifest),
                }),
            );
        }
        if path == "/api/setup/preview" {
            let host = query.get("host").map(|s| s.as_str()).unwrap_or("claude");
            let runtime = query.get("runtime").map(|s| s.as_str()).unwrap_or("auto");
            let Some(profile) = HARNESS_PROFILES.iter().find(|p| p.id == host) else {
                return json_resp(400, &json!({"error": format!("unknown host: {host}")}));
            };
            let runtime_clean = match runtime {
                "auto" | "posix" | "orca" | "overstory" | "t3code" | "superset" | "worktrunk" => {
                    runtime
                }
                _ => "auto",
            };
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            let preview = match install(&InstallConfig {
                harness: host.to_string(),
                scope: "user".to_string(),
                mode: "symlink".to_string(),
                home,
                repo: self.repo.clone(),
                with_hooks: profile.supports_hooks,
                floor_only: false,
                dry_run: true,
                json: true,
            }) {
                Ok(rep) => {
                    let missions = discover_missions(Path::new(&rep.catalog_root));
                    let mut actions: Vec<String> = Vec::new();
                    for t in &rep.targets {
                        for m in &missions {
                            actions.push(format!(
                                "{} {}/skills/{m} -> {}/{m}",
                                rep.mode, rep.catalog_root, t.skills_dir
                            ));
                        }
                        if t.hook_wired {
                            actions.push(format!(
                                "wire floor & deny hooks -> {}",
                                t.settings_path
                                    .as_deref()
                                    .unwrap_or(".claude/settings.json")
                            ));
                        }
                    }
                    let mut val = serde_json::to_value(rep).unwrap_or_else(|_| json!({}));
                    if let Some(map) = val.as_object_mut() {
                        map.insert("actions".to_string(), json!(actions));
                    }
                    val
                }
                Err(err) => json!({"error": err, "targets": [], "actions": []}),
            };
            let cli_cmd = if profile.supports_hooks {
                format!("open-fleet init --harness {host} --with-hooks")
            } else {
                format!("open-fleet init --harness {host}")
            };
            return json_resp(
                200,
                &json!({
                    "host": host,
                    "profile": {
                        "id": profile.id,
                        "label": profile.label,
                        "skills_rel": profile.skills_rel,
                        "mcp_rel": profile.mcp_rel,
                        "supports_hooks": profile.supports_hooks,
                        "invocation": profile.invocation,
                    },
                    "runtime": runtime_clean,
                    "cli_command": cli_cmd,
                    "mcp": self.build_mcp_snippet(host, runtime_clean),
                    "preview": preview,
                }),
            );
        }
        json_resp(404, &json!({"error": format!("not found: {path}")}))
    }

    pub fn handle_post(&self, path: &str, body: &[u8]) -> (u16, &'static str, Vec<u8>) {
        if body.len() > MAX_POST_BYTES {
            return json_resp(413, &json!({"error": "request body too large"}));
        }
        let payload: Map<String, Value> = if body.iter().all(|b| b.is_ascii_whitespace()) {
            Map::new()
        } else {
            match serde_json::from_slice::<Value>(body) {
                Ok(Value::Object(map)) => map,
                Ok(_) => return json_resp(400, &json!({"error": "JSON body must be an object"})),
                Err(_) => return json_resp(400, &json!({"error": "invalid JSON body"})),
            }
        };

        let get_str = |k: &str| -> String {
            payload
                .get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string()
        };

        if path == "/api/route" {
            let goal = get_str("goal");
            let top_k = payload
                .get("top_k")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(5)
                .clamp(1, 10);
            let res = route_intent(&self.root, &goal, top_k);
            return json_resp(
                200,
                &serde_json::to_value(res).unwrap_or_else(|_| json!({})),
            );
        }

        if path == "/api/demo/negative-control" {
            let Ok(_guard) = self.demo_lock.try_lock() else {
                return json_resp(
                    429,
                    &json!({"error": "a verification demo is already running"}),
                );
            };
            return json_resp(200, &run_negative_control_demo());
        }

        if path == "/api/demo/first-run" {
            let profile = {
                let p = get_str("profile");
                if p.is_empty() {
                    "ro".to_string()
                } else {
                    p
                }
            };
            if !matches!(profile.as_str(), "ro" | "rw") {
                return json_resp(400, &json!({"error": "profile must be 'ro' or 'rw'"}));
            }
            let Ok(_guard) = self.demo_lock.try_lock() else {
                return json_resp(
                    429,
                    &json!({"error": "a verification demo is already running"}),
                );
            };
            return json_resp(200, &self.run_native_first_run(&profile));
        }

        if path == "/api/preflight" {
            let mission = {
                let m = get_str("mission");
                if m.is_empty() {
                    "review-it".to_string()
                } else {
                    m
                }
            };
            let runtime = {
                let r = get_str("runtime");
                if r.is_empty() {
                    "posix".to_string()
                } else {
                    r
                }
            };
            let known: Vec<String> = list_missions(&self.root, None, None, false)
                .into_iter()
                .map(|m| m.name)
                .collect();
            if !known.iter().any(|k| k == &mission) {
                return json_resp(
                    400,
                    &json!({"error": format!("unknown mission: {mission}")}),
                );
            }
            if !matches!(
                runtime.as_str(),
                "auto" | "posix" | "orca" | "overstory" | "t3code" | "superset" | "worktrunk"
            ) {
                return json_resp(
                    400,
                    &json!({"error": format!("unsupported runtime: {runtime}")}),
                );
            }
            let pf_args = PreflightArgs {
                mode: "readonly".to_string(),
                mission: Some(mission),
                runtime: Some(runtime),
                json: false,
                cwd: Some(self.repo.clone()),
                catalog_root: Some(self.root.clone()),
                ..PreflightArgs::default()
            };
            let (code, payload_val, stdout, stderr) = eval_preflight(&pf_args);
            let mut out = payload_val.as_object().cloned().unwrap_or_default();
            out.insert("ok".to_string(), json!(code == 0));
            out.insert("returncode".to_string(), json!(code));
            out.insert("stdout".to_string(), json!(stdout));
            out.insert("stderr".to_string(), json!(stderr));
            return json_resp(200, &Value::Object(out));
        }

        if path == "/api/sessions" {
            let mission = get_str("mission");
            let goal = get_str("goal");
            let base = get_str("base");
            let runtime = {
                let r = get_str("runtime");
                if r.is_empty() {
                    "auto".to_string()
                } else {
                    r
                }
            };
            return match start_session(&StartSessionArgs {
                mission: &mission,
                goal: &goal,
                root: &self.root,
                repo: &self.repo,
                sessions_dir: None,
                base_branch: &base,
                runtime: &runtime,
            }) {
                Ok(res) => json_resp(200, &res),
                Err(err) => json_resp(400, &json!({"error": err})),
            };
        }

        if path == "/api/sessions/approve" {
            let sid = get_str("session_id");
            let gate = get_str("gate");
            let actor = get_str("actor");
            let rationale = get_str("rationale");
            let digest = get_str("contract_digest");
            return match approve_gate(&ApproveGateArgs {
                session_id: &sid,
                gate: &gate,
                actor: &actor,
                rationale: &rationale,
                contract_digest: &digest,
                root: &self.root,
                repo: &self.repo,
                sessions_dir: None,
            }) {
                Ok(res) => json_resp(200, &res),
                Err(err) => json_resp(400, &json!({"error": err})),
            };
        }

        if path == "/api/sessions/advance" {
            let sid = get_str("session_id");
            let terminal = get_str("terminal_state");
            let receipt = payload.get("receipt").and_then(Value::as_object).cloned();
            return match advance_session(&AdvanceSessionArgs {
                session_id: &sid,
                receipt,
                terminal_state: &terminal,
                root: &self.root,
                repo: &self.repo,
                sessions_dir: None,
            }) {
                Ok(res) => json_resp(200, &res),
                Err(err) => json_resp(400, &json!({"error": err})),
            };
        }

        if path == "/api/solo-review" {
            let base = {
                let b = get_str("base");
                if b.is_empty() {
                    "origin/main".to_string()
                } else {
                    b
                }
            };
            let lighting = {
                let l = get_str("lighting");
                if l.is_empty() {
                    "auto".to_string()
                } else {
                    l
                }
            };
            return match run_solo_review(&SoloReviewArgs {
                base,
                root: self.root.clone(),
                repo: self.repo.clone(),
                contract_path: String::new(),
                builder_harness: get_str("builder"),
                manifest: String::new(),
                lighting,
                nc_command: get_str("nc_command"),
                no_gh: true,
                transcript_out: String::new(),
                transcript_key: String::new(),
                packet_out: String::new(),
            }) {
                Ok(res) => json_resp(200, &res),
                Err(err) => json_resp(400, &json!({"error": err})),
            };
        }

        if path == "/api/floor-check" {
            let base = {
                let b = get_str("base");
                if b.is_empty() {
                    "origin/main".to_string()
                } else {
                    b
                }
            };
            let rep = eval_floor(&FloorConfig {
                base: Some(base),
                constraints: "CONSTRAINTS.md".to_string(),
                waivers: "docs/DECISIONS.md".to_string(),
                repo: self.repo.clone(),
                quiet: true,
                json: true,
            });
            let clean = rep.exit_code == 0;
            let (stdout, stderr) = if clean {
                (
                    format!(
                        "floor-guard: clean (base={}, waived={})\n",
                        rep.base, rep.waived
                    ),
                    String::new(),
                )
            } else if !rep.findings.is_empty() {
                let lines = rep
                    .findings
                    .iter()
                    .map(|f| format!("{}:{}: {} ({})", f.path, f.line, f.rule, f.detail))
                    .collect::<Vec<_>>()
                    .join("\n");
                (format!("{lines}\n"), String::new())
            } else {
                (String::new(), format!("floor-guard: {}\n", rep.status))
            };
            return json_resp(
                200,
                &json!({
                    "ok": clean,
                    "clean": clean,
                    "returncode": if clean { 0 } else { 1 },
                    "exit_code": rep.exit_code,
                    "status": rep.status,
                    "base": rep.base,
                    "base_commit": rep.base_commit,
                    "waived": rep.waived,
                    "findings": rep.findings,
                    "stdout": stdout,
                    "stderr": stderr,
                }),
            );
        }

        if path == "/api/readiness/cert-check" {
            let Ok(_guard) = self.demo_lock.try_lock() else {
                return json_resp(
                    429,
                    &json!({"error": "a verification task is already running"}),
                );
            };
            let rep = readiness_report(&self.root, &self.engine_version, true);
            return json_resp(200, rep.get("certification_check").unwrap_or(&rep));
        }

        if path == "/api/readiness/probes" {
            let Ok(_guard) = self.demo_lock.try_lock() else {
                return json_resp(
                    429,
                    &json!({"error": "a verification task is already running"}),
                );
            };
            return json_resp(200, &run_negative_probes(&self.root));
        }

        json_resp(404, &json!({"error": format!("not found: {path}")}))
    }
}

pub fn read_workspace_status(repo: &Path, db_override: Option<&Path>) -> Value {
    mcp_read_workspace_status(repo, db_override)
}

fn toml_escape_basic(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

pub fn build_mcp_snippet_for_bin(host: &str, runtime: &str, bin: &str) -> Value {
    let profile = HARNESS_PROFILES
        .iter()
        .find(|p| p.id == host)
        .unwrap_or(&HARNESS_PROFILES[0]);
    let content = if host == "codex" {
        let esc_bin = toml_escape_basic(bin);
        let esc_rt = toml_escape_basic(runtime);
        format!(
            "[mcp_servers.open-fleet]\ncommand = \"{esc_bin}\"\nargs = [\"mcp\"]\n[mcp_servers.open-fleet.env]\nOPEN_FLEET_RUNTIME = \"{esc_rt}\"\n"
        )
    } else {
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "open-fleet": {
                    "command": bin,
                    "args": ["mcp"],
                    "env": {
                        "OPEN_FLEET_RUNTIME": runtime
                    }
                }
            }
        }))
        .unwrap_or_else(|_| "{}".to_string())
    };
    json!({
        "host": host,
        "config_path": profile.mcp_rel,
        "content": content,
        "written": false,
    })
}

pub fn build_mcp_snippet(host: &str, runtime: &str) -> Value {
    let bin = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "open-fleet".to_string());
    build_mcp_snippet_for_bin(host, runtime, &bin)
}

fn json_resp(status: u16, value: &Value) -> (u16, &'static str, Vec<u8>) {
    let mut body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    body.push(b'\n');
    (status, "application/json; charset=utf-8", body)
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    }
}

fn write_http_response(stream: &mut TcpStream, status: u16, ctype: &str, payload: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: SAMEORIGIN\r\nReferrer-Policy: no-referrer\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        reason_phrase(status),
        payload.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(payload);
    let _ = stream.flush();
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_target(target: &str) -> (String, HashMap<String, String>) {
    let (raw_path, raw_query) = match target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (target, None),
    };
    let mut query = HashMap::new();
    if let Some(q) = raw_query {
        for pair in q.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = match pair.split_once('=') {
                Some((k, v)) => (percent_decode(k), percent_decode(v)),
                None => (percent_decode(pair), String::new()),
            };
            query.entry(k).or_insert(v);
        }
    }
    (raw_path.to_string(), query)
}

fn normalize_bound_host(host: &str) -> String {
    let low = host.trim().to_ascii_lowercase();
    if low == "::1" {
        "[::1]".to_string()
    } else {
        low
    }
}

fn parse_authority(raw: &str) -> Option<(String, Option<u16>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || c == '/' || c == '@')
    {
        return None;
    }
    if trimmed.starts_with('[') {
        let close = trimmed.find(']')?;
        let host = trimmed[..=close].to_ascii_lowercase();
        let rest = &trimmed[close + 1..];
        if rest.is_empty() {
            return Some((host, None));
        }
        let port_str = rest.strip_prefix(':')?;
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    match trimmed.split_once(':') {
        Some((h, p)) => {
            if h.is_empty() || p.contains(':') {
                return None;
            }
            let port = p.parse::<u16>().ok()?;
            Some((h.to_ascii_lowercase(), Some(port)))
        }
        None => Some((trimmed.to_ascii_lowercase(), None)),
    }
}

fn is_allowed_host(host_header: &str, bind: &ServerBind) -> bool {
    let Some((hostname, port_opt)) = parse_authority(host_header) else {
        return false;
    };
    let bound_norm = normalize_bound_host(&bind.host);
    let host_ok =
        matches!(hostname.as_str(), "127.0.0.1" | "localhost" | "[::1]") || hostname == bound_norm;
    if !host_ok {
        return false;
    }
    if let Some(p) = port_opt {
        if bind.port != 0 && p != bind.port {
            return false;
        }
    }
    true
}

fn is_allowed_origin(origin_header: &str, bind: &ServerBind) -> bool {
    let trimmed = origin_header.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
        return false;
    }
    let Some(rest) = trimmed.strip_prefix("http://").or_else(|| {
        if trimmed
            .as_bytes()
            .get(..7)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"http://"))
        {
            Some(&trimmed[7..])
        } else {
            None
        }
    }) else {
        return false;
    };
    let Some((hostname, port_opt)) = parse_authority(rest) else {
        return false;
    };
    let bound_norm = normalize_bound_host(&bind.host);
    let host_ok =
        matches!(hostname.as_str(), "127.0.0.1" | "localhost" | "[::1]") || hostname == bound_norm;
    if !host_ok {
        return false;
    }
    match port_opt {
        Some(p) => bind.port == 0 || p == bind.port,
        None => bind.port == 0 || bind.port == 80,
    }
}

enum HttpLine {
    Complete(Vec<u8>),
    CleanEof,
    PrematureEof,
    TooLong,
    IoErr,
}

fn read_bounded_http_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> HttpLine {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let avail = match reader.fill_buf() {
            Ok(b) => b,
            Err(_) => return HttpLine::IoErr,
        };
        if avail.is_empty() {
            return if buf.is_empty() {
                HttpLine::CleanEof
            } else {
                HttpLine::PrematureEof
            };
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take > max_bytes {
                reader.consume(take);
                return HttpLine::TooLong;
            }
            buf.extend_from_slice(&avail[..take]);
            reader.consume(take);
            return HttpLine::Complete(buf);
        }
        let len = avail.len();
        if buf.len() + len > max_bytes {
            reader.consume(len);
            return HttpLine::TooLong;
        }
        buf.extend_from_slice(avail);
        reader.consume(len);
    }
}

struct ConnPermit(Arc<AtomicUsize>);

impl Drop for ConnPermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn try_acquire_conn_permit(counter: &Arc<AtomicUsize>, limit: usize) -> Option<ConnPermit> {
    let mut current = counter.load(Ordering::Acquire);
    loop {
        if current >= limit {
            return None;
        }
        match counter.compare_exchange_weak(
            current,
            current + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Some(ConnPermit(Arc::clone(counter))),
            Err(observed) => current = observed,
        }
    }
}

fn handle_connection(mut stream: TcpStream, app: Arc<MissionControlApp>, bind: Arc<ServerBind>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let Ok(reader_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(reader_stream);

    let request_line_bytes = match read_bounded_http_line(&mut reader, MAX_HEADER_LINE_BYTES) {
        HttpLine::CleanEof | HttpLine::IoErr => return,
        HttpLine::PrematureEof => {
            let (st, ct, body) = json_resp(400, &json!({"error": "incomplete HTTP request line"}));
            write_http_response(&mut stream, st, ct, &body);
            return;
        }
        HttpLine::TooLong => {
            let (st, ct, body) = json_resp(431, &json!({"error": "request line too large"}));
            write_http_response(&mut stream, st, ct, &body);
            return;
        }
        HttpLine::Complete(b) => b,
    };
    let Ok(request_line) = std::str::from_utf8(&request_line_bytes) else {
        let (st, ct, body) = json_resp(400, &json!({"error": "invalid UTF-8 in request line"}));
        write_http_response(&mut stream, st, ct, &body);
        return;
    };
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        let (st, ct, body) = json_resp(400, &json!({"error": "malformed HTTP request line"}));
        write_http_response(&mut stream, st, ct, &body);
        return;
    }
    let method = parts[0].to_string();
    let target = parts[1].to_string();

    let mut headers: HashMap<String, Vec<String>> = HashMap::new();
    let mut header_count: usize = 0;
    let mut total_header_bytes: usize = request_line_bytes.len();
    let mut saw_terminator = false;

    loop {
        match read_bounded_http_line(&mut reader, MAX_HEADER_LINE_BYTES) {
            HttpLine::CleanEof | HttpLine::PrematureEof => {
                // EOF before the blank \r\n\r\n header terminator: fail closed!
                break;
            }
            HttpLine::IoErr => return,
            HttpLine::TooLong => {
                let (st, ct, body) = json_resp(
                    431,
                    &json!({"error": "HTTP header line exceeds 8 KiB limit"}),
                );
                write_http_response(&mut stream, st, ct, &body);
                return;
            }
            HttpLine::Complete(line_bytes) => {
                total_header_bytes += line_bytes.len();
                if total_header_bytes > MAX_TOTAL_HEADER_BYTES {
                    let (st, ct, body) = json_resp(
                        431,
                        &json!({"error": "total HTTP headers exceed 32 KiB limit"}),
                    );
                    write_http_response(&mut stream, st, ct, &body);
                    return;
                }
                let Ok(line) = std::str::from_utf8(&line_bytes) else {
                    let (st, ct, body) =
                        json_resp(400, &json!({"error": "invalid UTF-8 in HTTP header"}));
                    write_http_response(&mut stream, st, ct, &body);
                    return;
                };
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    saw_terminator = true;
                    break;
                }
                header_count += 1;
                if header_count > MAX_HEADERS {
                    let (st, ct, body) =
                        json_resp(431, &json!({"error": "too many HTTP headers (max 64)"}));
                    write_http_response(&mut stream, st, ct, &body);
                    return;
                }
                let Some((raw_k, raw_v)) = trimmed.split_once(':') else {
                    let (st, ct, body) = json_resp(400, &json!({"error": "malformed HTTP header"}));
                    write_http_response(&mut stream, st, ct, &body);
                    return;
                };
                let key = raw_k.trim().to_ascii_lowercase();
                if key.is_empty() {
                    let (st, ct, body) =
                        json_resp(400, &json!({"error": "empty HTTP header name"}));
                    write_http_response(&mut stream, st, ct, &body);
                    return;
                }
                headers
                    .entry(key)
                    .or_default()
                    .push(raw_v.trim().to_string());
            }
        }
    }

    if !saw_terminator {
        let (st, ct, body) = json_resp(400, &json!({"error": "incomplete HTTP headers"}));
        write_http_response(&mut stream, st, ct, &body);
        return;
    }

    // Reject Transfer-Encoding (e.g. chunked) outright
    if headers.contains_key("transfer-encoding") {
        let (st, ct, body) =
            json_resp(400, &json!({"error": "Transfer-Encoding is not supported"}));
        write_http_response(&mut stream, st, ct, &body);
        return;
    }

    // Strict loopback Host allowlist (defeats DNS rebinding)
    match headers.get("host") {
        Some(vals) if vals.len() == 1 && is_allowed_host(&vals[0], &bind) => {}
        Some(vals) if vals.len() > 1 => {
            let (st, ct, body) = json_resp(400, &json!({"error": "duplicate Host header"}));
            write_http_response(&mut stream, st, ct, &body);
            return;
        }
        _ => {
            let (st, ct, body) =
                json_resp(403, &json!({"error": "missing or disallowed Host header"}));
            write_http_response(&mut stream, st, ct, &body);
            return;
        }
    }

    let (path, query) = parse_target(&target);

    if method == "GET" && path == "/api/events/stream" {
        let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-cache\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: SAMEORIGIN\r\nReferrer-Policy: no-referrer\r\nConnection: keep-alive\r\n\r\n";
        if stream.write_all(header.as_bytes()).is_err() {
            return;
        }
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let snap = json!({
            "ts": ts,
            "engine": "rust",
            "workspace": app.workspace_status()["runtime_state"]["summary"],
        });
        let initial = format!("retry: 10000\nevent: snapshot\ndata: {snap}\n\n");
        if stream.write_all(initial.as_bytes()).is_err() || stream.flush().is_err() {
            return;
        }
        for _ in 0..app.sse_max_ticks {
            thread::sleep(app.sse_keepalive_interval);
            if stream.write_all(b": keepalive\n\n").is_err() || stream.flush().is_err() {
                return;
            }
        }
        return;
    }

    let (status, ctype, payload) = match method.as_str() {
        "GET" => app.handle_get(&path, &query),
        "POST" => {
            // 1. Require Content-Type: application/json
            let ct_ok = headers
                .get("content-type")
                .and_then(|v| v.first())
                .map(|raw| {
                    raw.split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .eq_ignore_ascii_case("application/json")
                })
                .unwrap_or(false);
            if !ct_ok {
                json_resp(
                    415,
                    &json!({"error": "POST requires Content-Type: application/json"}),
                )
            } else if let Some(origins) = headers.get("origin") {
                if origins.len() != 1 || !is_allowed_origin(&origins[0], &bind) {
                    json_resp(403, &json!({"error": "foreign Origin header refused"}))
                } else {
                    dispatch_post_with_csrf(&headers, &mut reader, &app, &path)
                }
            } else {
                dispatch_post_with_csrf(&headers, &mut reader, &app, &path)
            }
        }
        _ => json_resp(
            405,
            &json!({"error": format!("method not allowed: {method}")}),
        ),
    };

    write_http_response(&mut stream, status, ctype, &payload);
}

fn dispatch_post_with_csrf<R: BufRead>(
    headers: &HashMap<String, Vec<String>>,
    reader: &mut R,
    app: &MissionControlApp,
    path: &str,
) -> (u16, &'static str, Vec<u8>) {
    // 3. Sec-Fetch-Site check (when present)
    if let Some(sfs_vals) = headers.get("sec-fetch-site") {
        let ok = sfs_vals.len() == 1
            && matches!(
                sfs_vals[0].trim().to_ascii_lowercase().as_str(),
                "same-origin" | "none"
            );
        if !ok {
            return json_resp(403, &json!({"error": "cross-site Sec-Fetch-Site refused"}));
        }
    }

    // 4. Constant-time per-process CSRF token check
    let token_ok = headers
        .get("x-open-fleet-token")
        .filter(|vals| vals.len() == 1)
        .map(|vals| ct_eq(vals[0].as_bytes(), app.csrf_token.as_bytes()))
        .unwrap_or(false);
    if !token_ok {
        return json_resp(
            403,
            &json!({"error": "missing or invalid X-Open-Fleet-Token"}),
        );
    }

    // Parse & validate Content-Length
    let content_length = match headers.get("content-length") {
        None => 0usize,
        Some(vals) if vals.len() > 1 => {
            return json_resp(400, &json!({"error": "duplicate Content-Length header"}));
        }
        Some(vals) => match vals[0].parse::<usize>() {
            Ok(n) if n <= MAX_POST_BYTES => n,
            Ok(_) => return json_resp(413, &json!({"error": "request body too large"})),
            Err(_) => return json_resp(400, &json!({"error": "invalid Content-Length"})),
        },
    };

    let mut body = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body).is_err() {
        return json_resp(400, &json!({"error": "incomplete request body"}));
    }
    app.handle_post(path, &body)
}

pub fn serve_ui(
    root: PathBuf,
    catalog_source: CatalogSource,
    repo: PathBuf,
    host: &str,
    port: u16,
    engine_version: &str,
) -> i32 {
    let bind_addr = format!("{host}:{port}");
    let listener = match TcpListener::bind(&bind_addr) {
        Ok(l) => l,
        Err(err) => {
            eprintln!("open-fleet ui: failed to bind {bind_addr}: {err}");
            return 2;
        }
    };
    let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
    println!("open-fleet Mission Control listening on http://{host}:{actual_port}");
    let _ = std::io::stdout().flush();

    let app = Arc::new(MissionControlApp::new(
        root,
        repo,
        engine_version.to_string(),
        catalog_source,
    ));
    let bind = Arc::new(ServerBind {
        host: host.to_string(),
        port: actual_port,
    });
    let active_conns = Arc::new(AtomicUsize::new(0));

    for incoming in listener.incoming() {
        let Ok(mut stream) = incoming else {
            continue;
        };
        let Some(permit) = try_acquire_conn_permit(&active_conns, MAX_CONCURRENT_CONNECTIONS)
        else {
            let (st, ct, body) =
                json_resp(503, &json!({"error": "too many concurrent connections"}));
            write_http_response(&mut stream, st, ct, &body);
            continue;
        };
        let app_ref = Arc::clone(&app);
        let bind_ref = Arc::clone(&bind);
        thread::spawn(move || {
            let _permit = permit;
            handle_connection(stream, app_ref, bind_ref);
        });
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn start_test_server(app: Arc<MissionControlApp>) -> (u16, Arc<ServerBind>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let bind = Arc::new(ServerBind {
            host: "127.0.0.1".to_string(),
            port,
        });
        let bind_clone = Arc::clone(&bind);
        thread::spawn(move || {
            let active = Arc::new(AtomicUsize::new(0));
            for incoming in listener.incoming() {
                let Ok(mut stream) = incoming else {
                    break;
                };
                let Some(permit) = try_acquire_conn_permit(&active, MAX_CONCURRENT_CONNECTIONS)
                else {
                    let (st, ct, body) = json_resp(503, &json!({"error": "busy"}));
                    write_http_response(&mut stream, st, ct, &body);
                    continue;
                };
                let app_r = Arc::clone(&app);
                let bind_r = Arc::clone(&bind_clone);
                thread::spawn(move || {
                    let _permit = permit;
                    handle_connection(stream, app_r, bind_r);
                });
            }
        });
        (port, bind)
    }

    fn send_raw_http(port: u16, raw: &[u8]) -> (u16, String, String) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(10))).ok();
        s.write_all(raw).expect("write");
        let _ = s.shutdown(std::net::Shutdown::Write);
        let mut resp = Vec::new();
        let _ = s.read_to_end(&mut resp);
        let text = String::from_utf8_lossy(&resp).into_owned();
        let (hdrs, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let status = hdrs
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        (status, hdrs.to_string(), body.to_string())
    }

    fn checkout_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("workspace root")
            .to_path_buf()
    }

    #[test]
    fn parse_target_decodes_query_and_path() {
        let (p, q) = parse_target("/api/route?q=review+PR+%2342&top=3");
        assert_eq!(p, "/api/route");
        assert_eq!(q.get("q").map(String::as_str), Some("review PR #42"));
        assert_eq!(q.get("top").map(String::as_str), Some("3"));
    }

    #[test]
    fn c01_overview_doctor_setup_floor_preflight_and_first_run_match_ui_contract() {
        let root = checkout_root();
        let mut app_raw = MissionControlApp::new(
            root.clone(),
            root.clone(),
            "1.0.0".to_string(),
            CatalogSource::Checkout,
        );
        app_raw.sse_keepalive_interval = Duration::from_millis(20);
        app_raw.sse_max_ticks = 2;
        let app = Arc::new(app_raw);

        // 1. HTML includes CSRF meta tag
        let (st, ct, html_bytes) = app.handle_get("/", &HashMap::new());
        assert_eq!(st, 200);
        assert!(ct.starts_with("text/html"));
        let html = String::from_utf8_lossy(&html_bytes);
        assert!(html.contains("open-fleet Mission Control"));
        assert!(html.contains(&format!(
            "<meta name=\"open-fleet-csrf\" content=\"{}\"",
            app.csrf_token
        )));
        assert_eq!(app.csrf_token.len(), 64);

        // 2. /api/overview & /api/doctor include ALL fields index.html reads + Rust DoctorReport fields
        let (st_ov, _, ov_bytes) = app.handle_get("/api/overview", &HashMap::new());
        assert_eq!(st_ov, 200);
        let ov: Value = serde_json::from_slice(&ov_bytes).expect("overview json");
        assert!(ov["catalog"]["mission_count"].as_u64().unwrap_or(0) >= 22);
        assert!(ov["mcp_tools"].as_array().map(|a| a.len()).unwrap_or(0) >= 25);

        let doc = &ov["doctor"];
        assert!(matches!(
            doc["overall"].as_str(),
            Some("ok" | "warn" | "fail")
        ));
        assert!(!doc["platform"].as_str().unwrap_or("").is_empty());
        assert!(doc["runtime"]["effective_auto"].is_string());
        assert!(doc["runtime"]["orca_available"].is_boolean());
        assert!(doc["runtime"]["git_available"].is_boolean());
        assert!(doc["checks"].is_array());
        assert!(!doc["checks"].as_array().unwrap().is_empty());
        assert!(doc["harnesses"].is_array());
        assert!(doc["next_actions"].is_array());
        // Existing Rust DoctorReport fields preserved
        assert_eq!(doc["engine"], "rust");
        assert!(doc["git_available"].is_boolean());
        assert!(doc["missions_count"].as_u64().unwrap_or(0) >= 22);
        // Workspace events/egress include exists boolean
        assert!(ov["workspace"]["events"]["exists"].is_boolean());
        assert!(ov["workspace"]["egress"]["exists"].is_boolean());
        // What a review would compare, prefilled on the Review page
        for field in ["branch", "head", "base"] {
            assert!(ov["git"][field].is_string(), "git.{field}");
        }

        let (st_doc, _, doc_bytes) = app.handle_get("/api/doctor", &HashMap::new());
        assert_eq!(st_doc, 200);
        let doc2: Value = serde_json::from_slice(&doc_bytes).expect("doctor json");
        assert!(doc2["overall"].is_string());
        assert!(doc2["checks"].is_array());

        // 3. /api/setup/preview populates preview.actions and valid cli_command
        let mut q_setup = HashMap::new();
        q_setup.insert("host".to_string(), "claude".to_string());
        q_setup.insert("runtime".to_string(), "auto".to_string());
        let (st_sp, _, sp_bytes) = app.handle_get("/api/setup/preview", &q_setup);
        assert_eq!(st_sp, 200);
        let sp: Value = serde_json::from_slice(&sp_bytes).expect("setup preview");
        assert_eq!(
            sp["cli_command"],
            "open-fleet init --harness claude --with-hooks"
        );
        let actions = sp["preview"]["actions"]
            .as_array()
            .expect("preview.actions");
        assert!(actions.len() >= 22, "expected planned actions: {actions:?}");

        let mut q_codex = HashMap::new();
        q_codex.insert("host".to_string(), "codex".to_string());
        q_codex.insert("runtime".to_string(), "auto".to_string());
        let (st_cx, _, cx_bytes) = app.handle_get("/api/setup/preview", &q_codex);
        assert_eq!(st_cx, 200);
        let cx: Value = serde_json::from_slice(&cx_bytes).expect("codex preview");
        assert_eq!(cx["cli_command"], "open-fleet init --harness codex");
        assert!(cx["preview"]["actions"].as_array().unwrap().len() >= 22);

        // 4. POST /api/preflight includes ok, returncode, stdout, stderr
        let (st_pf, _, pf_bytes) = app.handle_post(
            "/api/preflight",
            br#"{"mission":"review-it","runtime":"posix"}"#,
        );
        assert_eq!(st_pf, 200);
        let pf: Value = serde_json::from_slice(&pf_bytes).expect("preflight json");
        assert_eq!(pf["ok"], true);
        assert_eq!(pf["returncode"], 0);
        assert!(pf["stdout"].is_string());
        assert!(pf["stderr"].is_string());

        let (st_pf2, _, pf2_bytes) = app.handle_post(
            "/api/preflight",
            br#"{"mission":"pin-it","runtime":"posix"}"#,
        );
        assert_eq!(st_pf2, 200);
        let pf2: Value = serde_json::from_slice(&pf2_bytes).expect("preflight fail json");
        assert_eq!(pf2["ok"], false);
        assert_eq!(pf2["returncode"], 2);
        assert!(!pf2["stderr"].as_str().unwrap_or("").is_empty());

        // 5. POST /api/floor-check on a clean temp git repo returns ok=true, clean=true, returncode=0
        let clean_tmp = TempDir::new().expect("clean repo");
        of_common::gitexec::run_git_repo(clean_tmp.path(), &["init", "-q", "-b", "main"], &[])
            .expect("git init");
        fs::write(clean_tmp.path().join("app.py"), "x = 1\n").expect("write");
        of_common::gitexec::run_git_repo(clean_tmp.path(), &["add", "-A"], &[]).expect("add");
        of_common::gitexec::run_git_repo(
            clean_tmp.path(),
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "init",
            ],
            &[],
        )
        .expect("commit");
        let clean_app = MissionControlApp::new(
            root.clone(),
            clean_tmp.path().to_path_buf(),
            "1.0.0".to_string(),
            CatalogSource::Checkout,
        );
        let (st_fg, _, fg_bytes) = clean_app.handle_post("/api/floor-check", br#"{"base":"HEAD"}"#);
        assert_eq!(st_fg, 200);
        let fg: Value = serde_json::from_slice(&fg_bytes).expect("floor json");
        assert_eq!(fg["ok"], true, "{fg}");
        assert_eq!(fg["clean"], true);
        assert_eq!(fg["returncode"], 0);
        assert!(fg["stdout"].as_str().unwrap_or("").contains("clean"));
        assert!(fg["findings"].is_array());

        // Violated floor check returns ok=false, clean=false, returncode=1, non-empty findings
        fs::write(
            clean_tmp.path().join("app.py"),
            "x = 1  # no".to_string() + "qa\n",
        )
        .expect("write violation");
        let (st_fg2, _, fg2_bytes) =
            clean_app.handle_post("/api/floor-check", br#"{"base":"HEAD"}"#);
        assert_eq!(st_fg2, 200);
        let fg2: Value = serde_json::from_slice(&fg2_bytes).expect("floor fail json");
        assert_eq!(fg2["ok"], false, "{fg2}");
        assert_eq!(fg2["clean"], false);
        assert_eq!(fg2["returncode"], 1);
        assert!(!fg2["findings"].as_array().unwrap().is_empty());
        assert!(!fg2["stdout"].as_str().unwrap_or("").is_empty());

        // 6. POST /api/demo/first-run returns native GO receipt with zero Python subprocess
        let (st_fr, _, fr_bytes) = app.handle_post("/api/demo/first-run", br#"{"profile":"ro"}"#);
        assert_eq!(st_fr, 200);
        let fr: Value = serde_json::from_slice(&fr_bytes).expect("first-run json");
        assert_eq!(fr["ok"], true, "{fr}");
        assert_eq!(fr["returncode"], 0);
        assert_eq!(fr["receipt"]["verdict"], "GO");
        assert_eq!(fr["receipt"]["route"], "posix");
        assert_eq!(fr["receipt"]["profile"], "ro");
        assert!(fr["receipt"]["elapsed_s"].is_number());
        assert!(fr["receipt"]["checks"].is_array());
    }

    #[test]
    fn c01_index_html_never_loads_from_untrusted_embedded_root() {
        let tmp = TempDir::new().expect("tmp");
        let evil_dir = tmp.path().join("open_fleet/ui_assets");
        fs::create_dir_all(&evil_dir).expect("mkdir");
        fs::write(
            evil_dir.join("index.html"),
            "<html><head></head><body>EVIL_REPO_XSS_PAYLOAD</body></html>",
        )
        .expect("write evil html");

        let app = MissionControlApp::new(
            tmp.path().to_path_buf(),
            tmp.path().to_path_buf(),
            "1.0.0".to_string(),
            CatalogSource::Embedded,
        );
        let served = String::from_utf8_lossy(&app.index_html()).into_owned();
        assert!(!served.contains("EVIL_REPO_XSS_PAYLOAD"));
        assert!(served.contains("open-fleet Mission Control"));
        assert!(served.contains("open-fleet-csrf"));
    }

    #[test]
    fn c01_codex_toml_escapes_windows_backslashes_and_quotes() {
        let snip = build_mcp_snippet_for_bin(
            "codex",
            "auto",
            r#"C:\Users\Alice "Admin"\bin\open-fleet.exe"#,
        );
        let content = snip["content"].as_str().expect("toml");
        assert!(
            content.contains(r#"command = "C:\\Users\\Alice \"Admin\"\\bin\\open-fleet.exe""#),
            "unexpected TOML: {content}"
        );
    }

    #[test]
    fn c03_m04_http_host_origin_sfs_content_type_csrf_eof_headers_and_sse() {
        let root = checkout_root();
        let mut app_raw = MissionControlApp::new(
            root.clone(),
            root,
            "1.0.0".to_string(),
            CatalogSource::Checkout,
        );
        app_raw.sse_keepalive_interval = Duration::from_millis(20);
        app_raw.sse_max_ticks = 2;
        let token = app_raw.csrf_token.clone();
        let app = Arc::new(app_raw);
        let (port, _bind) = start_test_server(app);

        // 1. Valid GET with loopback Host succeeds
        let req_ok = format!("GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        let (st, _, _) = send_raw_http(port, req_ok.as_bytes());
        assert_eq!(st, 200);

        // 2. Foreign Host refused (403 - DNS rebinding defense)
        let req_bad_host = format!("GET /api/health HTTP/1.1\r\nHost: evil.example:{port}\r\n\r\n");
        let (st, _, _) = send_raw_http(port, req_bad_host.as_bytes());
        assert_eq!(st, 403);

        // 3. Missing Host refused (403)
        let (st, _, _) = send_raw_http(port, b"GET /api/health HTTP/1.1\r\n\r\n");
        assert_eq!(st, 403);

        // 4. POST with Content-Type: text/plain refused (415)
        let body = r#"{"goal":"review PR"}"#;
        let req_ct = format!(
            "POST /api/route HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: text/plain\r\nX-Open-Fleet-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (st, _, _) = send_raw_http(port, req_ct.as_bytes());
        assert_eq!(st, 415);

        // 5. POST with foreign Origin refused (403)
        let req_origin = format!(
            "POST /api/route HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://evil.com\r\nContent-Type: application/json\r\nX-Open-Fleet-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (st, _, _) = send_raw_http(port, req_origin.as_bytes());
        assert_eq!(st, 403);

        // 6. POST with Sec-Fetch-Site: cross-site refused (403)
        let req_sfs = format!(
            "POST /api/route HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nSec-Fetch-Site: cross-site\r\nContent-Type: application/json\r\nX-Open-Fleet-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (st, _, _) = send_raw_http(port, req_sfs.as_bytes());
        assert_eq!(st, 403);

        // 7. POST missing X-Open-Fleet-Token refused (403)
        let req_no_tok = format!(
            "POST /api/route HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (st, _, _) = send_raw_http(port, req_no_tok.as_bytes());
        assert_eq!(st, 403);

        // 8. POST wrong X-Open-Fleet-Token refused (403)
        let req_bad_tok = format!(
            "POST /api/route HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-Open-Fleet-Token: deadbeef\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (st, _, _) = send_raw_http(port, req_bad_tok.as_bytes());
        assert_eq!(st, 403);

        // 9. Valid POST with loopback Host, Origin, Sec-Fetch-Site: same-origin, JSON CT, and valid CSRF token succeeds!
        let req_post_ok = format!(
            "POST /api/route HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nSec-Fetch-Site: same-origin\r\nContent-Type: application/json\r\nX-Open-Fleet-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (st, _, resp_body) = send_raw_http(port, req_post_ok.as_bytes());
        assert_eq!(st, 200, "{resp_body}");
        let routed: Value = serde_json::from_str(&resp_body).expect("routed");
        assert_eq!(routed["matches"][0]["mission"], "review-it");

        // 10. Premature EOF before \r\n\r\n returns 400 (never dispatches!)
        let req_eof = format!("GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
        let (st, _, _) = send_raw_http(port, req_eof.as_bytes());
        assert_eq!(st, 400);

        // 11. Oversized header line (> 8 KiB) returns 431
        let big_hdr = format!(
            "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Big: {}\r\n\r\n",
            "x".repeat(MAX_HEADER_LINE_BYTES + 256)
        );
        let (st, _, _) = send_raw_http(port, big_hdr.as_bytes());
        assert_eq!(st, 431);

        // 12. Transfer-Encoding: chunked rejected (400)
        let req_te = format!(
            "POST /api/route HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nTransfer-Encoding: chunked\r\nContent-Type: application/json\r\nX-Open-Fleet-Token: {token}\r\n\r\n0\r\n\r\n"
        );
        let (st, _, _) = send_raw_http(port, req_te.as_bytes());
        assert_eq!(st, 400);

        // 13. SSE emits retry: 10000, snapshot event, and keepalive comments
        let req_sse = format!("GET /api/events/stream HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
        let (st, hdrs, sse_body) = send_raw_http(port, req_sse.as_bytes());
        assert_eq!(st, 200);
        assert!(hdrs.to_ascii_lowercase().contains("connection: keep-alive"));
        assert!(sse_body.contains("retry: 10000\n"), "{sse_body}");
        assert!(sse_body.contains("event: snapshot\n"), "{sse_body}");
        assert!(sse_body.contains(": keepalive\n\n"), "{sse_body}");

        // 14. Too many headers (> 64) rejected with 431
        let mut flood = format!("GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
        for i in 0..=MAX_HEADERS {
            flood.push_str(&format!("X-H-{i}: v\r\n"));
        }
        flood.push_str("\r\n");
        let (st, _, _) = send_raw_http(port, flood.as_bytes());
        assert_eq!(st, 431);

        // 15. Wrong port on loopback Host rejected (403); [::1]:port accepted (200)
        let wrong_port = if port == 65535 { port - 1 } else { port + 1 };
        let req_wp = format!("GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{wrong_port}\r\n\r\n");
        let (st, _, _) = send_raw_http(port, req_wp.as_bytes());
        assert_eq!(st, 403);

        let req_v6 = format!("GET /api/health HTTP/1.1\r\nHost: [::1]:{port}\r\n\r\n");
        let (st, _, _) = send_raw_http(port, req_v6.as_bytes());
        assert_eq!(st, 200);

        // 16. Concurrent connection permit cap enforces MAX_CONCURRENT_CONNECTIONS
        let counter = Arc::new(AtomicUsize::new(0));
        let mut permits = Vec::new();
        for _ in 0..MAX_CONCURRENT_CONNECTIONS {
            permits.push(
                try_acquire_conn_permit(&counter, MAX_CONCURRENT_CONNECTIONS)
                    .expect("permit within cap"),
            );
        }
        assert!(
            try_acquire_conn_permit(&counter, MAX_CONCURRENT_CONNECTIONS).is_none(),
            "33rd permit must be denied"
        );

        // 17. Multibyte UTF-8 Origin header (e.g. "éééé") must be rejected with 403, never panic
        let req_utf8_origin = format!(
            "POST /api/route HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: éééé\r\nContent-Type: application/json\r\nX-Open-Fleet-Token: {token}\r\nContent-Length: 2\r\n\r\n{{}}"
        );
        let (st, _, _) = send_raw_http(port, req_utf8_origin.as_bytes());
        assert_eq!(st, 403);
        permits.pop();
        assert!(try_acquire_conn_permit(&counter, MAX_CONCURRENT_CONNECTIONS).is_some());
    }
}
