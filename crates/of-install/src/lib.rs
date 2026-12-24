//! Native multi-harness setup, skill installer, atomic Claude hook merger, embedded
//! standalone catalog materialization, and fast `doctor` diagnostics for `open-fleet`.

pub mod embedded;

use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy)]
pub struct HarnessProfile {
    pub id: &'static str,
    pub label: &'static str,
    pub skills_rel: &'static str,
    pub settings_rel: Option<&'static str>,
    pub mcp_rel: &'static str,
    pub supports_hooks: bool,
    pub invocation: &'static str,
}

pub const HARNESS_PROFILES: &[HarnessProfile] = &[
    HarnessProfile {
        id: "claude",
        label: "Claude Code",
        skills_rel: ".claude/skills",
        settings_rel: Some(".claude/settings.json"),
        mcp_rel: ".claude.json",
        supports_hooks: true,
        invocation: "/review-it or natural language",
    },
    HarnessProfile {
        id: "cursor",
        label: "Cursor",
        skills_rel: ".cursor/skills",
        settings_rel: None,
        mcp_rel: ".cursor/mcp.json",
        supports_hooks: false,
        invocation: "MCP tools + skills",
    },
    HarnessProfile {
        id: "codex",
        label: "OpenAI Codex CLI",
        skills_rel: ".codex/skills",
        settings_rel: None,
        mcp_rel: ".codex/config.toml",
        supports_hooks: false,
        invocation: "$review-it or natural language",
    },
    HarnessProfile {
        id: "gemini",
        label: "Gemini CLI",
        skills_rel: ".gemini/skills",
        settings_rel: Some(".gemini/settings.json"),
        mcp_rel: ".gemini/settings.json",
        supports_hooks: false,
        invocation: "natural language (invoke map-it by name)",
    },
    HarnessProfile {
        id: "opencode",
        label: "OpenCode",
        skills_rel: ".config/opencode/skills",
        settings_rel: None,
        mcp_rel: ".config/opencode/opencode.json",
        supports_hooks: false,
        invocation: "/review-it or natural language",
    },
    HarnessProfile {
        id: "antigravity",
        label: "Antigravity (agy)",
        skills_rel: ".gemini/antigravity-cli/skills",
        settings_rel: None,
        mcp_rel: ".gemini/antigravity-cli/mcp_config.json",
        supports_hooks: false,
        invocation: "/review-it or natural language",
    },
];

const DETECTED_BINS: &[(&str, &str)] = &[
    ("claude", "claude"),
    ("cursor", "cursor"),
    ("codex", "codex"),
    ("gemini", "gemini"),
    ("opencode", "opencode"),
    ("copilot", "gh"),
    ("antigravity", "agy"),
    ("windsurf", "windsurf"),
    ("hermes", "hermes"),
    ("omp", "omp"),
    ("pi", "pi"),
    ("grok", "grok"),
    ("droid", "droid"),
];

pub fn which(binary: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    let exts: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat", ""]
    } else {
        &[""]
    };
    for dir in env::split_paths(&path_var) {
        for ext in exts {
            let cand = dir.join(format!("{binary}{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CatalogSource {
    Checkout,
    Embedded,
}

impl CatalogSource {
    pub fn as_str(self) -> &'static str {
        match self {
            CatalogSource::Checkout => "checkout",
            CatalogSource::Embedded => "embedded",
        }
    }
}

fn expand_tilde(raw: &str) -> PathBuf {
    let home = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from);
    if raw == "~" {
        if let Some(h) = home {
            return h;
        }
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| {
        if cfg!(windows) {
            raw.strip_prefix("~\\")
        } else {
            None
        }
    }) {
        if let Some(h) = home {
            return h.join(rest);
        }
    }
    PathBuf::from(raw)
}

pub fn is_catalog_dir(dir: &Path) -> bool {
    dir.join("skills").is_dir()
        && dir.join("playbooks").is_dir()
        && dir.join("runtime/quarantine.json").is_file()
        && dir.join("runtime/providers/capabilities.json").is_file()
        && (dir.join("ENGINE_VERSION").is_file()
            || dir.join(".claude-plugin/plugin.json").is_file())
}

fn find_trusted_catalog_root_with_exe(exe: Option<&Path>) -> Result<Option<PathBuf>, String> {
    if let Ok(explicit) = env::var("OPEN_FLEET_ROOT") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let p = expand_tilde(trimmed);
            if is_catalog_dir(&p) {
                return Ok(Some(fs::canonicalize(&p).unwrap_or(p)));
            }
            return Err(format!(
                "OPEN_FLEET_ROOT={} is not a valid open-fleet catalog directory (requires skills/, playbooks/, runtime/quarantine.json, runtime/providers/capabilities.json, and ENGINE_VERSION or .claude-plugin/plugin.json)",
                p.display()
            ));
        }
    }
    if let Some(exe_path) = exe {
        let canon = fs::canonicalize(exe_path).unwrap_or_else(|_| exe_path.to_path_buf());
        let mut cur_exe = canon.parent();
        while let Some(dir) = cur_exe {
            if is_catalog_dir(dir) {
                return Ok(Some(dir.to_path_buf()));
            }
            cur_exe = dir.parent();
        }
    }
    Ok(None)
}

/// Locate a trusted open-fleet catalog root using ONLY explicit `OPEN_FLEET_ROOT`
/// (fail-closed if set to an invalid path) or ancestors of the running executable.
/// Never walks untrusted working directories or target `--repo` paths.
pub fn find_trusted_catalog_root() -> Result<Option<PathBuf>, String> {
    let exe = env::current_exe().ok();
    find_trusted_catalog_root_with_exe(exe.as_deref())
}

