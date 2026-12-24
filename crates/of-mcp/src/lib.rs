//! Native zero-Python Model Context Protocol (MCP) JSON-RPC 2.0 stdio server
//! for open-fleet, supporting both newline-delimited JSON-RPC and bounded
//! case-insensitive Content-Length LSP framing across MCP protocol versions
//! 2025-03-26 and 2024-11-05.

use of_catalog::{
    build_launch_prompt, catalog_overview, catalog_version, certification_summary, get_mission,
    list_missions, load_capabilities, load_pins, load_quarantine, route_intent,
};
use of_floor::FloorConfig;
use of_install::doctor;
use of_ledgers::decisions_cli::read_lines;
use of_ledgers::egress::{load_ledger, sha256_hex, EXIT_FAIL_CLOSED, EXIT_NO_RECEIPTS, EXIT_OK};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};

pub const PROTOCOL_VERSION: &str = "2025-03-26";
pub const SUPPORTED_PROTOCOLS: &[&str] = &["2025-03-26", "2024-11-05"];

pub const MAX_LSP_CONTENT_LENGTH: usize = 16 * 1024 * 1024;
pub const MAX_LSP_HEADER_LINE_BYTES: usize = 8 * 1024;
pub const MAX_LSP_HEADERS: usize = 64;
pub const MAX_JSONL_LINE_BYTES: usize = 16 * 1024 * 1024;

pub struct OpenFleetMcpServer {
    pub root: PathBuf,
    pub repo: PathBuf,
    pub version: String,
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(stack.last(), Some(Component::Normal(_))) {
                    stack.pop();
                } else if !matches!(
                    stack.last(),
                    Some(Component::RootDir | Component::Prefix(_))
                ) {
                    stack.push(comp);
                }
            }
            other => stack.push(other),
        }
    }
    let mut out = PathBuf::new();
    for c in stack {
        out.push(c.as_os_str());
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Confine `raw` to stay strictly within canonicalized `base_dir`.
///
/// Rejects empty paths, NUL bytes, `..` traversal components, outside absolute
/// paths, symlinks resolving outside `base_dir`, and dangling symlinks.
/// Allows non-existent leaf paths whose deepest existing ancestor resolves
/// cleanly inside `base_dir`.
pub fn confine_path(base_dir: &Path, raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("invalid empty or NUL path".to_string());
    }
    let raw_path = Path::new(trimmed);
    if raw_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(format!(
            "path {raw:?} escapes confined workspace (parent-dir '..' traversal refused)"
        ));
    }
    let canon_base = fs::canonicalize(base_dir).map_err(|e| {
        format!(
            "cannot canonicalize workspace root {}: {e}",
            base_dir.display()
        )
    })?;
    let candidate = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        canon_base.join(raw_path)
    };
    let normalized = lexical_normalize(&candidate);
    if !normalized.starts_with(&canon_base) {
        return Err(format!(
            "path {raw:?} escapes confined workspace {}",
            canon_base.display()
        ));
    }

    let mut existing = normalized.as_path();
    let mut missing_tail: Vec<std::ffi::OsString> = Vec::new();
    while fs::symlink_metadata(existing).is_err() {
        let Some(name) = existing.file_name() else {
            return Err(format!("path {raw:?} has no valid ancestor"));
        };
        missing_tail.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            return Err(format!("path {raw:?} has no valid ancestor"));
        };
        existing = parent;
    }

    let canon_existing = fs::canonicalize(existing)
        .map_err(|e| format!("refusing dangling or unresolvable path {raw:?}: {e}"))?;
    if !canon_existing.starts_with(&canon_base) {
        return Err(format!(
            "path {raw:?} resolves outside confined workspace {} (-> {})",
            canon_base.display(),
            canon_existing.display()
        ));
    }

    let mut out = canon_existing;
    for seg in missing_tail.into_iter().rev() {
        out.push(seg);
    }
    if !out.starts_with(&canon_base) {
        return Err(format!(
            "path {raw:?} escapes confined workspace {}",
            canon_base.display()
        ));
    }
    Ok(out)
}

fn query_count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get::<_, i64>(0))
        .unwrap_or(0)
}

pub fn read_decisions_summary_from(path: &Path, limit: usize) -> Value {
    if !path.is_file() {
        return json!({
            "exists": false,
            "path": path.display().to_string(),
            "total": 0,
            "entries": [],
        });
    }
    match read_lines(path) {
        Ok(rows) => {
            let total = rows.len();
            let start = total.saturating_sub(limit);
            let entries: Vec<Value> = rows[start..]
                .iter()
                .rev()
                .map(|(lineno, r)| {
                    json!({
                        "lineno": lineno,
                        "ts": r.ts,
                        "id": r.id,
                        "class": r.class,
                        "answer": r.answer,
                        "why": r.why,
                        "task_id": r.task_id,
                    })
                })
                .collect();
            json!({
                "exists": true,
                "path": path.display().to_string(),
                "total": total,
                "entries": entries,
            })
        }
        Err(err) => json!({
            "exists": true,
            "path": path.display().to_string(),
            "error": err,
            "total": 0,
            "entries": [],
        }),
    }
}

pub fn read_decisions_summary(repo: &Path, limit: usize) -> Value {
    read_decisions_summary_from(&repo.join("docs/DECISIONS.md"), limit)
}

pub fn read_workspace_status(repo: &Path, db_override: Option<&Path>) -> Value {
    let db_path = db_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| repo.join(".orca/runtime.db"));
    let db_exists = db_path.is_file();
    let (runs, tasks_total, active_dispatches, open_gates, queued_merges) = if db_exists {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        if let Ok(conn) = Connection::open_with_flags(&db_path, flags) {
            (
                query_count(&conn, "SELECT COUNT(*) FROM runs"),
                query_count(&conn, "SELECT COUNT(*) FROM tasks"),
                query_count(
                    &conn,
                    "SELECT COUNT(*) FROM dispatches WHERE lower(coalesce(state, '')) IN ('running', 'active', 'dispatched', 'pending')",
                ),
                query_count(
                    &conn,
                    "SELECT COUNT(*) FROM gates WHERE lower(coalesce(status, '')) IN ('open', 'pending', 'waiting')",
                ),
                query_count(
                    &conn,
                    "SELECT COUNT(*) FROM mq_entries WHERE upper(coalesce(state, '')) IN ('QUEUED', 'RUNNING', 'REBASING')",
                ),
            )
        } else {
            (0, 0, 0, 0, 0)
        }
    } else {
        (0, 0, 0, 0, 0)
    };

    let events_path = repo.join(".orca/events.jsonl");
    let egress_path = repo.join(".orca/egress.jsonl");
    let count_lines = |p: &Path| -> usize {
        fs::read_to_string(p)
            .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
            .unwrap_or(0)
    };
    let decisions = read_decisions_summary(repo, 30);
    json!({
        "repo": repo.to_string_lossy(),
        "runtime_state": {
            "db_path": db_path.to_string_lossy(),
            "db_exists": db_exists,
            "summary": {
                "runs": runs,
                "tasks_total": tasks_total,
                "active_dispatches": active_dispatches,
                "open_gates": open_gates,
                "queued_merges": queued_merges,
            }
        },
        "events": {
            "path": events_path.to_string_lossy(),
            "exists": events_path.is_file(),
            "count": count_lines(&events_path),
        },
        "egress": {
            "path": egress_path.to_string_lossy(),
            "exists": egress_path.is_file(),
            "count": count_lines(&egress_path),
        },
        "decisions": decisions,
    })
}

/// The `fleet_run_demo` answer, and whether it is an error.
fn run_negative_control(is_error: &mut bool) -> Value {
    let res = of_verify::demo::run_negative_control_demo();
    *is_error = !res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    res
}

fn env_flag_enabled(var: &str) -> bool {
    env::var(var).ok().map(|v| v.trim() == "1").unwrap_or(false)
}

impl OpenFleetMcpServer {
    pub fn new(root: PathBuf, repo: PathBuf) -> Self {
        let root = fs::canonicalize(&root).unwrap_or(root);
        let repo = fs::canonicalize(&repo).unwrap_or(repo);
        let version = catalog_version(&root);
        Self {
            root,
            repo,
            version,
        }
    }

    fn resolve_repo(&self, args: &Value) -> Result<PathBuf, String> {
        let Some(raw) = args
            .get("repo")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        else {
            return Ok(self.repo.clone());
        };
        confine_path(&self.repo, raw)
    }