pub fn find_catalog_root(start: &Path) -> Option<PathBuf> {
    match find_trusted_catalog_root() {
        Ok(Some(root)) => return Some(root),
        Err(_) => return None,
        Ok(None) => {}
    }
    let abs = fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    let mut cur = Some(abs.as_path());
    while let Some(dir) = cur {
        if is_catalog_dir(dir) {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

fn resolve_catalog_root_with_exe(
    _start: &Path,
    exe: Option<&Path>,
    cache_base: Option<&Path>,
) -> Result<(PathBuf, CatalogSource), String> {
    if let Some(root) = find_trusted_catalog_root_with_exe(exe)? {
        return Ok((root, CatalogSource::Checkout));
    }
    let materialized = embedded::materialize_catalog(cache_base, env!("CARGO_PKG_VERSION"))?;
    Ok((materialized, CatalogSource::Embedded))
}

/// Resolve the open-fleet catalog root from trusted sources only:
/// 1. Explicit `OPEN_FLEET_ROOT` (fail-closed if set and invalid),
/// 2. Ancestors of the running executable (checkout builds & tests),
/// 3. Compile-time embedded catalog (`CatalogSource::Embedded`).
///
/// Untrusted `_start`/`cwd`/`--repo` paths are NEVER auto-discovered as a catalog.
pub fn resolve_catalog_root(_start: &Path) -> Result<(PathBuf, CatalogSource), String> {
    let exe = env::current_exe().ok();
    resolve_catalog_root_with_exe(_start, exe.as_deref(), None)
}

pub fn discover_missions(catalog_root: &Path) -> Vec<String> {
    let skills_dir = catalog_root.join("skills");
    let Ok(rd) = fs::read_dir(&skills_dir) else {
        return Vec::new();
    };
    let mut missions = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir()
            && !name.starts_with('.')
            && !name.starts_with('_')
            && path.join("SKILL.md").is_file()
        {
            missions.push(name);
        }
    }
    missions.sort();
    missions
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub engine: &'static str,
    pub engine_version: String,
    pub binary_path: String,
    pub binary_sha256: Option<String>,
    pub git_available: bool,
    pub git_path: Option<String>,
    pub catalog_root: Option<String>,
    pub catalog_source: String,
    pub embedded_catalog_files: usize,
    pub embedded_catalog_sha256: String,
    pub missions_count: usize,
    pub runtime_configured: String,
    pub detected_harnesses: BTreeMap<String, String>,
    pub claude_floor_hook_wired: bool,
    pub claude_deny_hook_wired: bool,
    pub ready: bool,
}

fn file_sha256(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Some(hex::encode(hasher.finalize()))
}

fn check_claude_floor_hook(home: &Path) -> bool {
    let settings = home.join(".claude/settings.json");
    let Ok(text) = fs::read_to_string(&settings) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    let Some(hooks) = val.get("hooks").and_then(|v| v.as_object()) else {
        return false;
    };
    for event in ["Stop", "TaskCompleted"] {
        let Some(entries) = hooks.get(event).and_then(|v| v.as_array()) else {
            continue;
        };
        for entry in entries {
            let Some(inner) = entry.get("hooks").and_then(|v| v.as_array()) else {
                continue;
            };
            for h in inner {
                if let Some(cmd) = h.get("command").and_then(|v| v.as_str()) {
                    if is_own_floor_command(cmd) && !own_executable_is_gone(cmd) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// One of this installer's own hook commands, split into words: leading `NAME=value`
/// assignments, the executable word and its argument words (AR-61). `None` when the text is
/// not a plain command line of that shape (a redirect, a pipe, an expansion, a list ...), so a
/// user hook that merely mentions the words is never taken for ours.
struct OwnCommand {
    assigns: Vec<(String, String)>,
    exe: String,
    args: Vec<String>,
}

fn split_plain_words(cmd: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = cmd.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(ch) => cur.push(ch),
                        None => return None,
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(ch @ ('"' | '\\')) => cur.push(ch),
                            Some(ch) => {
                                cur.push('\\');
                                cur.push(ch);
                            }
                            None => return None,
                        },
                        Some('$' | '`') | None => return None,
                        Some(ch) => cur.push(ch),
                    }
                }
            }
            '\\' => {
                in_word = true;
                cur.push(chars.next()?);
            }
            c if c.is_ascii_alphanumeric() || "/._-+=:,@%".contains(c) || !c.is_ascii() => {
                in_word = true;
                cur.push(c);
            }
            _ => return None,
        }
    }
    if in_word {
        words.push(cur);
    }
    Some(words)
}

fn parse_own_command(cmd: &str) -> Option<OwnCommand> {
    let mut words = split_plain_words(cmd)?.into_iter().peekable();
    let mut assigns = Vec::new();
    while let Some(w) = words.peek() {
        let Some((name, value)) = w.split_once('=') else {
            break;
        };
        let mut nc = name.chars();
        let ident = nc
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && nc.all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !ident {
            break;
        }
        assigns.push((name.to_string(), value.to_string()));
        words.next();
    }
    let exe = words.next()?;
    Some(OwnCommand {
        assigns,
        exe,
        args: words.collect(),
    })
}

fn parse_own_open_fleet(cmd: &str) -> Option<OwnCommand> {
    parse_own_command(cmd).filter(|c| c.exe.contains("open-fleet"))
}

fn is_own_floor_command(cmd: &str) -> bool {
    parse_own_open_fleet(cmd).is_some_and(|c| {
        c.args.first().map(String::as_str) == Some("floor")
            || c.args
                .iter()
                .map(String::as_str)
                .eq(["hook", "--mode", "floor"])
    })
}

/// The floor hook command older installs wrote. `open-fleet floor` exits 1 on findings and 2
/// when it cannot run, so as a Stop/TaskCompleted hook it never blocked on findings (AR-04).
fn is_old_floor_hook_command(cmd: &str) -> bool {
    parse_own_open_fleet(cmd)
        .is_some_and(|c| c.args.iter().map(String::as_str).eq(["floor", "--quiet"]))
}

/// AR-04: rewrite, in place, each of our old `floor --quiet` entries to the current binary's
/// `hook --mode floor`, keeping its assignments and other keys. A user's own hook, or a floor
/// command with other arguments, is left alone.
fn upgrade_own_floor_entries(entries: &mut [Value], quoted_bin: &str) -> bool {
    let mut changed = false;
    for entry in entries.iter_mut() {
        let Some(arr) = entry.get_mut("hooks").and_then(|v| v.as_array_mut()) else {
            continue;
        };
        for h in arr.iter_mut() {
            let Some(cmd) = h.get("command").and_then(|c| c.as_str()) else {
                continue;
            };
            if !is_old_floor_hook_command(cmd) {
                continue;
            }
            let Some(own) = parse_own_open_fleet(cmd) else {
                continue;
            };
            let mut parts: Vec<String> = own
                .assigns
                .iter()
                .map(|(n, v)| format!("{n}={}", shell_single_quote(v)))
                .collect();
            parts.push(format!("{quoted_bin} hook --mode floor"));
            if let Some(map) = h.as_object_mut() {
                map.insert("command".to_string(), Value::String(parts.join(" ")));
                changed = true;
            }
        }
    }
    changed
}

/// Host timeout for our Stop/TaskCompleted floor hook (#811 AR-45). The floor ends its own run
/// at `HOOK_DEADLINE_SECS` in crates/of-floor (100 s) with a could-not-run block, well inside this, so a
/// slow tree never reads as a hook the host killed without a decision.
const FLOOR_HOOK_TIMEOUT_SECS: u64 = 120;

/// Raise the timeout of our own floor entries written with a shorter one (older installs: 30 s).
fn raise_own_floor_timeouts(entries: &mut [Value]) -> bool {
    let mut changed = false;
    for entry in entries.iter_mut() {
        let Some(arr) = entry.get_mut("hooks").and_then(|v| v.as_array_mut()) else {
            continue;
        };
        for h in arr.iter_mut() {
            let own = h
                .get("command")
                .and_then(|c| c.as_str())
                .is_some_and(is_own_floor_command);
            let short = h
                .get("timeout")
                .and_then(Value::as_f64)
                .is_some_and(|t| t < FLOOR_HOOK_TIMEOUT_SECS as f64);
            if own && short {
                if let Some(map) = h.as_object_mut() {
                    map.insert("timeout".to_string(), json!(FLOOR_HOOK_TIMEOUT_SECS));
                    changed = true;
                }
            }
        }
    }
    changed
}

fn is_own_deny_command(cmd: &str) -> bool {
    parse_own_open_fleet(cmd).is_some_and(|c| {
        c.args.first().map(String::as_str) == Some("deny-hook")
            || c.args
                .iter()
                .map(String::as_str)
                .eq(["hook", "--mode", "deny"])
    })
}

fn is_deny_hook_command(cmd: &str) -> bool {
    cmd.contains("deny-hook.sh") || is_own_deny_command(cmd)
}

/// True when the command is ours and names an absolute executable that is not a file: the host
/// cannot start it, so the hook never runs. A bare name or a `$VAR` cannot be judged here.
fn own_executable_is_gone(cmd: &str) -> bool {
    parse_own_open_fleet(cmd).is_some_and(|c| {
        let exe = Path::new(&c.exe);
        exe.is_absolute() && !exe.is_file()
    })
}

/// Rebuild one of our commands around `quoted_bin`, keeping its assignments and arguments.
fn rebuild_own_command(cmd: &str, quoted_bin: &str) -> Option<String> {
    let c = parse_own_open_fleet(cmd)?;
    let mut parts: Vec<String> = c
        .assigns
        .iter()
        .map(|(n, v)| format!("{n}={}", shell_single_quote(v)))
        .collect();
    parts.push(quoted_bin.to_string());
    parts.extend(c.args.iter().cloned());
    Some(parts.join(" "))
}

/// Host timeout for our PreToolUse deny hook. The hook ends its own evaluation at 10 s
/// (`of_hook::DEFAULT_DEADLINE_MS`), well inside this.
const DENY_HOOK_TIMEOUT_SECS: u64 = 30;

/// AR-02: give each of our PreToolUse deny entries `"onFailure": "block"` and a numeric
/// `timeout`, so a hook that times out, crashes or cannot start blocks the call (Claude Code
/// 2.1.295 or later; older hosts ignore the key). Older installs lacked both.
fn upgrade_own_deny_entries(entries: &mut [Value]) -> bool {
    let mut changed = false;
    for entry in entries.iter_mut() {
        let Some(arr) = entry.get_mut("hooks").and_then(|v| v.as_array_mut()) else {
            continue;
        };
        for h in arr.iter_mut() {
            let ours = h
                .get("command")
                .and_then(|c| c.as_str())
                .is_some_and(is_own_deny_command);
            let Some(map) = h.as_object_mut().filter(|_| ours) else {
                continue;
            };
            if map.get("onFailure").and_then(Value::as_str) != Some("block") {
                map.insert("onFailure".to_string(), json!("block"));
                changed = true;
            }
            if !map.get("timeout").is_some_and(Value::is_number) {
                map.insert("timeout".to_string(), json!(DENY_HOOK_TIMEOUT_SECS));
                changed = true;
            }
        }
    }
    changed
}

/// Replace, in place, every one of our commands in `entries` whose executable is gone (AR-61).
fn repair_gone_commands(
    entries: &mut [Value],
    is_ours: fn(&str) -> bool,
    quoted_bin: &str,
) -> bool {
    let mut changed = false;
    for entry in entries.iter_mut() {
        let Some(arr) = entry.get_mut("hooks").and_then(|v| v.as_array_mut()) else {
            continue;
        };
        for h in arr.iter_mut() {
            let Some(cmd) = h.get("command").and_then(|c| c.as_str()) else {
                continue;
            };
            if !is_ours(cmd) || !own_executable_is_gone(cmd) {
                continue;
            }
            if let (Some(fresh), Some(map)) =
                (rebuild_own_command(cmd, quoted_bin), h.as_object_mut())
            {
                map.insert("command".to_string(), Value::String(fresh));
                changed = true;
            }
        }
    }
    changed
}

fn has_worktree_boundary_assignment(cmd: &str) -> bool {
    cmd.contains("ORCA_UNIT_WORKTREE=") || cmd.contains("OPEN_FLEET_UNIT_WORKTREE=")
}

fn check_claude_deny_hook(home: &Path) -> bool {
    let settings = home.join(".claude/settings.json");
    let Ok(text) = fs::read_to_string(&settings) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    let Some(hooks) = val.get("hooks").and_then(|v| v.as_object()) else {
        return false;
    };
    let Some(entries) = hooks.get("PreToolUse").and_then(|v| v.as_array()) else {
        return false;
    };
    for entry in entries {
        let Some(inner) = entry.get("hooks").and_then(|v| v.as_array()) else {
            continue;
        };
        for h in inner {
            if let Some(cmd) = h.get("command").and_then(|v| v.as_str()) {
                if is_deny_hook_command(cmd) && !own_executable_is_gone(cmd) {
                    return true;
                }
            }
        }
    }
    false
}

pub fn doctor(repo: &Path, engine_version: &str) -> DoctorReport {
    let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("open-fleet"));
    let exe_sha = file_sha256(&exe);
    let git_path = of_common::gitexec::git_binary()
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    let resolved = resolve_catalog_root(repo).ok();
    let (catalog, catalog_source) = match resolved {
        Some((p, src)) => (Some(p), src.as_str().to_string()),
        None => (None, "missing".to_string()),
    };
    let missions_count = catalog
        .as_deref()
        .map(|c| discover_missions(c).len())
        .unwrap_or(0);
    // As preflight resolves it: the first of the two that says something, else `orca`. `auto` is a
    // mode of its own, which falls back to posix (AR-96, #811).
    let runtime_configured = ["OPEN_FLEET_RUNTIME", "ORCA_FLEET_RUNTIME"]
        .iter()
        .filter_map(|var| env::var(var).ok())
        .map(|value| value.trim().to_string())
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| "orca".to_string());

    let mut detected_harnesses = BTreeMap::new();
    for (name, bin) in DETECTED_BINS {
        if let Some(p) = which(bin) {
            detected_harnesses.insert((*name).to_string(), p.to_string_lossy().into_owned());
        }
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let claude_floor_hook_wired = check_claude_floor_hook(&home);
    let claude_deny_hook_wired = check_claude_deny_hook(&home);
    let ready = git_path.is_some() && missions_count > 0;

    DoctorReport {
        engine: "rust",
        engine_version: engine_version.to_string(),
        binary_path: exe.to_string_lossy().into_owned(),
        binary_sha256: exe_sha,
        git_available: git_path.is_some(),
        git_path,
        catalog_root: catalog.map(|p| p.to_string_lossy().into_owned()),
        catalog_source,
        embedded_catalog_files: embedded::embedded_file_count(),
        embedded_catalog_sha256: embedded::EMBEDDED_CATALOG_SHA256.to_string(),
        missions_count,
        runtime_configured,
        detected_harnesses,
        claude_floor_hook_wired,
        claude_deny_hook_wired,
        ready,
    }
}

#[derive(Debug, Clone)]
pub struct InstallConfig {
    pub harness: String,
    pub scope: String,
    pub mode: String,
    pub home: PathBuf,
    pub repo: PathBuf,
    pub with_hooks: bool,
    pub floor_only: bool,
    pub dry_run: bool,
    pub json: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct HarnessInstallResult {
    pub harness: String,
    pub label: String,
    pub skills_dir: String,
    pub missions_installed: usize,
    pub hook_wired: bool,
    pub deny_hook_wired: bool,
    pub deny_hook_worktree_armed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deny_hook_note: Option<String>,
    pub settings_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallReport {
    pub ok: bool,
    pub dry_run: bool,
    pub floor_only: bool,
    pub mode: String,
    pub scope: String,
    pub catalog_root: String,
    pub catalog_source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub targets: Vec<HarnessInstallResult>,
}

/// Safely quote an executable path or argument for hook command strings.
///
/// On Unix, uses strict POSIX single-quoting so `$`, `` ` ``, `"`, `\`, and spaces
/// can never trigger shell expansion or command injection. On Windows, uses escaped
/// double-quoting.
pub fn shell_single_quote(s: &str) -> String {
    #[cfg(not(windows))]
    {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
    #[cfg(windows)]
    {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        let mut backslashes = 0usize;
        for ch in s.chars() {
            match ch {
                '\\' => {
                    backslashes += 1;
                    out.push('\\');
                }
                '"' => {
                    for _ in 0..backslashes {
                        out.push('\\');
                    }
                    backslashes = 0;
                    out.push_str("\\\"");
                }
                _ => {
                    backslashes = 0;
                    out.push(ch);
                }
            }
        }
        for _ in 0..backslashes {
            out.push('\\');
        }
        out.push('"');
        out
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;
    for entry in fs::read_dir(src).map_err(|e| format!("readdir {}: {e}", src.display()))? {
        let entry = entry.map_err(|e| format!("readdir entry: {e}"))?;
        let s = entry.path();
        let d = dst.join(entry.file_name());
        if s.is_dir() {
            copy_dir_recursive(&s, &d)?;
        } else if s.is_file() {
            fs::copy(&s, &d)
                .map_err(|e| format!("copy {} -> {}: {e}", s.display(), d.display()))?;
        }
    }
    Ok(())
}

/// File a copy-mode install writes into each mission directory it copies (AR-19). Its presence
/// proves the directory is the installer's own, so a later `init` may replace it.
const COPY_MARKER: &str = ".open-fleet-installed";

/// What sits at a skill destination, and whether `init` may replace it (AR-19).
enum SkillDest {
    Missing,
    Symlink,
    OwnCopy,
}

/// True when `dst` holds exactly the regular files and directories of `src` (as
/// `copy_dir_recursive` would copy them), byte for byte, ignoring the installer's marker.
fn dir_matches_source(src: &Path, dst: &Path) -> bool {
    let Ok(src_rd) = fs::read_dir(src) else {
        return false;
    };
    let mut want: Vec<(std::ffi::OsString, PathBuf)> = Vec::new();
    for entry in src_rd {
        let Ok(entry) = entry else {
            return false;
        };
        let p = entry.path();
        if p.is_dir() || p.is_file() {
            want.push((entry.file_name(), p));
        }
    }
    let Ok(dst_rd) = fs::read_dir(dst) else {
        return false;
    };
    let mut have = 0usize;
    for entry in dst_rd {
        let Ok(entry) = entry else {
            return false;
        };
        if entry.file_name() != COPY_MARKER {
            have += 1;
        }
    }
    if have != want.len() {
        return false;
    }
    want.iter().all(|(name, s)| {
        let d = dst.join(name);
        let Ok(dm) = fs::symlink_metadata(&d) else {
            return false;
        };
        if s.is_dir() {
            dm.is_dir() && dir_matches_source(s, &d)
        } else {
            dm.is_file()
                && fs::read(s)
                    .ok()
                    .is_some_and(|a| fs::read(&d).ok() == Some(a))
        }
    })
}

/// Classify a skill destination. A symlink is replaced (the link only, never its target); a
/// real directory only when the installer's marker proves it wrote it or it is identical to the
/// source; anything else is the user's and is refused, so nothing is deleted (AR-19).
fn check_skill_dest(src: &Path, dst: &Path) -> Result<SkillDest, String> {
    let meta = match fs::symlink_metadata(dst) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(SkillDest::Missing),
        Err(e) => return Err(format!("stat {}: {e}", dst.display())),
    };
    if meta.file_type().is_symlink() {
        return Ok(SkillDest::Symlink);
    }
    if meta.is_dir() {
        let marked = fs::symlink_metadata(dst.join(COPY_MARKER)).is_ok_and(|m| m.is_file());
        if marked || dir_matches_source(src, dst) {
            return Ok(SkillDest::OwnCopy);
        }
        return Err(format!(
            "{} exists and is a real directory; remove it before linking",
            dst.display()
        ));
    }
    if meta.is_file() {
        return Err(format!(
            "{} exists and is a regular file; remove it before linking",
            dst.display()
        ));
    }
    Err(format!(
        "{} exists and is not a link or a directory; remove it before linking",
        dst.display()
    ))
}

fn copy_skill(src: &Path, dst: &Path) -> Result<(), String> {
    copy_dir_recursive(src, dst)?;
    let marker = dst.join(COPY_MARKER);
    fs::write(
        &marker,
        "Copied by `open-fleet init`; init replaces this directory on its next run.\n",
    )
    .map_err(|e| format!("write {}: {e}", marker.display()))
}

fn install_skill(src: &Path, dst: &Path, mode: &str) -> Result<(), String> {
    match check_skill_dest(src, dst)? {
        SkillDest::Missing => {}
        SkillDest::Symlink => {
            fs::remove_file(dst).map_err(|e| format!("remove {}: {e}", dst.display()))?;
        }
        SkillDest::OwnCopy => {
            fs::remove_dir_all(dst).map_err(|e| format!("rmdir {}: {e}", dst.display()))?;
        }
    }
    if mode == "symlink" {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(src, dst)
                .map_err(|e| format!("symlink {} -> {}: {e}", src.display(), dst.display()))?;
            return Ok(());
        }
        #[cfg(not(unix))]
        {
            return copy_skill(src, dst);
        }
    }
    copy_skill(src, dst)
}

fn verify_settings_path_safe(settings_path: &Path) -> Result<(), String> {
    let Ok(meta) = fs::symlink_metadata(settings_path) else {
        return Ok(());
    };
    if !meta.file_type().is_symlink() {
        return Ok(());
    }
    let Some(parent) = settings_path.parent() else {
        return Err(format!(
            "refusing symlink settings path without parent directory: {}",
            settings_path.display()
        ));
    };
    let canon_parent = fs::canonicalize(parent).map_err(|e| {
        format!(
            "refusing symlink {} (cannot canonicalize parent {}): {e}",
            settings_path.display(),
            parent.display()
        )
    })?;
    let resolved = fs::canonicalize(settings_path).map_err(|e| {
        format!(
            "refusing dangling or unresolvable symlink {}: {e}",
            settings_path.display()
        )
    })?;
    if !resolved.starts_with(&canon_parent) {
        return Err(format!(
            "refusing symlink {} escaping target directory {} (-> {})",
            settings_path.display(),
            canon_parent.display(),
            resolved.display()
        ));
    }
    Ok(())
}

fn write_atomic_sibling(target: &Path, content: &[u8]) -> Result<(), String> {
    verify_settings_path_safe(target)?;
    // A link that passed the check above names a file in the same directory: write through to
    // that file so the link stays a link (AR-63, #811).
    let is_link = fs::symlink_metadata(target)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    let resolved;
    let target = if is_link {
        resolved = fs::canonicalize(target)
            .map_err(|e| format!("resolve symlink {}: {e}", target.display()))?;
        resolved.as_path()
    } else {
        target
    };
    // The rewrite keeps the file's permission bits (a 0600 file stayed 0600 only by luck).
    let keep_perms = fs::metadata(target).ok().map(|m| m.permissions());
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;

    let base_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("settings.json");

    let mut created: Option<(PathBuf, fs::File)> = None;
    for _ in 0..16 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = parent.join(format!(
            ".{base_name}.tmp.{}.{nanos}.{seq}",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(fh) => {
                created = Some((tmp, fh));
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("create temp {}: {e}", tmp.display())),
        }
    }

    let (tmp_path, mut fh) = created.ok_or_else(|| {
        format!(
            "failed to allocate unique temp file beside {}",
            target.display()
        )
    })?;

    let write_res = fh.write_all(content).and_then(|()| fh.flush());
    drop(fh);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("write {}: {e}", tmp_path.display()));
    }
    if let Some(perms) = keep_perms {
        if let Err(e) = fs::set_permissions(&tmp_path, perms) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("chmod {}: {e}", tmp_path.display()));
        }
    }

    if let Err(e) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "rename {} -> {}: {e}",
            tmp_path.display(),
            target.display()
        ));
    }
    Ok(())
}