    fn resolve_root(&self, args: &Value) -> Result<PathBuf, String> {
        let Some(raw) = args
            .get("root")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        else {
            return Ok(self.root.clone());
        };
        if Path::new(raw)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(format!("untrusted root override refused: {raw:?}"));
        }
        let canon_self = fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
        let canon_req = fs::canonicalize(raw)
            .map_err(|_| format!("untrusted root override refused: {raw:?}"))?;
        if canon_req != canon_self {
            return Err(format!(
                "untrusted root override {raw:?} does not match trusted catalog root {}",
                canon_self.display()
            ));
        }
        Ok(canon_self)
    }

    fn resolve_confined_opt(
        base: &Path,
        args: &Value,
        key: &str,
    ) -> Result<Option<PathBuf>, String> {
        let Some(raw) = args
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        else {
            return Ok(None);
        };
        confine_path(base, raw).map(Some)
    }

    pub fn tool_definitions(&self) -> Vec<Value> {
        vec![
            json!({
                "name": "fleet_doctor",
                "description": "Diagnose environment readiness: git, catalog, installed coding-agent harnesses, and native hooks.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "repo": {"type": "string", "description": "Optional repository directory (confined to workspace)"}
                    }
                }
            }),
            json!({
                "name": "fleet_status",
                "description": "Inspect live workspace and catalog status: proof counts, read-only SQLite runs/tasks/dispatches/gates/merge queue, events, egress ledger, and governance decisions.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "repo": {"type": "string", "description": "Optional repository directory (confined to workspace)"},
                        "db": {"type": "string", "description": "Optional SQLite runtime.db path (confined to workspace)"},
                        "db_path": {"type": "string", "description": "Alias for db (confined to workspace)"}
                    }
                }
            }),
            json!({
                "name": "fleet_route_mission",
                "description": "Route a developer goal to the best-matching outcome mission with proof tier, token load, capabilities, and a ready-to-run prompt.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "goal": {"type": "string", "description": "Natural-language description of the engineering outcome"},
                        "top_k": {"type": "integer", "minimum": 1, "maximum": 10, "default": 5}
                    },
                    "required": ["goal"]
                }
            }),
            json!({
                "name": "fleet_list_missions",
                "description": "List open-fleet missions with proof tier, autonomy level, activation token budget, and required capabilities.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "proof": {"type": "string", "enum": ["external-run", "self-run", "doctrine-only"]},
                        "category": {"type": "string"}
                    }
                }
            }),
            json!({
                "name": "fleet_get_mission",
                "description": "Fetch a single mission's compact identity contract, composed playbooks, deferred reads, convergence proof, and launch prompt.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "mission": {"type": "string", "description": "Mission name (e.g. review-it, ship-it, clean-sweep)"},
                        "include_body": {"type": "boolean", "default": false}
                    },
                    "required": ["mission"]
                }
            }),
            json!({
                "name": "fleet_floor_check",
                "description": "Run the native Rust floor guard against a base ref to detect silenced checkers, weakened assertions, unfinished markers, or guard-surface edits.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "base": {"type": "string", "default": "origin/main"},
                        "repo": {"type": "string"}
                    }
                }
            }),
            json!({
                "name": "fleet_certification",
                "description": "Inspect the honest provider & harness certification matrix (live-witnessed vs fixture-tested vs source-only vs unsupported).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "provider": {"type": "string"}
                    }
                }
            }),
            json!({
                "name": "fleet_decisions",
                "description": "Read recent durable gate decisions (mechanical, taste, one-way) from docs/DECISIONS.md.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "repo": {"type": "string"},
                        "file": {"type": "string", "description": "Optional decisions ledger path (confined to workspace)"},
                        "limit": {"type": "integer", "minimum": 1, "maximum": 200, "default": 30}
                    }
                }
            }),
            json!({
                "name": "fleet_egress_verify",
                "description": "Verify the content-free SHA-256 hash-chained egress receipt ledger (.orca/egress.jsonl) natively. Fails closed (exit 4) on 0 receipts unless allow_empty is true.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "ledger": {"type": "string", "description": "Optional explicit ledger path (confined to workspace)"},
                        "repo": {"type": "string"},
                        "allow_empty": {"type": "boolean", "default": false, "description": "Explicitly allow an empty (0-receipt) ledger"}
                    }
                }
            }),
            json!({
                "name": "fleet_preflight",
                "description": "Run fail-closed native preflight checks for a mission on a target repository (capability check, quarantine check, non-default BASE guard).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "mission": {"type": "string"},
                        "repo": {"type": "string"},
                        "mode": {"type": "string", "enum": ["readonly", "write"], "default": "readonly"},
                        "base": {"type": "string"},
                        "default": {"type": "string"},
                        "offline": {"type": "boolean", "default": false},
                        "runtime": {"type": "string", "default": "auto"}
                    },
                    "required": ["mission"]
                }
            }),
            json!({
                "name": "fleet_chain_check",
                "description": "Classify or gate a mission terminal state natively per mission-chaining.md (degraded/unknown stop fail-closed).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "terminal": {"type": "string"},
                        "allowed": {"type": "array", "items": {"type": "string"}}
                    },
                    "required": ["terminal"]
                }
            }),
            json!({
                "name": "fleet_session_start",
                "description": "Start a progressive (<5K-token/phase) mission session with enforced receipts and human one-way gates.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "mission": {"type": "string"},
                        "goal": {"type": "string"},
                        "base": {"type": "string", "default": ""},
                        "runtime": {"type": "string", "default": "auto"},
                        "repo": {"type": "string"},
                        "sessions_dir": {"type": "string"}
                    },
                    "required": ["mission", "goal"]
                }
            }),
            json!({
                "name": "fleet_session_list",
                "description": "List progressive mission sessions persisted for a repository.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "repo": {"type": "string"},
                        "sessions_dir": {"type": "string"}
                    }
                }
            }),
            json!({
                "name": "fleet_session_packet",
                "description": "Fetch the <5K-token active phase packet for a progressive mission session.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "session_id": {"type": "string"},
                        "repo": {"type": "string"},
                        "sessions_dir": {"type": "string"}
                    },
                    "required": ["session_id"]
                }
            }),
            json!({
                "name": "fleet_session_approve_gate",
                "description": "Human one-way gate approval boundary (refused over MCP by default so autonomous agents cannot self-approve; operators run `open-fleet session approve` in a terminal or Mission Control UI).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "session_id": {"type": "string"},
                        "gate": {"type": "string"},
                        "actor": {"type": "string"},
                        "rationale": {"type": "string"},
                        "contract_digest": {"type": "string"},
                        "repo": {"type": "string"},
                        "sessions_dir": {"type": "string"}
                    },
                    "required": ["session_id", "gate", "actor", "rationale"]
                }
            }),
            json!({
                "name": "fleet_session_advance",
                "description": "Advance a progressive session by one phase (fail-closed on missing receipts, unapproved gates, or invalid terminals).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "session_id": {"type": "string"},
                        "receipt": {"type": "object"},
                        "terminal_state": {"type": "string"},
                        "repo": {"type": "string"},
                        "sessions_dir": {"type": "string"}
                    },
                    "required": ["session_id"]
                }
            }),
            json!({
                "name": "fleet_solo_review",
                "description": "Run the honest solo-developer verified review lane natively (diff_scope + floor_guard + irreversibility stop-list + build-blind review packet).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "base": {"type": "string", "default": "origin/main"},
                        "repo": {"type": "string"},
                        "lighting": {"type": "string", "enum": ["auto", "lit", "dark-eligible"], "default": "auto"},
                        "nc_command": {"type": "string"},
                        "builder": {"type": "string"},
                        "contract": {"type": "string"}
                    }
                }
            }),
            json!({
                "name": "fleet_readiness",
                "description": "Inspect the honest proof-graduation backlog and multi-harness certification readiness natively.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "check_cert": {"type": "boolean", "default": false}
                    }
                }
            }),
            json!({
                "name": "fleet_verify_manifest",
                "description": "Run native SHA-bound evidence verification (of_verify::verify) on a unit manifest with zero Python startup.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "manifest": {"type": "string"},
                        "base": {"type": "string"},
                        "repo": {"type": "string"},
                        "contract_source": {"type": "string"},
                        "contract_digest": {"type": "string"},
                        "unit_class": {"type": "string"},
                        "execute_nc": {"type": "boolean", "default": false},
                        "nc_command": {"type": "string"},
                        "no_gh": {"type": "boolean", "default": false},
                        "allow_static_nc": {"type": "boolean", "default": false}
                    },
                    "required": ["manifest", "base"]
                }
            }),
            json!({
                "name": "fleet_run_report_check",
                "description": "Check whether a run report binds to its RUN header, signed inventory, and signed verifier transcript natively.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "report": {"type": "string"},
                        "mission": {"type": "string"},
                        "tier": {"type": "string", "enum": ["self-run", "external-run"], "default": "self-run"},
                        "base": {"type": "string"},
                        "root": {"type": "string"}
                    },
                    "required": ["report", "mission"]
                }
            }),
            json!({
                "name": "fleet_events_report",
                "description": "Derive structured run metrics and WIP curves from an append-only .orca/events.jsonl ledger natively.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "repo": {"type": "string"},
                        "log": {"type": "string"},
                        "run": {"type": "string"}
                    }
                }
            }),
            json!({
                "name": "fleet_diff_scope",
                "description": "Classify changed paths natively into SCOPE_* review lenses (no Python required).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "base": {"type": "string"},
                        "strict": {"type": "boolean", "default": false},
                        "repo": {"type": "string"}
                    },
                    "required": ["base"]
                }
            }),
            json!({
                "name": "fleet_quarantine_check",
                "description": "Check the catalog or one mission (with transitive playbook closure) against runtime/quarantine.json natively.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "mission": {"type": "string", "description": "Optional mission name; omit to check the whole catalog"},
                        "root": {"type": "string"}
                    }
                }
            }),
            json!({
                "name": "fleet_proof_status",
                "description": "Summarize every mission's proof tier (doctrine-only / self-run / external-run) and verify proof_evidence containment natively.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "root": {"type": "string"}
                    }
                }
            }),
            json!({
                "name": "fleet_run_demo",
                "description": "Run the negative-control proof demo (self-scoring GREEN vs verify.py RED). The Python server also runs the first-run witness and the safety probes.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "kind": {"type": "string", "enum": ["negative-control"], "default": "negative-control"}
                    }
                }
            }),
        ]
    }

    pub fn resource_definitions(&self) -> Vec<Value> {
        vec![
            json!({
                "uri": "open-fleet://catalog/overview",
                "name": "Catalog Overview",
                "description": "Proof ladder rollup, mission count, quarantine state, and upstream pins.",
                "mimeType": "application/json"
            }),
            json!({
                "uri": "open-fleet://catalog/missions",
                "name": "Mission Catalog",
                "description": "All discoverable outcome-named missions with six-point identity contracts.",
                "mimeType": "application/json"
            }),
            json!({
                "uri": "open-fleet://runtime/capabilities",
                "name": "Runtime Capabilities Matrix",
                "description": "RPI capabilities, providers, harnesses, and per-mission capability requirements.",
                "mimeType": "application/json"
            }),
            json!({
                "uri": "open-fleet://runtime/certification",
                "name": "Provider & Harness Certification",
                "description": "Honest per-cell certification tiers backed by bound run evidence.",
                "mimeType": "application/json"
            }),
            json!({
                "uri": "open-fleet://runtime/pins",
                "name": "Upstream Pins",
                "description": "Pinned commits and witness dates for Orca and upstream methodology packs.",
                "mimeType": "application/json"
            }),
            json!({
                "uri": "open-fleet://runtime/quarantine",
                "name": "Component Quarantine Registry",
                "description": "Human-controlled fail-closed deny-list of quarantined components.",
                "mimeType": "application/json"
            }),
            json!({
                "uri": "open-fleet://governance/decisions",
                "name": "Durable Decision Ledger",
                "description": "Parsed mechanical, taste, and one-way gate decisions from docs/DECISIONS.md.",
                "mimeType": "application/json"
            }),
        ]
    }

    pub fn prompt_definitions(&self) -> Vec<Value> {
        list_missions(&self.root, None, None, false)
            .into_iter()
            .map(|m| {
                json!({
                    "name": format!("mission/{}", m.name),
                    "description": format!("[{}] {}", m.proof, m.summary),
                    "arguments": [{
                        "name": "goal",
                        "description": "Bounded engineering goal, issue, or PR URL",
                        "required": true
                    }]
                })
            })
            .collect()
    }

    pub fn read_resource(&self, uri: &str) -> Result<Value, String> {
        let payload = if uri == "open-fleet://catalog/overview" {
            catalog_overview(&self.root)
        } else if uri == "open-fleet://catalog/missions" {
            serde_json::to_value(list_missions(&self.root, None, None, false))
                .unwrap_or_else(|_| json!([]))
        } else if let Some(name) = uri.strip_prefix("open-fleet://catalog/mission/") {
            let trimmed = name.trim();
            let Some(m) = get_mission(&self.root, trimmed) else {
                return Err(format!("unknown mission: {trimmed}"));
            };
            serde_json::to_value(m).unwrap_or_else(|_| json!({}))
        } else if uri == "open-fleet://runtime/capabilities" {
            load_capabilities(&self.root)
        } else if uri == "open-fleet://runtime/certification" {
            certification_summary(&self.root)
        } else if uri == "open-fleet://runtime/pins" {
            load_pins(&self.root)
        } else if uri == "open-fleet://runtime/quarantine" {
            load_quarantine(&self.root)
        } else if uri == "open-fleet://governance/decisions" {
            read_decisions_summary(&self.repo, 100)
        } else {
            return Err(format!("unknown resource URI: {uri}"));
        };
        Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string()),
            }]
        }))
    }

    pub fn get_prompt(&self, name: &str, arguments: Option<&Value>) -> Result<Value, String> {
        let mission_name = name.strip_prefix("mission/").unwrap_or(name);
        let Some(mission) = get_mission(&self.root, mission_name) else {
            return Err(format!("unknown prompt: {name}"));
        };
        let goal = arguments
            .and_then(|a| a.get("goal"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let text = build_launch_prompt(&mission, goal);
        Ok(json!({
            "description": format!("Launch prompt for {} ({})", mission.name, mission.proof),
            "messages": [{
                "role": "user",
                "content": {"type": "text", "text": text}
            }]
        }))
    }

    pub fn call_tool(&self, name: &str, arguments: Option<&Value>) -> Result<Value, String> {
        let empty = json!({});
        let args = arguments.filter(|v| v.is_object()).unwrap_or(&empty);
        let mut is_error = false;

        let result: Value = match name {
            "fleet_doctor" => match self.resolve_repo(args) {
                Ok(repo) => {
                    let rep = doctor(&repo, env!("CARGO_PKG_VERSION"));
                    serde_json::to_value(rep).unwrap_or_else(|_| json!({}))
                }
                Err(err) => {
                    is_error = true;
                    json!({"ok": false, "error": err})
                }
            },
            "fleet_status" => match self.resolve_repo(args) {
                Ok(repo) => {
                    let db_res = Self::resolve_confined_opt(&repo, args, "db").and_then(|d| {
                        if d.is_some() {
                            Ok(d)
                        } else {
                            Self::resolve_confined_opt(&repo, args, "db_path")
                        }
                    });
                    match db_res {
                        Ok(db_override) => {
                            let ov = catalog_overview(&self.root);
                            let snap = read_workspace_status(&repo, db_override.as_deref());
                            json!({
                                "engine": "rust",
                                "engine_version": env!("CARGO_PKG_VERSION"),
                                "catalog": ov,
                                "workspace": snap,
                            })
                        }
                        Err(err) => {
                            is_error = true;
                            json!({"ok": false, "error": err})
                        }
                    }
                }
                Err(err) => {
                    is_error = true;
                    json!({"ok": false, "error": err})
                }
            },
            "fleet_route_mission" => {
                let goal = args
                    .get("goal")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if goal.is_empty() {
                    is_error = true;
                    json!({"error": "goal is required"})
                } else {
                    let top_k = args.get("top_k").and_then(|v| v.as_u64()).unwrap_or(5) as usize;
                    serde_json::to_value(route_intent(&self.root, goal, top_k))
                        .unwrap_or_else(|_| json!({}))
                }
            }
            "fleet_list_missions" => {
                let proof = args.get("proof").and_then(|v| v.as_str());
                let category = args.get("category").and_then(|v| v.as_str());
                serde_json::to_value(list_missions(&self.root, proof, category, false))
                    .unwrap_or_else(|_| json!([]))
            }
            "fleet_get_mission" => {
                let mname = args
                    .get("mission")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let include_body = args
                    .get("include_body")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                match get_mission(&self.root, mname) {
                    Some(mut m) => {
                        if !include_body {
                            m.body = None;
                        }
                        serde_json::to_value(m).unwrap_or_else(|_| json!({}))
                    }
                    None => {
                        is_error = true;
                        json!({"error": format!("unknown mission: {mname}")})
                    }
                }
            }
            "fleet_floor_check" => match self.resolve_repo(args) {
                Ok(repo) => {
                    let base = args
                        .get("base")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    let cfg = FloorConfig {
                        base,
                        constraints: "CONSTRAINTS.md".to_string(),
                        waivers: "docs/DECISIONS.md".to_string(),
                        repo,
                        quiet: true,
                        json: true,
                    };
                    let out = of_floor::evaluate(&cfg);
                    is_error = out.exit_code != 0;
                    serde_json::to_value(&out).unwrap_or_else(|_| json!({}))
                }
                Err(err) => {
                    is_error = true;
                    json!({"ok": false, "error": err})
                }
            },
            "fleet_certification" => {
                let mut summary = certification_summary(&self.root);
                if let Some(provider) = args.get("provider").and_then(|v| v.as_str()) {
                    if let Some(arr) = summary.get("providers").and_then(|v| v.as_array()).cloned()
                    {
                        let filtered: Vec<Value> = arr
                            .into_iter()
                            .filter(|p| p.get("name").and_then(|n| n.as_str()) == Some(provider))
                            .collect();
                        if let Some(obj) = summary.as_object_mut() {
                            obj.insert("providers".to_string(), Value::Array(filtered));
                        }
                    }
                }
                summary
            }
            "fleet_decisions" => match self.resolve_repo(args) {
                // Reading the ledger never consults the registry: refused rather than ignored
                // (AR-81).
                Ok(_) if !args.get("doors").unwrap_or(&Value::Null).is_null() => {
                    is_error = true;
                    json!({"ok": false, "error": "fleet_decisions takes no doors argument: it lists the ledger's records and does not check them against runtime/one-way-doors.json (`open-fleet decisions check` does)"})
                }
                Ok(repo) => {
                    let file_res = Self::resolve_confined_opt(&repo, args, "file");
                    match file_res {
                        Ok(file_opt) => {
                            let limit = args
                                .get("limit")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(30)
                                .clamp(1, 200) as usize;
                            let target = file_opt.unwrap_or_else(|| repo.join("docs/DECISIONS.md"));
                            read_decisions_summary_from(&target, limit)
                        }
                        Err(err) => {
                            is_error = true;
                            json!({"ok": false, "error": err})
                        }
                    }
                }
                Err(err) => {
                    is_error = true;
                    json!({"ok": false, "error": err})
                }
            },
            "fleet_egress_verify" => match self.resolve_repo(args) {
                Ok(repo) => match Self::resolve_confined_opt(&repo, args, "ledger") {
                    Ok(ledger_opt) => {
                        let ledger = ledger_opt.unwrap_or_else(|| repo.join(".orca/egress.jsonl"));
                        let allow_empty = args
                            .get("allow_empty")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        match load_ledger(&ledger) {
                            Ok(loaded) => {
                                if let Some(broken) = loaded.scan.broken_line {
                                    is_error = true;
                                    json!({
                                        "ok": false,
                                        "exit_code": EXIT_FAIL_CLOSED,
                                        "exists": loaded.exists,
                                        "ledger": ledger.display().to_string(),
                                        "broken_line": broken,
                                        "reason": loaded.scan.reason,
                                        "lines_read": loaded.scan.lines_read,
                                    })
                                } else if loaded.scan.receipts.is_empty() && !allow_empty {
                                    is_error = true;
                                    json!({
                                        "ok": false,
                                        "exit_code": EXIT_NO_RECEIPTS,
                                        "exists": loaded.exists,
                                        "ledger": ledger.display().to_string(),
                                        "receipts": 0,
                                        "head": "(empty)",
                                        "reason": "no receipts in egress ledger (exit 4; pass allow_empty: true only if no off-repo sends were expected)",
                                    })
                                } else {
                                    let head = loaded
                                        .scan
                                        .receipts
                                        .last()
                                        .map(|(_, raw, _)| sha256_hex(raw))
                                        .unwrap_or_else(|| "(empty)".to_string());
                                    json!({
                                        "ok": true,
                                        "exit_code": EXIT_OK,
                                        "exists": loaded.exists,
                                        "ledger": ledger.display().to_string(),
                                        "receipts": loaded.scan.receipts.len(),
                                        "head": head,
                                        "allow_empty": allow_empty,
                                    })
                                }
                            }
                            Err(err) => {
                                is_error = true;
                                json!({"ok": false, "exit_code": EXIT_FAIL_CLOSED, "error": err})
                            }
                        }
                    }
                    Err(err) => {
                        is_error = true;
                        json!({"ok": false, "exit_code": EXIT_FAIL_CLOSED, "error": err})
                    }
                },
                Err(err) => {
                    is_error = true;
                    json!({"ok": false, "exit_code": EXIT_FAIL_CLOSED, "error": err})
                }
            },
            // The schema requires it, and without one no mission's quarantine or capabilities are
            // checked: an "ok" would vouch for a mission nobody named (AR-81).
            "fleet_preflight"
                if args
                    .get("mission")
                    .and_then(|v| v.as_str())
                    .is_none_or(|m| m.trim().is_empty()) =>
            {
                is_error = true;
                json!({"ok": false, "error": "mission is required"})
            }
            "fleet_preflight" => match self.resolve_repo(args) {
                Ok(repo) => {
                    let mission = args
                        .get("mission")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    let mode = args
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .unwrap_or("readonly")
                        .to_string();
                    let runtime = args
                        .get("runtime")
                        .and_then(|v| v.as_str())
                        .unwrap_or("auto")
                        .to_string();
                    let pf_args = of_verify::preflight::PreflightArgs {
                        base: args
                            .get("base")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string()),
                        default_branch: args
                            .get("default")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string()),
                        fork_point: None,
                        mode,
                        require_gitleaks: false,
                        offline: args
                            .get("offline")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        mission,
                        runtime: Some(runtime),
                        strict_native: false,
                        json: true,
                        cwd: Some(repo),
                        catalog_root: Some(self.root.clone()),
                    };
                    let (code, payload, _, _) = of_verify::preflight::evaluate(&pf_args);
                    is_error = code != 0;
                    payload
                }
                Err(err) => {
                    is_error = true;
                    json!({"ok": false, "error": err})
                }
            },
            "fleet_chain_check" => {
                let terminal = args.get("terminal").and_then(|v| v.as_str()).unwrap_or("");
                let canon = of_verify::chain_check::canonical(terminal);
                let cls = of_verify::chain_check::classify(terminal);
                if let Some(arr) = args.get("allowed").and_then(|v| v.as_array()) {
                    let allowed: std::collections::BTreeSet<String> = arr
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect();
                    let (proceed, why) = of_verify::chain_check::gate(terminal, &allowed);
                    is_error = !proceed;
                    json!({
                        "terminal": terminal,
                        "canonical": canon,
                        "class": cls,
                        "proceed": proceed,
                        "reason": why,
                    })
                } else {
                    is_error = cls == "unknown";
                    json!({
                        "terminal": terminal,
                        "canonical": canon,
                        "class": cls,
                    })
                }
            }
            "fleet_session_start" => match self.resolve_repo(args) {
                Ok(repo) => match Self::resolve_confined_opt(&repo, args, "sessions_dir") {
                    Ok(sdir) => {
                        let mission = args.get("mission").and_then(|v| v.as_str()).unwrap_or("");
                        let goal = args.get("goal").and_then(|v| v.as_str()).unwrap_or("");
                        let base = args.get("base").and_then(|v| v.as_str()).unwrap_or("");
                        let runtime = args
                            .get("runtime")
                            .and_then(|v| v.as_str())
                            .unwrap_or("auto");
                        match of_verify::sessions::start_session(
                            &of_verify::sessions::StartSessionArgs {
                                mission,
                                goal,
                                root: &self.root,
                                repo: &repo,
                                sessions_dir: sdir.as_deref(),
                                base_branch: base,
                                runtime,
                            },
                        ) {
                            Ok(v) => v,
                            Err(err) => {
                                is_error = true;
                                json!({"ok": false, "error": err})
                            }
                        }
                    }
                    Err(err) => {
                        is_error = true;
                        json!({"ok": false, "error": err})
                    }
                },
                Err(err) => {
                    is_error = true;
                    json!({"ok": false, "error": err})
                }
            },
            "fleet_session_list" => match self.resolve_repo(args) {
                Ok(repo) => match Self::resolve_confined_opt(&repo, args, "sessions_dir") {
                    Ok(sdir) => json!({
                        "sessions": of_verify::sessions::list_sessions(&repo, sdir.as_deref()),
                    }),
                    Err(err) => {
                        is_error = true;
                        json!({"ok": false, "error": err})
                    }
                },
                Err(err) => {
                    is_error = true;
                    json!({"ok": false, "error": err})
                }
            },
            "fleet_session_packet" => match self.resolve_repo(args) {
                Ok(repo) => match Self::resolve_confined_opt(&repo, args, "sessions_dir") {
                    Ok(sdir) => {
                        let sid = args
                            .get("session_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        match of_verify::sessions::load_session(sid, &repo, sdir.as_deref()) {
                            Ok(st) => of_verify::sessions::build_phase_packet(&st, &self.root),
                            Err(err) => {
                                is_error = true;
                                json!({"ok": false, "error": err})
                            }
                        }
                    }
                    Err(err) => {
                        is_error = true;
                        json!({"ok": false, "error": err})
                    }
                },
                Err(err) => {
                    is_error = true;
                    json!({"ok": false, "error": err})
                }
            },
            "fleet_session_approve_gate" => {
                if !env_flag_enabled("OPEN_FLEET_MCP_ALLOW_HUMAN_GATE") {
                    is_error = true;
                    let sid = args
                        .get("session_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("<session_id>");
                    let gate = args
                        .get("gate")
                        .and_then(|v| v.as_str())
                        .unwrap_or("<gate>");
                    json!({
                        "ok": false,
                        "refused": true,
                        "error": format!(
                            "human one-way gate approval over MCP is refused by default: an autonomous agent must not self-approve a human gate. Have the human operator run `open-fleet session approve {sid} --gate {gate} --actor \"<name>\" --rationale \"<why>\"` in their terminal or approve it in the Mission Control UI (operators may explicitly opt in via OPEN_FLEET_MCP_ALLOW_HUMAN_GATE=1)."
                        ),
                    })
                } else {
                    match self.resolve_repo(args) {
                        Ok(repo) => match Self::resolve_confined_opt(&repo, args, "sessions_dir") {
                            Ok(sdir) => {
                                let sid = args
                                    .get("session_id")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("");
                                let gate = args.get("gate").and_then(|v| v.as_str()).unwrap_or("");
                                let actor =
                                    args.get("actor").and_then(|v| v.as_str()).unwrap_or("");
                                let rationale =
                                    args.get("rationale").and_then(|v| v.as_str()).unwrap_or("");
                                let digest = args
                                    .get("contract_digest")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("");
                                match of_verify::sessions::approve_gate(
                                    &of_verify::sessions::ApproveGateArgs {
                                        session_id: sid,
                                        gate,
                                        actor,
                                        rationale,
                                        contract_digest: digest,
                                        root: &self.root,
                                        repo: &repo,
                                        sessions_dir: sdir.as_deref(),
                                    },
                                ) {
                                    Ok(v) => v,
                                    Err(err) => {
                                        is_error = true;
                                        json!({"ok": false, "error": err})
                                    }
                                }
                            }
                            Err(err) => {
                                is_error = true;
                                json!({"ok": false, "error": err})
                            }
                        },
                        Err(err) => {
                            is_error = true;
                            json!({"ok": false, "error": err})
                        }
                    }
                }
            }
            "fleet_session_advance" => match self.resolve_repo(args) {
                Ok(repo) => match Self::resolve_confined_opt(&repo, args, "sessions_dir") {
                    Ok(sdir) => {
                        let sid = args
                            .get("session_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let receipt = args.get("receipt").and_then(|v| v.as_object()).cloned();
                        let term = args
                            .get("terminal_state")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        match of_verify::sessions::advance_session(
                            &of_verify::sessions::AdvanceSessionArgs {
                                session_id: sid,
                                receipt,
                                terminal_state: term,
                                root: &self.root,
                                repo: &repo,
                                sessions_dir: sdir.as_deref(),
                            },
                        ) {
                            Ok(v) => v,
                            Err(err) => {
                                is_error = true;
                                json!({"ok": false, "error": err})
                            }
                        }
                    }
                    Err(err) => {
                        is_error = true;
                        json!({"ok": false, "error": err})
                    }
                },
                Err(err) => {
                    is_error = true;
                    json!({"ok": false, "error": err})
                }
            },
            "fleet_solo_review" => {
                let nc_command = args
                    .get("nc_command")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !nc_command.is_empty() && !env_flag_enabled("OPEN_FLEET_MCP_ALLOW_EXECUTE_NC") {
                    is_error = true;
                    json!({
                        "ok": false,
                        "error": "nc_command over MCP is disabled by default (fail-closed against arbitrary host command execution). Run `open-fleet solo-review --nc-command ...` in your terminal, or explicitly opt in via OPEN_FLEET_MCP_ALLOW_EXECUTE_NC=1.",
                    })
                } else {
                    match self.resolve_repo(args) {
                        Ok(repo) => match Self::resolve_confined_opt(&repo, args, "contract") {
                            Ok(contract_opt) => {
                                let contract_path = contract_opt
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_default();
                                let sr_args = of_verify::solo_review::SoloReviewArgs {
                                    base: args
                                        .get("base")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("origin/main")
                                        .to_string(),
                                    root: self.root.clone(),
                                    repo,
                                    contract_path,
                                    builder_harness: args
                                        .get("builder")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_string(),
                                    manifest: String::new(),
                                    lighting: args
                                        .get("lighting")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("auto")
                                        .to_string(),
                                    nc_command,
                                    no_gh: true,
                                    transcript_out: String::new(),
                                    transcript_key: String::new(),
                                    packet_out: String::new(),
                                };
                                match of_verify::solo_review::run_solo_review(&sr_args) {
                                    Ok(v) => {
                                        is_error =
                                            !v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
                                        v
                                    }
                                    Err(err) => {
                                        is_error = true;
                                        json!({"ok": false, "error": err})
                                    }
                                }
                            }
                            Err(err) => {
                                is_error = true;
                                json!({"ok": false, "error": err})
                            }
                        },
                        Err(err) => {
                            is_error = true;
                            json!({"ok": false, "error": err})
                        }
                    }
                }
            }
            "fleet_readiness" => {
                let check_cert = args
                    .get("check_cert")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let rep = of_verify::readiness::readiness_report(
                    &self.root,
                    env!("CARGO_PKG_VERSION"),
                    check_cert,
                );
                if let Some(cc) = rep.get("certification_check").and_then(|v| v.as_object()) {
                    is_error = !cc.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
                }
                rep
            }
            "fleet_verify_manifest" => {
                let manifest = args.get("manifest").and_then(|v| v.as_str()).unwrap_or("");
                let base = args.get("base").and_then(|v| v.as_str()).unwrap_or("");
                let execute_nc = args
                    .get("execute_nc")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let nc_command = args
                    .get("nc_command")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());

                if manifest.is_empty() || base.is_empty() {
                    is_error = true;
                    json!({"ok": false, "exit_code": 2, "error": "manifest and base are required"})
                } else if (execute_nc || nc_command.is_some())
                    && !env_flag_enabled("OPEN_FLEET_MCP_ALLOW_EXECUTE_NC")
                {
                    is_error = true;
                    json!({
                        "ok": false,
                        "exit_code": 2,
                        "error": "execute_nc / nc_command execution over MCP is disabled by default (fail-closed against arbitrary host command execution). Run `open-fleet verify --execute-nc ...` in your terminal, or explicitly opt in via OPEN_FLEET_MCP_ALLOW_EXECUTE_NC=1.",
                    })
                } else {
                    match self.resolve_repo(args) {
                        Ok(repo) => {
                            let m_res = confine_path(&repo, manifest);
                            let cs_raw = args
                                .get("contract_source")
                                .and_then(|v| v.as_str())
                                .map(|s| s.trim())
                                .filter(|s| !s.is_empty());
                            let cs_res: Result<Option<String>, String> = match cs_raw {
                                None => Ok(None),
                                Some(src) => confine_path(&repo, src).map(|p| {
                                    let rel = p
                                        .strip_prefix(&repo)
                                        .map(|r| r.display().to_string())
                                        .unwrap_or_else(|_| p.display().to_string());
                                    Some(rel)
                                }),
                            };
                            match (m_res, cs_res) {
                                (Ok(m_path), Ok(contract_source)) => {
                                    let repo_s = repo.display().to_string();
                                    let v_args = of_verify::verify::VerifyArgs {
                                        manifest: m_path.display().to_string(),
                                        base: Some(base.to_string()),
                                        contract_source,
                                        contract_digest: args
                                            .get("contract_digest")
                                            .and_then(|v| v.as_str())
                                            .map(|s| s.to_string()),
                                        unit_class: args
                                            .get("unit_class")
                                            .and_then(|v| v.as_str())
                                            .map(|s| s.to_string()),
                                        execute_nc,
                                        nc_command,
                                        no_gh: args
                                            .get("no_gh")
                                            .and_then(|v| v.as_bool())
                                            .unwrap_or(false),
                                        allow_static_nc: args
                                            .get("allow_static_nc")
                                            .and_then(|v| v.as_bool())
                                            .unwrap_or(false),
                                        git_dir: Some(repo_s.clone()),
                                        evidence_root: Some(repo_s),
                                        ..Default::default()
                                    };
                                    let (code, payload) =
                                        of_verify::verify::verify_manifest_json(&v_args);
                                    is_error = code != 0;
                                    payload
                                }
                                (Err(err), _) | (_, Err(err)) => {
                                    is_error = true;
                                    json!({"ok": false, "exit_code": 2, "error": err})
                                }
                            }
                        }
                        Err(err) => {
                            is_error = true;
                            json!({"ok": false, "exit_code": 2, "error": err})
                        }
                    }
                }
            }
            "fleet_run_report_check" => {
                let report = args.get("report").and_then(|v| v.as_str()).unwrap_or("");
                let mission = args.get("mission").and_then(|v| v.as_str()).unwrap_or("");
                if report.is_empty() || mission.is_empty() {
                    is_error = true;
                    json!({"error": "report and mission are required"})
                } else {
                    match self.resolve_root(args) {
                        Ok(root) => match confine_path(&root, report) {
                            Ok(confined_report) => {
                                let tier = args
                                    .get("tier")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("self-run");
                                let base = args.get("base").and_then(|v| v.as_str());
                                let report_arg = confined_report
                                    .strip_prefix(&root)
                                    .map(|r| r.display().to_string())
                                    .unwrap_or_else(|_| confined_report.display().to_string());
                                let errors = of_verify::run_report::check_report(
                                    &report_arg,
                                    mission,
                                    tier,
                                    &root,
                                    base,
                                );
                                is_error = !errors.is_empty();
                                json!({
                                    "ok": errors.is_empty(),
                                    "report": report_arg,
                                    "mission": mission,
                                    "tier": tier,
                                    "errors": errors,
                                })
                            }
                            Err(err) => {
                                is_error = true;
                                json!({"ok": false, "error": err})
                            }
                        },
                        Err(err) => {
                            is_error = true;
                            json!({"ok": false, "error": err})
                        }
                    }
                }
            }
            "fleet_events_report" => match self.resolve_repo(args) {
                Ok(repo) => match Self::resolve_confined_opt(&repo, args, "log") {
                    Ok(log_opt) => {
                        let log = log_opt.unwrap_or_else(|| repo.join(".orca/events.jsonl"));
                        let run = args.get("run").and_then(|v| v.as_str());
                        match of_ledgers::events::read_log(&log) {
                            Ok((events, file_sha, head)) => {
                                match of_ledgers::events::derive(&events, run, &file_sha, &head) {
                                    Ok(report) => report,
                                    Err(err) => {
                                        is_error = true;
                                        json!({"ok": false, "error": format!("{err:?}")})
                                    }
                                }
                            }
                            Err(err) => {
                                is_error = true;
                                json!({"ok": false, "error": format!("{err:?}")})
                            }
                        }
                    }
                    Err(err) => {
                        is_error = true;
                        json!({"ok": false, "error": err})
                    }
                },
                Err(err) => {
                    is_error = true;
                    json!({"ok": false, "error": err})
                }
            },
            "fleet_diff_scope" => {
                let base = args.get("base").and_then(|v| v.as_str()).unwrap_or("");
                if base.is_empty() {
                    is_error = true;
                    json!({"error": "base is required"})
                } else {
                    match self.resolve_repo(args) {
                        Ok(repo) => {
                            let strict = args
                                .get("strict")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            let (code, payload) =
                                of_verify::diff_scope::scope_to_json(&repo, Some(base), strict);
                            is_error = code != 0;
                            payload
                        }
                        Err(err) => {
                            is_error = true;
                            json!({"ok": false, "error": err})
                        }
                    }
                }
            }
            "fleet_quarantine_check" => match self.resolve_root(args) {
                Ok(root) => {
                    let mission = args
                        .get("mission")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty());
                    let (entries, errors, present) = of_verify::quarantine::load_quarantine(&root);
                    if !errors.is_empty() {
                        is_error = true;
                        json!({"ok": false, "present": present, "errors": errors, "violations": []})
                    } else if !present {
                        is_error = true;
                        json!({
                            "ok": false,
                            "present": false,
                            "errors": ["runtime/quarantine.json not found — failing closed"],
                            "violations": []
                        })
                    } else {
                        let view_res = match mission {
                            Some(m) => of_verify::quarantine::mission_view(&root, m),
                            None => of_verify::quarantine::catalog_view(&root).map(|mut v| {
                                v.missions.clear();
                                v
                            }),
                        };
                        match view_res {
                            Ok(v) => {
                                let found = of_verify::quarantine::violations(&entries, &v);
                                is_error = !found.is_empty();
                                json!({
                                    "ok": found.is_empty(),
                                    "present": true,
                                    "violations": found,
                                })
                            }
                            Err(err) => {
                                is_error = true;
                                json!({"ok": false, "present": true, "errors": [err], "violations": []})
                            }
                        }
                    }
                }
                Err(err) => {
                    is_error = true;
                    json!({"ok": false, "error": err})
                }
            },
            "fleet_proof_status" => match self.resolve_root(args) {
                Ok(root) => {
                    let skills_dir = root.join("skills");
                    if !skills_dir.is_dir() {
                        is_error = true;
                        json!({"error": format!("no skills/ directory under {}", root.display())})
                    } else {
                        let records = of_verify::proof_status::collect(&skills_dir, &root);
                        let rollup = of_verify::proof_status::rollup(&records);
                        let failures = of_verify::proof_status::check_failures(&records);
                        is_error = !failures.is_empty();
                        json!({
                            "ok": failures.is_empty(),
                            "rollup": rollup,
                            "missions": of_verify::proof_status::json_records(&records),
                        })
                    }
                }
                Err(err) => {
                    is_error = true;
                    json!({"ok": false, "error": err})
                }
            },
            // Never one demo in place of another (AR-81).
            "fleet_run_demo" => match args.get("kind").unwrap_or(&Value::Null) {
                Value::Null => run_negative_control(&mut is_error),
                Value::String(kind) if kind == "negative-control" => {
                    run_negative_control(&mut is_error)
                }
                other => {
                    is_error = true;
                    json!({"ok": false, "error": format!("unsupported demo kind {other}: the native server runs only \"negative-control\" (the Python server also runs \"first-run\" and \"probes\")")})
                }
            },
            other => return Err(format!("unknown tool: {other}")),
        };

        let structured = if result.is_object() {
            result.clone()
        } else {
            json!({"items": result})
        };
        Ok(json!({
            "content": [{"type": "text", "text": serde_json::to_string_pretty(&result).unwrap_or_else(|_| "{}".to_string())}],
            "structuredContent": structured,
            "isError": is_error,
        }))
    }

    /// One decoded JSON value off the wire: a message, or a batch (a JSON array) answered by one
    /// array of the answers its requests get (none when it held only notifications). An empty
    /// batch and a message that is not an object are Invalid Requests (AR-54, #811).
    pub fn handle_payload(&self, msg: &Value) -> Option<Value> {
        let invalid = |why: &str| {
            json!({"jsonrpc": "2.0", "id": Value::Null,
                   "error": {"code": -32600, "message": format!("Invalid Request: {why}")}})
        };
        let one = |m: &Value| {
            if m.is_object() {
                self.handle_message(m)
            } else {
                Some(invalid("a JSON-RPC message must be an object"))
            }
        };
        match msg {
            Value::Array(items) if items.is_empty() => Some(invalid("an empty batch")),
            Value::Array(items) => {
                let answers: Vec<Value> = items.iter().filter_map(one).collect();
                (!answers.is_empty()).then_some(Value::Array(answers))
            }
            _ => one(msg),
        }
    }

    pub fn handle_message(&self, msg: &Value) -> Option<Value> {
        let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let req_id = msg.get("id");
        let params = msg.get("params");

        if req_id.is_none()
            && matches!(
                method,
                "notifications/initialized" | "notifications/cancelled" | "initialized"
            )
        {
            return None;
        }
        // Any message without an `id` is a notification: JSON-RPC forbids answering it, and none
        // of this server's methods is run for one (AR-54, #811).
        req_id?;
        let id_val = req_id.cloned().unwrap_or(Value::Null);
        let ok = |res: Value| Some(json!({"jsonrpc": "2.0", "id": id_val, "result": res}));
        let err = |code: i64, message: String| {
            Some(
                json!({"jsonrpc": "2.0", "id": id_val, "error": {"code": code, "message": message}}),
            )
        };

        match method {
            "initialize" => {
                let requested = params
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(PROTOCOL_VERSION);
                let chosen = if SUPPORTED_PROTOCOLS.contains(&requested) {
                    requested
                } else {
                    PROTOCOL_VERSION
                };
                ok(json!({
                    "protocolVersion": chosen,
                    "capabilities": {
                        "tools": {"listChanged": false},
                        "resources": {"subscribe": false, "listChanged": false},
                        "prompts": {"listChanged": false},
                    },
                    "serverInfo": {
                        "name": "open-fleet",
                        "version": self.version,
                    },
                    "instructions": "open-fleet native Rust MCP control plane: route goals to outcome missions with fleet_route_mission, check floor discipline with fleet_floor_check, verify egress receipts with fleet_egress_verify, inspect live state with fleet_status, and inspect certification and decisions natively.",
                }))
            }
            "ping" => ok(json!({})),
            "tools/list" => ok(json!({"tools": self.tool_definitions()})),
            "tools/call" => {
                let tool_name = params
                    .and_then(|p| p.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let tool_args = params.and_then(|p| p.get("arguments"));
                match self.call_tool(tool_name, tool_args) {
                    Ok(res) => ok(res),
                    Err(msg) => err(-32602, msg),
                }
            }
            "resources/list" => ok(json!({"resources": self.resource_definitions()})),
            "resources/read" => {
                let uri = params
                    .and_then(|p| p.get("uri"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match self.read_resource(uri) {
                    Ok(res) => ok(res),
                    Err(msg) => err(-32602, msg),
                }
            }
            "prompts/list" => ok(json!({"prompts": self.prompt_definitions()})),
            "prompts/get" => {
                let pname = params
                    .and_then(|p| p.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let pargs = params.and_then(|p| p.get("arguments"));
                match self.get_prompt(pname, pargs) {
                    Ok(res) => ok(res),
                    Err(msg) => err(-32602, msg),
                }
            }
            _ => err(-32601, format!("Method not found: {method}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FramingMode {
    Jsonl,
    Lsp,
}

enum BoundedLine {
    Eof,
    Line(String),
    TooLong,
}

fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> Result<BoundedLine, String> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let avail = reader.fill_buf().map_err(|e| e.to_string())?;
        if avail.is_empty() {
            if buf.is_empty() {
                return Ok(BoundedLine::Eof);
            }
            let s = String::from_utf8(buf).map_err(|e| format!("non-UTF-8 input: {e}"))?;
            return Ok(BoundedLine::Line(s));
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len() + take > max_bytes {
                reader.consume(take);
                return Ok(BoundedLine::TooLong);
            }
            buf.extend_from_slice(&avail[..take]);
            reader.consume(take);
            let s = String::from_utf8(buf).map_err(|e| format!("non-UTF-8 input: {e}"))?;
            return Ok(BoundedLine::Line(s));
        }
        let chunk_len = avail.len();
        if buf.len() + chunk_len > max_bytes {
            // Drain up to newline or EOF so subsequent framing doesn't desync silently
            reader.consume(chunk_len);
            return Ok(BoundedLine::TooLong);
        }
        buf.extend_from_slice(avail);
        reader.consume(chunk_len);
    }
}

fn parse_lsp_header_line(trimmed: &str, content_length: &mut Option<usize>) -> Result<(), String> {
    let Some((raw_k, raw_v)) = trimmed.split_once(':') else {
        return Err(format!("malformed LSP header: {trimmed:?}"));
    };
    let key = raw_k.trim();
    if key.is_empty() {
        return Err(format!("malformed LSP header (empty name): {trimmed:?}"));
    }
    if key.eq_ignore_ascii_case("content-length") {
        if content_length.is_some() {
            return Err("duplicate Content-Length header".to_string());
        }
        let length: usize = raw_v
            .trim()
            .parse()
            .map_err(|_| format!("invalid Content-Length: {}", raw_v.trim()))?;
        if length > MAX_LSP_CONTENT_LENGTH {
            return Err(format!(
                "Content-Length {length} exceeds maximum allowed {MAX_LSP_CONTENT_LENGTH} bytes"
            ));
        }
        *content_length = Some(length);
    }
    Ok(())
}

fn read_framed_message<R: BufRead>(reader: &mut R) -> Result<Option<(Value, FramingMode)>, String> {
    loop {
        let first_line = match read_bounded_line(reader, MAX_JSONL_LINE_BYTES)? {
            BoundedLine::Eof => return Ok(None),
            BoundedLine::TooLong => {
                return Err(format!(
                    "input line exceeds maximum allowed {MAX_JSONL_LINE_BYTES} bytes"
                ));
            }
            BoundedLine::Line(s) => s,
        };
        let trimmed = first_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Any JSON value on one line is a message (a header line is never JSON): `123` or `null`
        // is then answered as an Invalid Request, as the Python server does (AR-54, #811).
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            return Ok(Some((val, FramingMode::Jsonl)));
        }
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            let val: Value = serde_json::from_str(trimmed).map_err(|e| e.to_string())?;
            return Ok(Some((val, FramingMode::Jsonl)));
        }

        // LSP header block: support arbitrary header order & case-insensitive names.
        if first_line.len() > MAX_LSP_HEADER_LINE_BYTES {
            return Err(format!(
                "LSP header line exceeds maximum allowed {MAX_LSP_HEADER_LINE_BYTES} bytes"
            ));
        }
        let mut content_length: Option<usize> = None;
        let mut header_count: usize = 1;
        parse_lsp_header_line(trimmed, &mut content_length)?;

        let mut saw_blank_terminator = false;
        loop {
            match read_bounded_line(reader, MAX_LSP_HEADER_LINE_BYTES)? {
                BoundedLine::Eof => break,
                BoundedLine::TooLong => {
                    return Err(format!(
                        "LSP header line exceeds maximum allowed {MAX_LSP_HEADER_LINE_BYTES} bytes"
                    ));
                }
                BoundedLine::Line(hdr_line) => {
                    let htrim = hdr_line.trim();
                    if htrim.is_empty() {
                        saw_blank_terminator = true;
                        break;
                    }
                    header_count += 1;
                    if header_count > MAX_LSP_HEADERS {
                        return Err(format!("too many LSP headers (maximum {MAX_LSP_HEADERS})"));
                    }
                    parse_lsp_header_line(htrim, &mut content_length)?;
                }
            }
        }
        if !saw_blank_terminator {
            return Err("unexpected EOF before LSP header terminator".to_string());
        }
        let Some(length) = content_length else {
            return Err("missing Content-Length header in LSP frame".to_string());
        };
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).map_err(|e| e.to_string())?;
        let val: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
        return Ok(Some((val, FramingMode::Lsp)));
    }
}

fn write_framed_message<W: Write>(
    writer: &mut W,
    payload: &Value,
    mode: FramingMode,
) -> io::Result<()> {
    let encoded = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    match mode {
        FramingMode::Lsp => {
            write!(writer, "Content-Length: {}\r\n\r\n", encoded.len())?;
            writer.write_all(&encoded)?;
        }
        FramingMode::Jsonl => {
            writer.write_all(&encoded)?;
            writer.write_all(b"\n")?;
        }
    }
    writer.flush()
}

pub fn serve_stdio(server: &OpenFleetMcpServer) -> i32 {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    loop {
        match read_framed_message(&mut reader) {
            Ok(None) => return 0,
            Ok(Some((msg, mode))) => {
                if let Some(resp) = server.handle_payload(&msg) {
                    if write_framed_message(&mut writer, &resp, mode).is_err() {
                        return 0;
                    }
                }
            }
            Err(err) => {
                let payload = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {"code": -32700, "message": format!("parse error: {err}")},
                });
                let _ = write_framed_message(&mut writer, &payload, FramingMode::Jsonl);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::Mutex;
    use tempfile::TempDir;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn checkout_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("workspace root")
            .to_path_buf()
    }

    #[test]
    fn ar54_non_objects_notifications_and_batches_follow_json_rpc() {
        let tmp = TempDir::new().expect("tmp");
        let srv = OpenFleetMcpServer::new(checkout_root(), tmp.path().to_path_buf());
        let invalid = |v: &Value| v["id"].is_null() && v["error"]["code"] == json!(-32600);
        for msg in [json!(123), Value::Null, json!("x"), json!([])] {
            let answer = srv
                .handle_payload(&msg)
                .expect("an Invalid Request is answered");
            assert!(invalid(&answer), "{msg} -> {answer}");
        }
        for msg in [
            json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed"}),
            json!({"jsonrpc": "2.0", "method": "tools/list"}),
            json!([{"jsonrpc": "2.0", "method": "notifications/x"}]),
        ] {
            assert_eq!(
                srv.handle_payload(&msg),
                None,
                "a notification is never answered: {msg}"
            );
        }
        let batch = json!([
            {"jsonrpc": "2.0", "id": 20, "method": "ping"},
            {"jsonrpc": "2.0", "method": "notifications/x"},
            7,
            {"jsonrpc": "2.0", "id": 21, "method": "ping"}
        ]);
        let answer = srv
            .handle_payload(&batch)
            .expect("a batch with requests is answered");
        let items = answer.as_array().expect("one array");
        assert_eq!(items.len(), 3, "{answer}");
        assert_eq!(items[0], json!({"jsonrpc": "2.0", "id": 20, "result": {}}));
        assert!(invalid(&items[1]), "{answer}");
        assert_eq!(items[2], json!({"jsonrpc": "2.0", "id": 21, "result": {}}));
    }

    #[test]
    fn h11_lsp_framing_accepts_arbitrary_header_order_and_case() {
        let body = r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#;
        let wire = format!(
            "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\ncOnTeNt-LeNgTh: {}\r\nX-Custom: ok\r\n\r\n{}",
            body.len(),
            body
        );
        let mut cursor = Cursor::new(wire.as_bytes());
        let (msg, mode) = read_framed_message(&mut cursor)
            .expect("parse")
            .expect("message");
        assert_eq!(mode, FramingMode::Lsp);
        assert_eq!(msg["id"], 7);
        assert_eq!(msg["method"], "ping");
    }

    #[test]
    fn h11_lsp_framing_rejects_oversized_content_length_and_header_flood() {
        let giant = format!("Content-Length: {}\r\n\r\n{{}}", MAX_LSP_CONTENT_LENGTH + 1);
        let mut c1 = Cursor::new(giant.as_bytes());
        let err1 = read_framed_message(&mut c1).expect_err("must reject oversized Content-Length");
        assert!(err1.contains("exceeds maximum allowed"), "{err1}");

        // Header line > 8 KiB
        let big_hdr = format!(
            "X-Pad: {}\r\nContent-Length: 2\r\n\r\n{{}}",
            "a".repeat(MAX_LSP_HEADER_LINE_BYTES + 128)
        );
        let mut c2 = Cursor::new(big_hdr.as_bytes());
        let err2 = read_framed_message(&mut c2).expect_err("must reject oversized header line");
        assert!(err2.contains("exceeds maximum allowed"), "{err2}");

        // More than MAX_LSP_HEADERS
        let mut flood = String::new();
        for i in 0..=MAX_LSP_HEADERS {
            flood.push_str(&format!("X-H-{i}: v\r\n"));
        }
        flood.push_str("Content-Length: 2\r\n\r\n{}");
        let mut c3 = Cursor::new(flood.as_bytes());
        let err3 = read_framed_message(&mut c3).expect_err("must reject header flood");
        assert!(err3.contains("too many LSP headers"), "{err3}");

        // Premature EOF before blank separator
        let truncated = "Content-Length: 2\r\n";
        let mut c4 = Cursor::new(truncated.as_bytes());
        let err4 = read_framed_message(&mut c4).expect_err("must reject premature EOF");
        assert!(err4.contains("unexpected EOF"), "{err4}");
    }

    #[test]
    fn h11_confine_path_blocks_traversal_outside_abs_and_symlinks() {
        let tmp = TempDir::new().expect("tmp");
        let repo = tmp.path().join("repo");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&repo).expect("mkdir repo");
        fs::create_dir_all(&outside).expect("mkdir outside");
        let secret = outside.join("secret.txt");
        fs::write(&secret, "top-secret").expect("write secret");
        fs::write(repo.join("ok.txt"), "safe").expect("write ok");

        // Valid relative & nonexistent leaf inside repo
        assert!(confine_path(&repo, "ok.txt").is_ok());
        assert!(confine_path(&repo, "subdir/new-file.json").is_ok());

        // Parent traversal & outside absolute path refused
        assert!(confine_path(&repo, "../outside/secret.txt").is_err());
        assert!(confine_path(&repo, secret.to_str().unwrap()).is_err());

        #[cfg(unix)]
        {
            let link = repo.join("escape_link");
            std::os::unix::fs::symlink(&outside, &link).expect("symlink");
            assert!(
                confine_path(&repo, "escape_link/secret.txt").is_err(),
                "symlink to outside must be rejected"
            );
            assert!(
                confine_path(&repo, "escape_link/nonexistent.txt").is_err(),
                "nonexistent leaf under escaping symlink must be rejected"
            );
            let dangling = repo.join("dangling_link");
            std::os::unix::fs::symlink(outside.join("does-not-exist"), &dangling)
                .expect("dangling");
            assert!(
                confine_path(&repo, "dangling_link").is_err(),
                "dangling symlink must fail closed"
            );
        }
    }

    #[test]
    fn h11_mcp_rejects_untrusted_root_and_outside_paths() {
        let root = checkout_root();
        let tmp = TempDir::new().expect("tmp");
        let repo = tmp.path().join("workspace");
        let rogue = tmp.path().join("rogue-root");
        fs::create_dir_all(&repo).expect("mkdir repo");
        fs::create_dir_all(&rogue).expect("mkdir rogue");

        let srv = OpenFleetMcpServer::new(root.clone(), repo.clone());

        // Untrusted root overrides refused
        for tool in [
            "fleet_quarantine_check",
            "fleet_proof_status",
            "fleet_run_report_check",
        ] {
            let mut args = json!({"root": rogue.display().to_string()});
            if tool == "fleet_run_report_check" {
                args["report"] = json!("report.md");
                args["mission"] = json!("ship-it");
            }
            let out = srv.call_tool(tool, Some(&args)).expect("tool response");
            assert_eq!(out["isError"], true, "{tool} must refuse untrusted root");
        }

        // Outside path escapes refused across path-bearing tools
        let escape = tmp.path().join("outside.jsonl").display().to_string();
        let cases = vec![
            ("fleet_events_report", json!({"log": escape})),
            ("fleet_egress_verify", json!({"ledger": escape})),
            ("fleet_session_list", json!({"sessions_dir": "../outside"})),
            ("fleet_status", json!({"db": "../outside/runtime.db"})),
            (
                "fleet_decisions",
                json!({"file": "../outside/DECISIONS.md"}),
            ),
            (
                "fleet_verify_manifest",
                json!({"manifest": "../outside/m.json", "base": "HEAD"}),
            ),
            (
                "fleet_solo_review",
                json!({"base": "HEAD", "contract": "../outside/spec.md"}),
            ),
        ];
        for (tool, args) in cases {
            let out = srv.call_tool(tool, Some(&args)).expect("tool response");
            assert_eq!(
                out["isError"], true,
                "{tool} must reject outside path: {out}"
            );
        }
    }

    /// AR-88 (#811): the contract lists exactly the tools this server serves, and the MCP page
    /// names each tool and resource and how many there are.
    #[test]
    fn ar88_the_docs_list_the_tools_and_resources_this_server_serves() {
        let srv = OpenFleetMcpServer::new(checkout_root(), checkout_root());
        let read = |rel: &str| fs::read_to_string(checkout_root().join(rel)).expect("doc");
        let (contract, page) = (read("CLI-CONTRACT.md"), read("docs/cli-and-mcp.md"));
        let served = |defs: Vec<Value>, key: &str| -> std::collections::BTreeSet<String> {
            defs.iter()
                .map(|d| d[key].as_str().expect("a string").to_string())
                .collect()
        };
        let tools = served(srv.tool_definitions(), "name");
        let resources = served(srv.resource_definitions(), "uri");
        let start = contract.find("native tools (").expect("the tool list");
        let list = &contract[start..];
        let listed: std::collections::BTreeSet<String> = list
            [..list.find("), resources, and prompts").expect("its end")]
            .split('`')
            .filter(|w| w.starts_with("fleet_"))
            .map(str::to_string)
            .collect();
        assert_eq!(listed, tools);
        for name in tools.iter().chain(&resources) {
            assert!(page.contains(&format!("`{name}`")), "{name} is missing");
        }
        assert!(page.contains(&format!(
            "`open-fleet mcp` serves {} tools and {} resources",
            tools.len(),
            resources.len()
        )));
    }

    /// AR-81 (#811): a call without an argument its schema requires is an error, for every tool.
    #[test]
    fn ar81_every_required_argument_is_required_by_its_handler() {
        let tmp = TempDir::new().expect("tmp");
        let srv = OpenFleetMcpServer::new(checkout_root(), tmp.path().to_path_buf());
        let mut checked = 0;
        for tool in srv.tool_definitions() {
            let name = tool["name"].as_str().expect("name");
            let Some(required) = tool["inputSchema"]["required"].as_array() else {
                continue;
            };
            for missing in required {
                let mut args = json!({});
                for key in required.iter().filter(|key| *key != missing) {
                    args[key.as_str().expect("key")] = json!("x");
                }
                let out = srv.call_tool(name, Some(&args)).expect("tool response");
                assert_eq!(out["isError"], true, "{name} without {missing}: {out}");
                checked += 1;
            }
        }
        assert!(
            checked >= 15,
            "only {checked} required arguments were checked"
        );
        for mission in [json!({}), json!({"mission": " "}), json!({"mission": 7})] {
            let out = srv
                .call_tool("fleet_preflight", Some(&mission))
                .expect("tool response");
            assert_eq!(
                out["structuredContent"]["error"], "mission is required",
                "{mission}: {out}"
            );
        }
    }

    /// AR-81 (#811): `fleet_run_demo` runs the demo it was asked for or none, and advertises only
    /// what it runs; `fleet_decisions` refuses the registry it would not read.
    #[test]
    fn ar81_an_argument_the_native_server_does_not_honour_is_refused() {
        let tmp = TempDir::new().expect("tmp");
        let srv = OpenFleetMcpServer::new(checkout_root(), tmp.path().to_path_buf());
        let defs = srv.tool_definitions();
        let schema = |name: &str| {
            let tool = defs.iter().find(|t| t["name"] == name).expect("tool");
            tool["inputSchema"]["properties"].clone()
        };
        assert_eq!(
            schema("fleet_run_demo")["kind"]["enum"],
            json!(["negative-control"])
        );
        assert!(schema("fleet_decisions").get("doors").is_none());
        for kind in [
            json!("first-run"),
            json!("probes"),
            json!("bogus"),
            json!(1),
        ] {
            let out = srv
                .call_tool("fleet_run_demo", Some(&json!({"kind": kind})))
                .expect("tool response");
            assert_eq!(out["isError"], true, "{kind}: {out}");
            let error = out["structuredContent"]["error"].as_str().expect("error");
            assert!(error.contains(&kind.to_string()), "{kind}: {error}");
        }
        for args in [
            json!({}),
            json!({"kind": null}),
            json!({"kind": "negative-control"}),
        ] {
            let out = srv
                .call_tool("fleet_run_demo", Some(&args))
                .expect("tool response");
            // The demo itself needs the built binary, which this crate's tests do not have.
            assert_eq!(
                out["structuredContent"]["self_score_green"], true,
                "{args}: {out}"
            );
        }
        fs::create_dir_all(tmp.path().join("docs")).expect("mkdir");
        fs::write(tmp.path().join("doors.json"), "{}").expect("write");
        for (args, refused) in [
            (json!({"doors": "doors.json"}), true),
            (json!({"doors": null}), false),
            (json!({}), false),
        ] {
            let out = srv
                .call_tool("fleet_decisions", Some(&args))
                .expect("tool response");
            assert_eq!(out["isError"], refused, "{args}: {out}");
        }
    }

    #[test]
    fn h11_mcp_refuses_execute_nc_by_default() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let saved = env::var_os("OPEN_FLEET_MCP_ALLOW_EXECUTE_NC");
        env::remove_var("OPEN_FLEET_MCP_ALLOW_EXECUTE_NC");

        let root = checkout_root();
        let tmp = TempDir::new().expect("tmp");
        let srv = OpenFleetMcpServer::new(root, tmp.path().to_path_buf());

        let out1 = srv
            .call_tool(
                "fleet_verify_manifest",
                Some(&json!({
                    "manifest": "m.json",
                    "base": "HEAD",
                    "execute_nc": true,
                    "nc_command": "echo pwned"
                })),
            )
            .expect("call");
        assert_eq!(out1["isError"], true);
        assert!(
            out1["structuredContent"]["error"]
                .as_str()
                .unwrap_or("")
                .contains("OPEN_FLEET_MCP_ALLOW_EXECUTE_NC=1"),
            "{out1}"
        );

        let out2 = srv
            .call_tool(
                "fleet_solo_review",
                Some(&json!({
                    "base": "HEAD",
                    "nc_command": "echo pwned"
                })),
            )
            .expect("call");
        assert_eq!(out2["isError"], true);
        assert!(
            out2["structuredContent"]["error"]
                .as_str()
                .unwrap_or("")
                .contains("OPEN_FLEET_MCP_ALLOW_EXECUTE_NC=1"),
            "{out2}"
        );

        if let Some(v) = saved {
            env::set_var("OPEN_FLEET_MCP_ALLOW_EXECUTE_NC", v);
        }
    }

    #[test]
    fn h11_mcp_refuses_human_gate_self_approval_by_default() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let saved = env::var_os("OPEN_FLEET_MCP_ALLOW_HUMAN_GATE");
        env::remove_var("OPEN_FLEET_MCP_ALLOW_HUMAN_GATE");

        let root = checkout_root();
        let tmp = TempDir::new().expect("tmp");
        let srv = OpenFleetMcpServer::new(root, tmp.path().to_path_buf());

        let out = srv
            .call_tool(
                "fleet_session_approve_gate",
                Some(&json!({
                    "session_id": "sess-1",
                    "gate": "freeze",
                    "actor": "Alice Operator",
                    "rationale": "trying over MCP"
                })),
            )
            .expect("call");
        assert_eq!(out["isError"], true);
        assert_eq!(out["structuredContent"]["refused"], true);
        let msg = out["structuredContent"]["error"].as_str().unwrap_or("");
        assert!(msg.contains("open-fleet session approve"), "{msg}");
        assert!(msg.contains("Mission Control UI"), "{msg}");

        // Explicit operator opt-in unlocks MCP approval (still enforcing human actor identity!)
        env::set_var("OPEN_FLEET_MCP_ALLOW_HUMAN_GATE", "1");
        let started = srv
            .call_tool(
                "fleet_session_start",
                Some(&json!({
                    "mission": "ship-it",
                    "goal": "Add health check",
                    "base": "fleet/healthz",
                    "sessions_dir": ".orca/sessions"
                })),
            )
            .expect("start");
        assert_eq!(started["isError"], false, "{started}");
        let sid = started["structuredContent"]["session"]["session_id"]
            .as_str()
            .expect("sid")
            .to_string();
        let adv = srv
            .call_tool(
                "fleet_session_advance",
                Some(&json!({
                    "session_id": sid,
                    "receipt": {"ok": true},
                    "sessions_dir": ".orca/sessions"
                })),
            )
            .expect("advance");
        assert_eq!(adv["isError"], false, "{adv}");
        let ok_app = srv
            .call_tool(
                "fleet_session_approve_gate",
                Some(&json!({
                    "session_id": sid,
                    "gate": "freeze",
                    "actor": "Alice Operator",
                    "rationale": "Explicitly approved",
                    "sessions_dir": ".orca/sessions"
                })),
            )
            .expect("approve");
        assert_eq!(ok_app["isError"], false, "{ok_app}");

        if let Some(v) = saved {
            env::set_var("OPEN_FLEET_MCP_ALLOW_HUMAN_GATE", v);
        } else {
            env::remove_var("OPEN_FLEET_MCP_ALLOW_HUMAN_GATE");
        }
    }

    #[test]
    fn h11_egress_verify_fails_closed_on_zero_receipts_unless_allow_empty() {
        let root = checkout_root();
        let tmp = TempDir::new().expect("tmp");
        let srv = OpenFleetMcpServer::new(root, tmp.path().to_path_buf());

        // Missing / 0-receipt ledger fails closed with exit_code 4 by default
        let denied = srv
            .call_tool("fleet_egress_verify", Some(&json!({})))
            .expect("call");
        assert_eq!(denied["isError"], true, "{denied}");
        assert_eq!(denied["structuredContent"]["ok"], false);
        assert_eq!(denied["structuredContent"]["exit_code"], 4);

        // Explicit allow_empty: false also fails closed
        let denied_explicit = srv
            .call_tool("fleet_egress_verify", Some(&json!({"allow_empty": false})))
            .expect("call");
        assert_eq!(denied_explicit["isError"], true);
        assert_eq!(denied_explicit["structuredContent"]["exit_code"], 4);

        // Explicit allow_empty: true succeeds
        let allowed = srv
            .call_tool("fleet_egress_verify", Some(&json!({"allow_empty": true})))
            .expect("call");
        assert_eq!(allowed["isError"], false, "{allowed}");
        assert_eq!(allowed["structuredContent"]["ok"], true);
        assert_eq!(allowed["structuredContent"]["exit_code"], 0);
    }

    #[test]
    fn h11_fleet_status_registered_and_reads_sqlite_readonly() {
        let root = checkout_root();
        let tmp = TempDir::new().expect("tmp");
        let orca = tmp.path().join(".orca");
        fs::create_dir_all(&orca).expect("mkdir .orca");
        let db_path = orca.join("runtime.db");
        {
            let conn = Connection::open(&db_path).expect("open db");
            conn.execute_batch(
                "CREATE TABLE runs (id TEXT, status TEXT);
                 CREATE TABLE tasks (id TEXT, status TEXT);
                 CREATE TABLE dispatches (dispatch_id TEXT, state TEXT);
                 CREATE TABLE gates (id TEXT, status TEXT);
                 CREATE TABLE mq_entries (id TEXT, state TEXT);
                 INSERT INTO runs VALUES ('r1', 'active');
                 INSERT INTO tasks VALUES ('t1', 'done'), ('t2', 'ready');
                 INSERT INTO dispatches VALUES ('d1', 'running');
                 INSERT INTO gates VALUES ('g1', 'open');
                 INSERT INTO mq_entries VALUES ('m1', 'QUEUED');",
            )
            .expect("seed db");
        }

        let srv = OpenFleetMcpServer::new(root, tmp.path().to_path_buf());
        let tool_names: Vec<String> = srv
            .tool_definitions()
            .into_iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str).map(String::from))
            .collect();
        assert!(tool_names.iter().any(|n| n == "fleet_status"));

        let out = srv
            .call_tool("fleet_status", Some(&json!({})))
            .expect("call");
        assert_eq!(out["isError"], false, "{out}");
        let sc = &out["structuredContent"];
        assert_eq!(sc["engine"], "rust");
        assert!(sc["catalog"]["mission_count"].as_u64().unwrap_or(0) >= 22);
        let sum = &sc["workspace"]["runtime_state"]["summary"];
        assert_eq!(sum["runs"], 1);
        assert_eq!(sum["tasks_total"], 2);
        assert_eq!(sum["active_dispatches"], 1);
        assert_eq!(sum["open_gates"], 1);
        assert_eq!(sum["queued_merges"], 1);
        // Must not create -wal or -shm files on read-only status query
        assert!(!orca.join("runtime.db-wal").exists());
        assert!(!orca.join("runtime.db-shm").exists());
    }
}