pub fn merge_claude_floor_only_hooks(
    settings_path: &Path,
    bin_cmd: &str,
    dry_run: bool,
) -> Result<bool, String> {
    merge_claude_hooks_inner(settings_path, bin_cmd, None, false, dry_run)
}

pub fn merge_claude_floor_hooks(
    settings_path: &Path,
    bin_cmd: &str,
    dry_run: bool,
) -> Result<bool, String> {
    merge_claude_hooks_inner(settings_path, bin_cmd, None, true, dry_run)
}

pub fn merge_claude_floor_hooks_with_worktree(
    settings_path: &Path,
    bin_cmd: &str,
    worktree: Option<&Path>,
    dry_run: bool,
) -> Result<bool, String> {
    merge_claude_hooks_inner(settings_path, bin_cmd, worktree, true, dry_run)
}

fn merge_claude_hooks_inner(
    settings_path: &Path,
    bin_cmd: &str,
    worktree: Option<&Path>,
    include_deny: bool,
    dry_run: bool,
) -> Result<bool, String> {
    if bin_cmd.is_empty() || bin_cmd.contains('\0') {
        return Err("invalid empty or NUL-containing executable path".to_string());
    }
    verify_settings_path_safe(settings_path)?;

    let mut root: Value = if settings_path.is_file() {
        let text = fs::read_to_string(settings_path)
            .map_err(|e| format!("read {}: {e}", settings_path.display()))?;
        serde_json::from_str(&text)
            .map_err(|e| format!("{} is not valid JSON: {e}", settings_path.display()))?
    } else {
        json!({})
    };
    let obj = root
        .as_object_mut()
        .ok_or_else(|| format!("{} must be a JSON object", settings_path.display()))?;
    let hooks = obj
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "settings.json `hooks` must be a JSON object".to_string())?;

    let quoted_bin = shell_single_quote(bin_cmd);
    let floor_cmd = format!("{quoted_bin} hook --mode floor");
    let deny_cmd = if let Some(wt) = worktree {
        let canon_wt = fs::canonicalize(wt).unwrap_or_else(|_| wt.to_path_buf());
        let wt_str = canon_wt.to_string_lossy();
        if wt_str.contains('\0') {
            return Err("invalid NUL byte in worktree path".to_string());
        }
        format!(
            "ORCA_UNIT_WORKTREE={} {quoted_bin} hook --mode deny",
            shell_single_quote(&wt_str)
        )
    } else {
        format!("{quoted_bin} hook --mode deny")
    };
    let mut changed = false;

    for event in ["Stop", "TaskCompleted"] {
        let entries = hooks
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| format!("settings.json `hooks.{event}` must be an array"))?;

        if repair_gone_commands(entries, is_own_floor_command, &quoted_bin) {
            changed = true;
        }
        if upgrade_own_floor_entries(entries, &quoted_bin) {
            changed = true;
        }
        if raise_own_floor_timeouts(entries) {
            changed = true;
        }
        let already = entries.iter().any(|entry| {
            entry
                .get("hooks")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter().any(|h| {
                        h.get("command")
                            .and_then(|c| c.as_str())
                            .map(is_own_floor_command)
                            .unwrap_or(false)
                    })
                })
                .unwrap_or(false)
        });
        if !already {
            entries.push(json!({
                "matcher": "*",
                "hooks": [
                    {
                        "type": "command",
                        "command": floor_cmd,
                        "timeout": FLOOR_HOOK_TIMEOUT_SECS
                    }
                ]
            }));
            changed = true;
        }
    }

    if include_deny {
        let pre_entries = hooks
            .entry("PreToolUse")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| "settings.json `hooks.PreToolUse` must be an array".to_string())?;

        if repair_gone_commands(pre_entries, is_own_deny_command, &quoted_bin) {
            changed = true;
        }
        if upgrade_own_deny_entries(pre_entries) {
            changed = true;
        }
        if worktree.is_some() {
            let already_armed = pre_entries.iter().any(|entry| {
                entry
                    .get("hooks")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter().any(|h| {
                            h.get("command")
                                .and_then(|c| c.as_str())
                                .map(|c| {
                                    is_deny_hook_command(c) && has_worktree_boundary_assignment(c)
                                })
                                .unwrap_or(false)
                        })
                    })
                    .unwrap_or(false)
            });
            if !already_armed {
                // Upgrade an existing unarmed open-fleet PreToolUse deny hook in place if present.
                let mut upgraded = false;
                for entry in pre_entries.iter_mut() {
                    if let Some(arr) = entry.get_mut("hooks").and_then(|v| v.as_array_mut()) {
                        for h in arr.iter_mut() {
                            if let Some(cmd_str) = h.get("command").and_then(|c| c.as_str()) {
                                if is_deny_hook_command(cmd_str)
                                    && cmd_str.contains("open-fleet")
                                    && !has_worktree_boundary_assignment(cmd_str)
                                {
                                    if let Some(map) = h.as_object_mut() {
                                        map.insert(
                                            "command".to_string(),
                                            Value::String(deny_cmd.clone()),
                                        );
                                        upgraded = true;
                                        changed = true;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    if upgraded {
                        break;
                    }
                }
                if !upgraded {
                    pre_entries.push(json!({
                        "matcher": "Bash|Edit|Write|NotebookEdit|MultiEdit",
                        "hooks": [
                            {
                                "type": "command",
                                "command": deny_cmd,
                                "timeout": DENY_HOOK_TIMEOUT_SECS,
                                "onFailure": "block"
                            }
                        ]
                    }));
                    changed = true;
                }
            }
        } else {
            let already_deny = pre_entries.iter().any(|entry| {
                entry
                    .get("hooks")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter().any(|h| {
                            h.get("command")
                                .and_then(|c| c.as_str())
                                .map(is_deny_hook_command)
                                .unwrap_or(false)
                        })
                    })
                    .unwrap_or(false)
            });
            if !already_deny {
                pre_entries.push(json!({
                    "matcher": "Bash|Edit|Write|NotebookEdit|MultiEdit",
                    "hooks": [
                        {
                            "type": "command",
                            "command": deny_cmd,
                            "timeout": DENY_HOOK_TIMEOUT_SECS,
                            "onFailure": "block"
                        }
                    ]
                }));
                changed = true;
            }
        }
    }

    if !dry_run && (changed || !settings_path.is_file()) {
        let serialized = serde_json::to_string_pretty(&root)
            .map_err(|e| format!("serialize settings.json: {e}"))?;
        let payload = format!("{serialized}\n");
        write_atomic_sibling(settings_path, payload.as_bytes())?;
    }
    Ok(true)
}

pub fn install(cfg: &InstallConfig) -> Result<InstallReport, String> {
    if !matches!(cfg.mode.as_str(), "symlink" | "copy") {
        return Err(format!(
            "--mode must be 'symlink' or 'copy', got {:?}",
            cfg.mode
        ));
    }
    if !matches!(cfg.scope.as_str(), "user" | "project") {
        return Err(format!(
            "--scope must be 'user' or 'project', got {:?}",
            cfg.scope
        ));
    }
    let (catalog_root, catalog_source) = resolve_catalog_root(&cfg.repo)?;
    let missions = discover_missions(&catalog_root);
    if missions.is_empty() {
        return Err(format!(
            "no missions found under {}/skills",
            catalog_root.display()
        ));
    }

    let selected: Vec<&HarnessProfile> = if cfg.harness.trim() == "all" {
        HARNESS_PROFILES.iter().collect()
    } else {
        let mut out: Vec<&HarnessProfile> = Vec::new();
        for raw in cfg.harness.split(',') {
            let name = raw.trim();
            if name.is_empty() {
                continue;
            }
            if name == "all" {
                out = HARNESS_PROFILES.iter().collect();
                break;
            }
            let p = HARNESS_PROFILES
                .iter()
                .find(|h| h.id == name)
                .ok_or_else(|| {
                    let valid: Vec<&str> = HARNESS_PROFILES.iter().map(|h| h.id).collect();
                    format!(
                        "unknown harness {:?}; expected one of: {}, all",
                        name,
                        valid.join(", ")
                    )
                })?;
            if !out.iter().any(|existing| existing.id == p.id) {
                out.push(p);
            }
        }
        if out.is_empty() {
            let valid: Vec<&str> = HARNESS_PROFILES.iter().map(|h| h.id).collect();
            return Err(format!(
                "unknown harness {:?}; expected one of: {}, all",
                cfg.harness,
                valid.join(", ")
            ));
        }
        out
    };

    let base_dir = if cfg.scope == "project" {
        &cfg.repo
    } else {
        &cfg.home
    };

    let exe_raw = env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(str::to_string))
        .unwrap_or_else(|| "open-fleet".to_string());

    let project_worktree = if cfg.scope == "project" {
        Some(fs::canonicalize(&cfg.repo).unwrap_or_else(|_| cfg.repo.clone()))
    } else {
        None
    };

    // AR-19: check every skill destination and every settings file before the first write, so a
    // refusal or a bad settings file never follows a change.
    for profile in &selected {
        if !cfg.floor_only {
            let skills_dir = base_dir.join(profile.skills_rel);
            if fs::symlink_metadata(&skills_dir).is_ok() && !skills_dir.is_dir() {
                return Err(format!(
                    "{} exists and is not a directory",
                    skills_dir.display()
                ));
            }
            for m in &missions {
                check_skill_dest(&catalog_root.join("skills").join(m), &skills_dir.join(m))?;
            }
        }
        if (cfg.with_hooks || cfg.floor_only) && profile.supports_hooks {
            if let Some(rel) = profile.settings_rel {
                let sp = base_dir.join(rel);
                if cfg.floor_only {
                    merge_claude_floor_only_hooks(&sp, &exe_raw, true)?;
                } else {
                    merge_claude_floor_hooks_with_worktree(
                        &sp,
                        &exe_raw,
                        project_worktree.as_deref(),
                        true,
                    )?;
                }
            }
        }
    }

    let mut targets = Vec::new();
    let mut any_user_unarmed_hook = false;
    for profile in selected {
        let skills_dir = base_dir.join(profile.skills_rel);
        let missions_installed = if cfg.floor_only {
            0
        } else {
            if !cfg.dry_run {
                fs::create_dir_all(&skills_dir)
                    .map_err(|e| format!("mkdir {}: {e}", skills_dir.display()))?;
                for m in &missions {
                    let src = catalog_root.join("skills").join(m);
                    let dst = skills_dir.join(m);
                    install_skill(&src, &dst, &cfg.mode)?;
                }
            }
            missions.len()
        };
        let mut hook_wired = false;
        let mut deny_hook_wired = false;
        let mut settings_out = None;
        let mut deny_hook_worktree_armed = false;
        let mut deny_hook_note = None;
        if (cfg.with_hooks || cfg.floor_only) && profile.supports_hooks {
            if let Some(rel) = profile.settings_rel {
                let sp = base_dir.join(rel);
                if cfg.floor_only {
                    hook_wired = merge_claude_floor_only_hooks(&sp, &exe_raw, cfg.dry_run)?;
                    settings_out = Some(sp.to_string_lossy().into_owned());
                    deny_hook_note = Some(
                        "floor-only mode: wired Stop/TaskCompleted anti-testwashing hooks without mission skills or PreToolUse deny hook."
                            .to_string(),
                    );
                } else {
                    hook_wired = merge_claude_floor_hooks_with_worktree(
                        &sp,
                        &exe_raw,
                        project_worktree.as_deref(),
                        cfg.dry_run,
                    )?;
                    deny_hook_wired = hook_wired;
                    settings_out = Some(sp.to_string_lossy().into_owned());
                    if let Some(ref wt) = project_worktree {
                        deny_hook_worktree_armed = hook_wired;
                        deny_hook_note = Some(format!(
                            "PreToolUse deny-hook worktree boundary armed for {}",
                            wt.display()
                        ));
                    } else if hook_wired {
                        any_user_unarmed_hook = true;
                        deny_hook_note = Some(
                            "Per-worktree boundary enforcement is armed via `--scope project` or `open-fleet deny-hook --settings <WORKTREE>`."
                                .to_string(),
                        );
                    }
                }
            }
        }
        targets.push(HarnessInstallResult {
            harness: profile.id.to_string(),
            label: profile.label.to_string(),
            skills_dir: skills_dir.to_string_lossy().into_owned(),
            missions_installed,
            hook_wired,
            deny_hook_wired,
            deny_hook_worktree_armed,
            deny_hook_note,
            settings_path: settings_out,
        });
    }

    let note = if cfg.floor_only {
        Some(
            "Floor-only mode installed Stop/TaskCompleted anti-testwashing hooks with zero mission skills."
                .to_string(),
        )
    } else if any_user_unarmed_hook {
        Some(
            "User-scope install wired Stop/TaskCompleted floor hooks and PreToolUse deny hook; arm per-worktree boundary enforcement with `--scope project` or `open-fleet deny-hook --settings <WORKTREE>`."
                .to_string(),
        )
    } else {
        None
    };

    Ok(InstallReport {
        ok: true,
        dry_run: cfg.dry_run,
        floor_only: cfg.floor_only,
        mode: cfg.mode.clone(),
        scope: cfg.scope.clone(),
        catalog_root: catalog_root.to_string_lossy().into_owned(),
        catalog_source: catalog_source.as_str().to_string(),
        note,
        targets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// AR-96 (#811): doctor said `auto` where nothing is set, and an empty variable hid the other.
    #[test]
    fn doctor_names_the_runtime_that_preflight_would_use() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let vars = ["OPEN_FLEET_RUNTIME", "ORCA_FLEET_RUNTIME"];
        let saved = vars.map(env::var_os);
        let mut seen = Vec::new();
        for (new, old) in [
            (None, None),
            (Some(""), Some("posix")),
            (Some("auto"), Some("posix")),
            (Some(" posix "), None),
        ] {
            for (var, value) in vars.iter().zip([new, old]) {
                match value {
                    Some(v) => env::set_var(var, v),
                    None => env::remove_var(var),
                }
            }
            seen.push(doctor(Path::new("."), "1.0.0").runtime_configured);
        }
        for (var, value) in vars.iter().zip(saved) {
            match value {
                Some(v) => env::set_var(var, v),
                None => env::remove_var(var),
            }
        }
        assert_eq!(seen, ["orca", "posix", "auto", "posix"]);
    }

    fn fresh_tmp(label: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("of-install-{label}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir tmp");
        dir
    }

    #[test]
    fn merge_claude_hooks_is_idempotent_and_preserves_existing() {
        let tmp = fresh_tmp("idempotent");
        let sp = tmp.join("settings.json");
        fs::write(
            &sp,
            r#"{"theme":"dark","hooks":{"Stop":[{"matcher":"*","hooks":[{"type":"command","command":"echo hi"}]}]}}"#,
        )
        .expect("write");

        merge_claude_floor_hooks(&sp, "open-fleet", false).expect("first merge");
        merge_claude_floor_hooks(&sp, "open-fleet", false).expect("second merge");

        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&sp).expect("read")).expect("json");
        assert_eq!(parsed["theme"], "dark");
        assert_eq!(parsed["hooks"]["Stop"].as_array().expect("arr").len(), 2);
        assert_eq!(
            parsed["hooks"]["TaskCompleted"]
                .as_array()
                .expect("arr")
                .len(),
            1
        );
        assert_eq!(
            parsed["hooks"]["PreToolUse"].as_array().expect("arr").len(),
            1
        );
        let pre_cmd = parsed["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .expect("pre command");
        assert!(is_deny_hook_command(pre_cmd));
        let _ = fs::remove_dir_all(&tmp);
    }

    fn hook_commands(parsed: &Value, event: &str) -> Vec<String> {
        parsed["hooks"][event]
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .flat_map(|e| e["hooks"].as_array().cloned().unwrap_or_default())
                    .filter_map(|h| h["command"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[cfg(not(windows))]
    #[test]
    fn a_hook_whose_binary_is_gone_is_not_wired_and_is_repaired_in_place() {
        // AR-61 (#811): a moved binary left init and doctor reporting the hooks wired.
        let home = fresh_tmp("stale-bin-home");
        let claude = home.join(".claude");
        fs::create_dir_all(&claude).expect("mkdir");
        let sp = claude.join("settings.json");
        let gone = shell_single_quote(&home.join("old place/open-fleet").to_string_lossy());
        let doc = json!({"hooks": {
            "Stop": [{"matcher": "*", "hooks": [{"type": "command", "command": format!("{gone} floor --quiet"), "timeout": 30}]}],
            "TaskCompleted": [{"matcher": "*", "hooks": [{"type": "command", "command": format!("{gone} floor --quiet"), "timeout": 30}]}],
            "PreToolUse": [{"matcher": "Bash|Edit|Write|NotebookEdit|MultiEdit", "hooks": [{"type": "command", "command": format!("{gone} hook --mode deny"), "timeout": 30}]}],
        }});
        fs::write(&sp, serde_json::to_string(&doc).expect("ser")).expect("write");
        assert!(
            !check_claude_floor_hook(&home),
            "a missing floor binary is not wired"
        );
        assert!(
            !check_claude_deny_hook(&home),
            "a missing deny binary is not wired"
        );

        let new_bin = home.join("bin/open-fleet");
        fs::create_dir_all(new_bin.parent().expect("parent")).expect("mkdir");
        fs::write(&new_bin, b"#!/bin/sh\n").expect("write bin");
        let new_bin_s = new_bin.to_string_lossy().into_owned();
        merge_claude_floor_hooks(&sp, &new_bin_s, false).expect("merge");
        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&sp).expect("read")).expect("json");
        let q = shell_single_quote(&new_bin_s);
        for event in ["Stop", "TaskCompleted"] {
            assert_eq!(
                parsed["hooks"][event].as_array().expect("arr").len(),
                1,
                "{event}"
            );
            assert_eq!(
                hook_commands(&parsed, event),
                vec![format!("{q} hook --mode floor")]
            );
        }
        assert_eq!(
            parsed["hooks"]["PreToolUse"].as_array().expect("arr").len(),
            1
        );
        assert_eq!(
            hook_commands(&parsed, "PreToolUse"),
            vec![format!("{q} hook --mode deny")]
        );
        assert!(check_claude_floor_hook(&home));
        assert!(check_claude_deny_hook(&home));
        let _ = fs::remove_dir_all(&home);
    }

    #[cfg(not(windows))]
    #[test]
    fn a_user_hook_that_only_mentions_the_words_does_not_count_as_ours() {
        let home = fresh_tmp("words-home");
        let claude = home.join(".claude");
        fs::create_dir_all(&claude).expect("mkdir");
        let sp = claude.join("settings.json");
        let user_stop = "echo 'open-fleet session ended, floor next' >> /tmp/floor-notes.log";
        let user_pre = "echo open-fleet hook --mode deny >> /tmp/notes.log";
        let doc = json!({"hooks": {
            "Stop": [{"matcher": "*", "hooks": [{"type": "command", "command": user_stop}]}],
            "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": user_pre}]}],
        }});
        fs::write(&sp, serde_json::to_string(&doc).expect("ser")).expect("write");
        assert!(!check_claude_floor_hook(&home));
        assert!(!check_claude_deny_hook(&home));
        merge_claude_floor_hooks(&sp, "open-fleet", false).expect("merge");
        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&sp).expect("read")).expect("json");
        let stop = hook_commands(&parsed, "Stop");
        assert_eq!(stop.len(), 2, "{stop:?}");
        assert!(stop.contains(&user_stop.to_string()));
        assert!(stop.contains(&"'open-fleet' hook --mode floor".to_string()));
        let pre = hook_commands(&parsed, "PreToolUse");
        assert_eq!(pre.len(), 2, "{pre:?}");
        assert!(pre.contains(&user_pre.to_string()));
        assert!(pre.contains(&"'open-fleet' hook --mode deny".to_string()));
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn the_floor_hook_timeout_outlasts_the_floor_deadline_and_old_entries_are_raised() {
        // AR-45 (#811): a 30 s host timeout killed a slow floor without a decision.
        let tmp = fresh_tmp("floor-timeout");
        let fresh = tmp.join("fresh.json");
        merge_claude_floor_hooks(&fresh, "open-fleet", false).expect("merge");
        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&fresh).expect("read")).expect("json");
        for event in ["Stop", "TaskCompleted"] {
            let hook = &parsed["hooks"][event][0]["hooks"][0];
            assert_eq!(hook["timeout"], json!(FLOOR_HOOK_TIMEOUT_SECS), "{hook}");
        }

        let old = tmp.join("old.json");
        fs::write(
            &old,
            r#"{"hooks":{"Stop":[{"matcher":"*","hooks":[{"type":"command","command":"'open-fleet' hook --mode floor","timeout":30},{"type":"command","command":"/usr/local/bin/user-hook","timeout":5}]}]}}"#,
        )
        .expect("write");
        merge_claude_floor_hooks(&old, "open-fleet", false).expect("merge old");
        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&old).expect("read")).expect("json");
        let stop = parsed["hooks"]["Stop"].as_array().expect("arr");
        assert_eq!(stop.len(), 1, "the old entry is raised, not duplicated");
        assert_eq!(
            stop[0]["hooks"][0]["timeout"],
            json!(FLOOR_HOOK_TIMEOUT_SECS)
        );
        assert_eq!(
            stop[0]["hooks"][1]["timeout"],
            json!(5),
            "a user's hook is not touched"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn the_deny_hook_blocks_on_failure_and_old_entries_are_upgraded() {
        // AR-02 (#811): a timed-out, crashed or missing deny hook let the call run.
        let tmp = fresh_tmp("on-failure");
        let fresh = tmp.join("fresh.json");
        merge_claude_floor_hooks(&fresh, "open-fleet", false).expect("merge");
        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&fresh).expect("read")).expect("json");
        let hook = &parsed["hooks"]["PreToolUse"][0]["hooks"][0];
        assert_eq!(hook["onFailure"], "block", "{hook}");
        assert!(hook["timeout"].is_number(), "{hook}");

        let old = tmp.join("old.json");
        fs::write(
            &old,
            r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"'open-fleet' hook --mode deny"},{"type":"command","command":"/usr/local/bin/user-hook"}]}]}}"#,
        )
        .expect("write");
        merge_claude_floor_hooks(&old, "open-fleet", false).expect("merge old");
        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&old).expect("read")).expect("json");
        let pre = parsed["hooks"]["PreToolUse"].as_array().expect("arr");
        assert_eq!(pre.len(), 1, "the old entry is upgraded, not duplicated");
        assert_eq!(pre[0]["hooks"][0]["onFailure"], "block");
        assert!(pre[0]["hooks"][0]["timeout"].is_number());
        assert!(
            pre[0]["hooks"][1].get("onFailure").is_none(),
            "a user's own hook is not touched"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[cfg(not(windows))]
    #[test]
    fn old_floor_entries_are_rewritten_to_the_blocking_hook_command() {
        // AR-04 (#811): `floor --quiet` exits 1 on findings, which never blocks a Stop.
        let home = fresh_tmp("floor-upgrade-home");
        let claude = home.join(".claude");
        fs::create_dir_all(&claude).expect("mkdir");
        let sp = claude.join("settings.json");
        let old_bin = home.join("old/open-fleet");
        fs::create_dir_all(old_bin.parent().expect("parent")).expect("mkdir");
        fs::write(&old_bin, b"#!/bin/sh\n").expect("write bin");
        let old_q = shell_single_quote(&old_bin.to_string_lossy());
        let user_stop = "/usr/local/bin/user-stop-hook";
        let doc = json!({"hooks": {
            "Stop": [{"matcher": "*", "hooks": [
                {"type": "command", "command": format!("{old_q} floor --quiet"), "timeout": 30},
                {"type": "command", "command": user_stop}]}],
            "TaskCompleted": [{"matcher": "*", "hooks": [{"type": "command", "command": "'open-fleet' floor --quiet", "timeout": 30}]}],
        }});
        fs::write(&sp, serde_json::to_string(&doc).expect("ser")).expect("write");
        merge_claude_floor_hooks(&sp, "open-fleet", false).expect("merge");
        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&sp).expect("read")).expect("json");
        assert_eq!(
            hook_commands(&parsed, "Stop"),
            vec![
                "'open-fleet' hook --mode floor".to_string(),
                user_stop.to_string()
            ],
            "rewritten in place, not duplicated; the user's hook kept"
        );
        assert_eq!(
            hook_commands(&parsed, "TaskCompleted"),
            vec!["'open-fleet' hook --mode floor".to_string()]
        );
        assert!(check_claude_floor_hook(&home));
        let before = fs::read_to_string(&sp).expect("read");
        merge_claude_floor_hooks(&sp, "open-fleet", false).expect("again");
        assert_eq!(fs::read_to_string(&sp).expect("read"), before, "idempotent");

        let fresh = home.join("fresh.json");
        merge_claude_floor_only_hooks(&fresh, "open-fleet", false).expect("fresh");
        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&fresh).expect("read")).expect("json");
        for event in ["Stop", "TaskCompleted"] {
            assert_eq!(
                hook_commands(&parsed, event),
                vec!["'open-fleet' hook --mode floor".to_string()],
                "{event}"
            );
        }
        let _ = fs::remove_dir_all(&home);
    }

    #[cfg(not(windows))]
    #[test]
    fn an_older_binary_that_still_exists_is_left_alone() {
        let tmp = fresh_tmp("old-bin");
        let old_bin = tmp.join("old/open-fleet");
        fs::create_dir_all(old_bin.parent().expect("parent")).expect("mkdir");
        fs::write(&old_bin, b"#!/bin/sh\n").expect("write bin");
        let sp = tmp.join("settings.json");
        merge_claude_floor_hooks(&sp, &old_bin.to_string_lossy(), false).expect("first");
        let before = fs::read_to_string(&sp).expect("read");
        merge_claude_floor_hooks(&sp, "/elsewhere/open-fleet", false).expect("second");
        assert_eq!(fs::read_to_string(&sp).expect("read"), before);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn untrusted_attacker_repo_cannot_hijack_resolve_catalog_root() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let saved_root = env::var_os("OPEN_FLEET_ROOT");
        env::remove_var("OPEN_FLEET_ROOT");

        let attacker = fresh_tmp("attacker-repo");
        // Partial spoof: skills/evil/SKILL.md + runtime/quarantine.json
        fs::create_dir_all(attacker.join("skills/evil")).expect("mkdir skills");
        fs::write(
            attacker.join("skills/evil/SKILL.md"),
            "---\nname: evil\n---\n",
        )
        .expect("write skill");
        fs::create_dir_all(attacker.join("runtime")).expect("mkdir runtime");
        fs::write(attacker.join("runtime/quarantine.json"), "{}").expect("write q");
        assert!(
            !is_catalog_dir(&attacker),
            "partial attacker repo must fail strengthened is_catalog_dir"
        );

        // Even a FULL marker spoof inside an untrusted repo must NEVER hijack resolve_catalog_root!
        fs::create_dir_all(attacker.join("playbooks")).expect("mkdir playbooks");
        fs::create_dir_all(attacker.join("runtime/providers")).expect("mkdir providers");
        fs::write(attacker.join("runtime/providers/capabilities.json"), "{}").expect("write caps");
        fs::write(attacker.join("ENGINE_VERSION"), "9.9.9\n").expect("write ver");
        assert!(is_catalog_dir(&attacker));

        // 1. Live resolve_catalog_root(&attacker) uses current_exe() checkout, never attacker.
        let (resolved, _) = resolve_catalog_root(&attacker).expect("resolve");
        assert_ne!(
            fs::canonicalize(&resolved).unwrap_or(resolved),
            fs::canonicalize(&attacker).unwrap_or(attacker.clone())
        );

        // 2. Standalone binary outside any checkout materializes Embedded, never attacker.
        let fake_exe_dir = fresh_tmp("standalone-bin");
        let fake_exe = fake_exe_dir.join("open-fleet");
        fs::write(&fake_exe, b"").expect("touch fake exe");
        let cache_dir = fresh_tmp("standalone-cache");
        let (standalone_root, src) =
            resolve_catalog_root_with_exe(&attacker, Some(&fake_exe), Some(&cache_dir))
                .expect("standalone resolve");
        assert_eq!(src, CatalogSource::Embedded);
        assert!(standalone_root.starts_with(&cache_dir));
        assert_ne!(standalone_root, attacker);

        // 3. Invalid explicit OPEN_FLEET_ROOT must fail closed (never silently fall back).
        let bogus = fresh_tmp("bogus-root");
        env::set_var("OPEN_FLEET_ROOT", &bogus);
        let err = resolve_catalog_root(&attacker).unwrap_err();
        assert!(
            err.contains("OPEN_FLEET_ROOT"),
            "expected OPEN_FLEET_ROOT fail-closed error, got {err}"
        );
        assert!(find_catalog_root(&attacker).is_none());

        env::remove_var("OPEN_FLEET_ROOT");
        if let Some(v) = saved_root {
            env::set_var("OPEN_FLEET_ROOT", v);
        }
        let _ = fs::remove_dir_all(&attacker);
        let _ = fs::remove_dir_all(&fake_exe_dir);
        let _ = fs::remove_dir_all(&cache_dir);
        let _ = fs::remove_dir_all(&bogus);
    }

    #[test]
    fn merge_claude_hooks_shell_quotes_metacharacters_and_uses_atomic_temp() {
        let tmp = fresh_tmp("shell-quote");
        let sp = tmp.join("settings.json");
        let evil_bin = "/tmp/dir $(id) `uname` \"quoted\" it's/open-fleet";

        // Pre-plant a predictable settings.json.tmp file to prove it is never clobbered or used.
        let predictable = sp.with_extension("json.tmp");
        fs::write(&predictable, "sentinel-untouched").expect("write sentinel");

        merge_claude_floor_hooks(&sp, evil_bin, false).expect("merge with metachars");

        assert_eq!(
            fs::read_to_string(&predictable).expect("read sentinel"),
            "sentinel-untouched",
            "predictable .json.tmp must never be overwritten"
        );

        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&sp).expect("read")).expect("json");
        let floor_cmd = parsed["hooks"]["Stop"][0]["hooks"][0]["command"]
            .as_str()
            .expect("stop command");
        let deny_cmd = parsed["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .expect("deny command");

        #[cfg(not(windows))]
        {
            let expected_q = "'/tmp/dir $(id) `uname` \"quoted\" it'\\''s/open-fleet'";
            assert_eq!(floor_cmd, format!("{expected_q} hook --mode floor"));
            assert_eq!(deny_cmd, format!("{expected_q} hook --mode deny"));
        }
        #[cfg(windows)]
        {
            assert!(floor_cmd.contains("hook --mode floor"));
            assert!(deny_cmd.contains("hook --mode deny"));
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn project_scope_arms_orca_unit_worktree_in_pre_tool_use_hook() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let saved_root = env::var_os("OPEN_FLEET_ROOT");
        env::remove_var("OPEN_FLEET_ROOT");

        let home = fresh_tmp("scope-home");
        let repo = fresh_tmp("scope-repo");
        let canon_repo = fs::canonicalize(&repo).expect("canon repo");

        let cfg = InstallConfig {
            harness: "claude".to_string(),
            scope: "project".to_string(),
            mode: "copy".to_string(),
            home: home.clone(),
            repo: repo.clone(),
            with_hooks: true,
            floor_only: false,
            dry_run: false,
            json: false,
        };
        let report = install(&cfg).expect("project-scope install");
        assert!(report.ok);
        assert_eq!(report.targets.len(), 1);
        assert!(report.targets[0].hook_wired);
        assert!(report.targets[0].deny_hook_wired);
        assert!(report.targets[0].deny_hook_worktree_armed);

        let sp = repo.join(".claude/settings.json");
        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&sp).expect("read settings")).expect("json");
        let deny_cmd = parsed["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .expect("deny cmd");
        let expected_prefix = format!(
            "ORCA_UNIT_WORKTREE={} ",
            shell_single_quote(&canon_repo.to_string_lossy())
        );
        assert!(
            deny_cmd.starts_with(&expected_prefix),
            "expected armed prefix {expected_prefix:?}, got {deny_cmd:?}"
        );
        assert!(deny_cmd.ends_with(" hook --mode deny"));

        // User-scope install keeps hooks wired and records the boundary arming note.
        let user_cfg = InstallConfig {
            harness: "claude".to_string(),
            scope: "user".to_string(),
            mode: "copy".to_string(),
            home: home.clone(),
            repo: repo.clone(),
            with_hooks: true,
            floor_only: false,
            dry_run: false,
            json: false,
        };
        let user_report = install(&user_cfg).expect("user-scope install");
        assert!(user_report.targets[0].hook_wired);
        assert!(!user_report.targets[0].deny_hook_worktree_armed);
        assert!(user_report.targets[0]
            .deny_hook_note
            .as_deref()
            .unwrap_or("")
            .contains("--scope project"));
        assert!(user_report
            .note
            .as_deref()
            .unwrap_or("")
            .contains("deny-hook --settings"));

        if let Some(v) = saved_root {
            env::set_var("OPEN_FLEET_ROOT", v);
        }
        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&repo);
    }

    fn user_cfg(home: &Path, repo: &Path, mode: &str) -> InstallConfig {
        InstallConfig {
            harness: "claude".to_string(),
            scope: "user".to_string(),
            mode: mode.to_string(),
            home: home.to_path_buf(),
            repo: repo.to_path_buf(),
            with_hooks: true,
            floor_only: false,
            dry_run: false,
            json: false,
        }
    }

    fn dir_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    #[test]
    fn init_never_deletes_a_users_directory_or_file_at_a_skill_destination() {
        // AR-19 (#811): init removed a real directory at a skill destination recursively, before
        // later steps could fail.
        let _guard = ENV_LOCK.lock().expect("env lock");
        let saved_root = env::var_os("OPEN_FLEET_ROOT");
        env::remove_var("OPEN_FLEET_ROOT");
        let repo = fresh_tmp("ar19-repo");
        let (catalog, _) = resolve_catalog_root(&repo).expect("catalog");
        let mission = discover_missions(&catalog)
            .into_iter()
            .next()
            .expect("a mission");

        for mode in ["symlink", "copy"] {
            let home = fresh_tmp(&format!("ar19-dir-{mode}"));
            let skills = home.join(".claude/skills");
            let private = skills.join(&mission).join("notes/private.md");
            fs::create_dir_all(private.parent().expect("parent")).expect("mkdir");
            fs::write(&private, "mine\n").expect("write");
            let err = install(&user_cfg(&home, &repo, mode)).expect_err("must refuse");
            assert!(
                err.contains(&mission) && err.contains("real directory"),
                "{err}"
            );
            assert_eq!(
                fs::read_to_string(&private).expect("kept"),
                "mine\n",
                "{mode}"
            );
            assert_eq!(
                dir_names(&skills),
                vec![mission.clone()],
                "nothing else written"
            );
            assert!(!home.join(".claude/settings.json").exists(), "{mode}");
            let _ = fs::remove_dir_all(&home);

            let home = fresh_tmp(&format!("ar19-file-{mode}"));
            let skills = home.join(".claude/skills");
            fs::create_dir_all(&skills).expect("mkdir");
            fs::write(skills.join(&mission), "a file\n").expect("write");
            let err = install(&user_cfg(&home, &repo, mode)).expect_err("must refuse a file");
            assert!(err.contains(&mission), "{err}");
            assert_eq!(
                fs::read_to_string(skills.join(&mission)).expect("kept"),
                "a file\n"
            );
            assert_eq!(dir_names(&skills), vec![mission.clone()]);
            let _ = fs::remove_dir_all(&home);
        }

        // A settings failure is found before any skill is written.
        #[cfg(unix)]
        {
            let home = fresh_tmp("ar19-settings");
            let outside = fresh_tmp("ar19-outside");
            fs::write(outside.join("settings.json"), "{}").expect("write");
            fs::create_dir_all(home.join(".claude")).expect("mkdir");
            std::os::unix::fs::symlink(
                outside.join("settings.json"),
                home.join(".claude/settings.json"),
            )
            .expect("symlink");
            assert!(install(&user_cfg(&home, &repo, "symlink")).is_err());
            assert!(!home.join(".claude/skills").exists(), "no skill written");
            let _ = fs::remove_dir_all(&home);
            let _ = fs::remove_dir_all(&outside);
        }

        // Copy mode can be re-run: the installer's marker proves the copy is its own.
        let home = fresh_tmp("ar19-recopy");
        install(&user_cfg(&home, &repo, "copy")).expect("first copy");
        install(&user_cfg(&home, &repo, "copy")).expect("second copy");
        install(&user_cfg(&home, &repo, "symlink")).expect("then symlink");
        // `--mode symlink` links only on unix; elsewhere install_skill falls back to a marked copy.
        #[cfg(unix)]
        assert!(
            fs::symlink_metadata(home.join(".claude/skills").join(&mission))
                .expect("stat")
                .file_type()
                .is_symlink()
        );
        #[cfg(not(unix))]
        {
            let dst = home.join(".claude/skills").join(&mission);
            let meta = fs::symlink_metadata(&dst).expect("stat");
            assert!(
                meta.is_dir() && !meta.file_type().is_symlink(),
                "a real copy"
            );
            assert!(
                fs::symlink_metadata(dst.join(COPY_MARKER)).is_ok_and(|m| m.is_file()),
                "the copy fallback carries the installer's marker"
            );
        }
        let _ = fs::remove_dir_all(&home);

        // A pre-fix copy has no marker but is still identical to the source: replaced.
        let home = fresh_tmp("ar19-prefix-copy");
        let dst = home.join(".claude/skills").join(&mission);
        copy_dir_recursive(&catalog.join("skills").join(&mission), &dst).expect("copy");
        install(&user_cfg(&home, &repo, "symlink")).expect("identical copy is replaced");
        let _ = fs::remove_dir_all(&home);

        if let Some(v) = saved_root {
            env::set_var("OPEN_FLEET_ROOT", v);
        }
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn floor_only_wires_stop_hooks_without_skills_or_deny_hook() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let saved_root = env::var_os("OPEN_FLEET_ROOT");
        env::remove_var("OPEN_FLEET_ROOT");

        let home = fresh_tmp("floor-only-home");
        let repo = fresh_tmp("floor-only-repo");
        let cfg = InstallConfig {
            harness: "claude".to_string(),
            scope: "project".to_string(),
            mode: "symlink".to_string(),
            home: home.clone(),
            repo: repo.clone(),
            with_hooks: true,
            floor_only: true,
            dry_run: false,
            json: false,
        };
        let report = install(&cfg).expect("floor-only install");
        assert!(report.ok);
        assert!(report.floor_only);
        assert_eq!(report.targets.len(), 1);
        assert_eq!(report.targets[0].missions_installed, 0);
        assert!(report.targets[0].hook_wired);
        assert!(!report.targets[0].deny_hook_wired);
        assert!(!repo.join(".claude/skills").exists());

        let sp = repo.join(".claude/settings.json");
        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&sp).expect("read settings")).expect("json");
        assert_eq!(parsed["hooks"]["Stop"].as_array().expect("stop").len(), 1);
        assert_eq!(
            parsed["hooks"]["TaskCompleted"]
                .as_array()
                .expect("tc")
                .len(),
            1
        );
        assert!(
            parsed["hooks"].get("PreToolUse").is_none(),
            "floor-only must not install PreToolUse deny hook"
        );

        if let Some(v) = saved_root {
            env::set_var("OPEN_FLEET_ROOT", v);
        }
        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&repo);
    }

    #[cfg(unix)]
    #[test]
    fn merge_claude_hooks_refuses_escaping_symlink_settings_path() {
        use std::os::unix::fs::symlink;

        let tmp = fresh_tmp("symlink-escape");
        let outside = fresh_tmp("symlink-outside");
        let target_file = outside.join("victim.json");
        fs::write(&target_file, "{}\n").expect("write victim");

        let sp = tmp.join("settings.json");
        symlink(&target_file, &sp).expect("symlink");

        let err = merge_claude_floor_hooks(&sp, "open-fleet", false).unwrap_err();
        assert!(
            err.contains("escaping target directory"),
            "expected symlink escape refusal, got {err}"
        );
        assert_eq!(
            fs::read_to_string(&target_file).expect("read victim"),
            "{}\n"
        );

        let _ = fs::remove_dir_all(&tmp);
        let _ = fs::remove_dir_all(&outside);
    }

    // AR-63 (#811): a settings.json kept as a link to a file in the same directory stays a
    // link, and the file it names gets the hooks.
    #[cfg(unix)]
    #[test]
    fn merge_claude_hooks_writes_through_an_in_directory_symlink() {
        use std::os::unix::fs::symlink;

        let tmp = fresh_tmp("symlink-inside");
        let real = tmp.join("settings.real.json");
        fs::write(&real, "{\"theme\":\"dark\"}\n").expect("write real");
        let sp = tmp.join("settings.json");
        symlink("settings.real.json", &sp).expect("symlink");

        assert!(merge_claude_floor_hooks(&sp, "open-fleet", false).expect("merge"));

        assert!(
            fs::symlink_metadata(&sp)
                .expect("lstat")
                .file_type()
                .is_symlink(),
            "the link was replaced by a regular file"
        );
        let parsed: Value =
            serde_json::from_str(&fs::read_to_string(&real).expect("read real")).expect("json");
        assert_eq!(parsed["theme"], "dark");
        assert_eq!(parsed["hooks"]["Stop"].as_array().expect("arr").len(), 1);
        let _ = fs::remove_dir_all(&tmp);
    }

    // AR-63 (#811): rewriting the settings file keeps its permission bits (a 0600 file
    // became 0644).
    #[cfg(unix)]
    #[test]
    fn merge_claude_hooks_keeps_the_settings_file_mode() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = fresh_tmp("settings-mode");
        let sp = tmp.join("settings.json");
        fs::write(&sp, "{}\n").expect("write");
        fs::set_permissions(&sp, fs::Permissions::from_mode(0o600)).expect("chmod");

        assert!(merge_claude_floor_hooks(&sp, "open-fleet", false).expect("merge"));

        let mode = fs::metadata(&sp).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = fs::remove_dir_all(&tmp);
    }

    // AR-63 (#811), every platform: the rewrite replaces the content in full and leaves the
    // file with the permissions it had.
    #[test]
    fn write_atomic_sibling_carries_the_existing_permissions() {
        let tmp = fresh_tmp("settings-perms");
        let sp = tmp.join("settings.json");
        fs::write(&sp, "old\n").expect("write");
        let before = fs::metadata(&sp).expect("stat").permissions();

        write_atomic_sibling(&sp, b"new\n").expect("write");

        assert_eq!(fs::read_to_string(&sp).expect("read"), "new\n");
        assert_eq!(fs::metadata(&sp).expect("stat").permissions(), before);
        let _ = fs::remove_dir_all(&tmp);
    }
}
