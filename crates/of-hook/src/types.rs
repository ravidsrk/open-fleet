//! Shared types, environment configuration, and JSON decision formatting for `of-hook`.

use of_install::find_trusted_catalog_root;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Sentinel recorded when a nested body cannot be parsed/split cleanly.
pub const UNSPLIT_SENTINEL: &str = "\x00UNSPLIT";

/// Private-use sentinel representing a quoted newline inside token values.
pub const QNL: char = '\u{E000}';

/// Private-use sentinel representing a literal carriage return (`\r`, 0x0D) inside token values.
pub const QCR: char = '\u{E001}';

pub fn truthy_opt(v: Option<&str>) -> bool {
    matches!(v, Some(s) if !s.is_empty() && s != "0")
}

pub fn truthy_env(name: &str) -> bool {
    env::var(name)
        .ok()
        .as_deref()
        .is_some_and(|s| !s.is_empty() && s != "0")
}

pub fn non_empty_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|s| !s.is_empty())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionKind {
    Ask,
    Deny,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoWriteKind {
    Write,
    Blind,
}

#[derive(Debug, Clone)]
pub struct HookConfig {
    pub unit_worktree: Option<String>,
    pub dh_self: Option<PathBuf>,
    pub current_exe: Option<PathBuf>,
    pub hook_strict: bool,
    pub hook_readonly: bool,
    pub headless_strict: bool,
    pub goose_mode: bool,
    pub cwd: PathBuf,
    pub groot: PathBuf,
    pub gself: BTreeSet<PathBuf>,
    pub egress_sibling: Option<PathBuf>,
    pub state_db: Option<String>,
    pub worker_id: String,
    pub run_id: String,
    pub home: String,
    pub cache_dir: Option<String>,
    pub jcode_tool_name: Option<String>,
}

impl HookConfig {
    pub fn from_env() -> Self {
        let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let cwd_real = fs::canonicalize(&cwd).unwrap_or_else(|_| cwd.clone());

        let unit_worktree = non_empty_env("OPEN_FLEET_UNIT_WORKTREE")
            .or_else(|| non_empty_env("ORCA_UNIT_WORKTREE"));

        let current_exe = env::current_exe()
            .ok()
            .map(|p| fs::canonicalize(&p).unwrap_or(p));

        let dh_self = resolve_canonical_hook_script(&cwd_real, current_exe.as_deref());

        let groot = match unit_worktree.as_deref() {
            Some(wt) => fs::canonicalize(wt).unwrap_or_else(|_| PathBuf::from(wt)),
            None => cwd_real.clone(),
        };

        let mut gself = BTreeSet::new();
        for env_key in ["DH_SELF", "OPEN_FLEET_DENY_HOOK", "ORCA_DENY_HOOK_PATH"] {
            if let Some(p) = non_empty_env(env_key) {
                let pb = PathBuf::from(&p);
                gself.insert(fs::canonicalize(&pb).unwrap_or(pb));
            }
        }
        if let Some(ref s) = dh_self {
            gself.insert(fs::canonicalize(s).unwrap_or_else(|_| s.clone()));
        }
        if let Some(ref exe) = current_exe {
            gself.insert(exe.clone());
        }

        let egress_sibling = resolve_egress_sibling(
            dh_self.as_deref(),
            &cwd_real,
            current_exe.as_deref(),
            unit_worktree.as_deref(),
        );

        let jcode_tool_name = non_empty_env("JCODE_HOOK_TOOL_NAME");
        let hook_strict = truthy_env("ORCA_HOOK_STRICT_EXIT")
            || truthy_env("OPEN_FLEET_HOOK_STRICT_EXIT")
            || truthy_env("OPEN_FLEET_HOOK_EXIT2")
            || jcode_tool_name.is_some();

        let hook_readonly = truthy_env("OPEN_FLEET_HOOK_READONLY")
            || truthy_env("ORCA_HOOK_READONLY")
            || env::var("OPEN_FLEET_SANDBOX_PROFILE").ok().as_deref() == Some("ro")
            || env::var("ORCA_SANDBOX_PROFILE").ok().as_deref() == Some("ro");

        let headless_strict = truthy_env("CODEX_CI")
            || truthy_env("CODEX_SANDBOX")
            || truthy_env("OPEN_FLEET_HEADLESS_STRICT");

        let goose_mode = truthy_env("GOOSE_MODE");

        let state_db =
            non_empty_env("OPEN_FLEET_STATE_DB").or_else(|| non_empty_env("ORCA_FLEET_STATE_DB"));

        let worker_id = non_empty_env("OPEN_FLEET_WORKER_ID")
            .or_else(|| non_empty_env("ORCA_WORKER_ID"))
            .or_else(|| non_empty_env("OPEN_FLEET_DISPATCH_ID"))
            .or_else(|| non_empty_env("ORCA_DISPATCH_ID"))
            .or_else(|| non_empty_env("OPEN_FLEET_TERMINAL_HANDLE"))
            .or_else(|| non_empty_env("ORCA_TERMINAL_HANDLE"))
            .unwrap_or_else(|| {
                if let Some(ref wt) = unit_worktree {
                    let r = fs::canonicalize(wt).unwrap_or_else(|_| PathBuf::from(wt));
                    format!("wt:{}", r.display())
                } else {
                    "worker".to_string()
                }
            });

        let run_id = non_empty_env("OPEN_FLEET_RUN_ID")
            .or_else(|| non_empty_env("ORCA_RUN_ID"))
            .unwrap_or_else(|| "default".to_string());

        let home = env::var("HOME").unwrap_or_default();
        let cache_dir = non_empty_env("OPEN_FLEET_CACHE_DIR");

        Self {
            unit_worktree,
            dh_self,
            current_exe,
            hook_strict,
            hook_readonly,
            headless_strict,
            goose_mode,
            cwd: cwd_real,
            groot,
            gself,
            egress_sibling,
            state_db,
            worker_id,
            run_id,
            home,
            cache_dir,
            jcode_tool_name,
        }
    }

    pub fn resolved_bound(&self) -> Result<Option<PathBuf>, String> {
        let Some(ref wt) = self.unit_worktree else {
            return Ok(None);
        };
        let p = Path::new(wt);
        if !p.is_dir() {
            return Err(
                "deny-hook: ORCA_UNIT_WORKTREE is set but does not resolve to a directory. Fail-closed."
                    .to_string(),
            );
        }
        match fs::canonicalize(p) {
            Ok(real) if real.is_dir() => Ok(Some(real)),
            _ => Err(
                "deny-hook: ORCA_UNIT_WORKTREE is set but does not resolve to a directory. Fail-closed."
                    .to_string(),
            ),
        }
    }
}

pub fn resolve_canonical_hook_script(_cwd: &Path, current_exe: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = non_empty_env("DH_SELF") {
        let pb = PathBuf::from(p);
        return Some(fs::canonicalize(&pb).unwrap_or(pb));
    }
    for key in ["OPEN_FLEET_ROOT", "ORCA_FLEET_ROOT"] {
        if let Some(root) = non_empty_env(key) {
            let cand = PathBuf::from(root).join("runtime/scripts/deny-hook.sh");
            if cand.is_file() {
                return Some(fs::canonicalize(&cand).unwrap_or(cand));
            }
        }
    }
    if let Ok(Some(root)) = find_trusted_catalog_root() {
        let cand = root.join("runtime/scripts/deny-hook.sh");
        if cand.is_file() {
            return Some(fs::canonicalize(&cand).unwrap_or(cand));
        }
    }
    if let Some(exe) = current_exe {
        let mut cur = exe.parent();
        while let Some(dir) = cur {
            let cand = dir.join("runtime/scripts/deny-hook.sh");
            if cand.is_file() {
                return Some(fs::canonicalize(&cand).unwrap_or(cand));
            }
            cur = dir.parent();
        }
    }
    None
}

pub fn resolve_egress_sibling(
    dh_self: Option<&Path>,
    _cwd: &Path,
    current_exe: Option<&Path>,
    unit_worktree: Option<&str>,
) -> Option<PathBuf> {
    let wt_real =
        unit_worktree.map(|wt| fs::canonicalize(wt).unwrap_or_else(|_| PathBuf::from(wt)));
    let not_in_wt = |p: &Path| -> bool {
        let Some(ref wt) = wt_real else {
            return true;
        };
        !(p == wt || p.starts_with(wt))
    };
    if let Some(self_p) = dh_self {
        if let Some(dir) = self_p.parent() {
            let sib = dir.join("egress.py");
            if sib.is_file() {
                let real = fs::canonicalize(&sib).unwrap_or(sib);
                if not_in_wt(&real) {
                    return Some(real);
                }
            }
        }
    }
    for key in ["OPEN_FLEET_ROOT", "ORCA_FLEET_ROOT"] {
        if let Some(root) = non_empty_env(key) {
            let cand = PathBuf::from(root).join("runtime/scripts/egress.py");
            if cand.is_file() {
                let real = fs::canonicalize(&cand).unwrap_or(cand);
                if not_in_wt(&real) {
                    return Some(real);
                }
            }
        }
    }
    if let Ok(Some(root)) = find_trusted_catalog_root() {
        let cand = root.join("runtime/scripts/egress.py");
        if cand.is_file() {
            let real = fs::canonicalize(&cand).unwrap_or(cand);
            if not_in_wt(&real) {
                return Some(real);
            }
        }
    }
    if let Some(exe) = current_exe {
        let mut cur = exe.parent();
        while let Some(dir) = cur {
            let cand = dir.join("runtime/scripts/egress.py");
            if cand.is_file() {
                let real = fs::canonicalize(&cand).unwrap_or(cand);
                if not_in_wt(&real) {
                    return Some(real);
                }
            }
            cur = dir.parent();
        }
    }
    None
}

/// One peeled command view produced by `shell_parse::_views`.
#[derive(Debug, Clone)]
pub struct CommandView {
    pub assigns: Vec<String>,
    pub words: Vec<String>,
    pub writes: Vec<String>,
    pub seg_text: String,
    pub is_top: bool,
}

/// Complete structured output of the Stage-1 payload reader & shell analyzer.
#[derive(Debug, Clone)]
pub struct ParsedPayload {
    pub raw_tool: String,
    pub norm_tool: String,
    pub raw_command: String,
    pub judged: String,
    pub parts: Vec<String>,
    pub subs: Vec<String>,
    pub target_paths: Vec<String>,
    pub file: String,
    pub extra_files: Vec<String>,
    pub heredoc_targets: Vec<String>,
    pub unparseable_patch: bool,
    pub strict_payload: bool,
    pub c_records: Vec<String>,
    pub a_records: Vec<String>,
    pub guard_segs: Vec<(Vec<String>, Vec<String>)>,
    pub all_views: Vec<CommandView>,
    pub body_texts: Vec<String>,
    pub w_records: Vec<String>,
    pub fed_sub: bool,
    pub fed_interp: Vec<String>,
    pub fed_blind: bool,
    pub brace_refusal: Option<String>,
    pub unreceipted_egress: bool,
    pub rline: String,
    pub ro_write_kind: Option<RoWriteKind>,
    pub dotglob_active: bool,
    pub payload_json: Value,
}

/// Verdicts produced by `guard_rules` (`D`, `G`, `Y`, `N` records in `deny-hook.sh`).
#[derive(Debug, Clone, Default)]
pub struct GuardReport {
    pub hard_denies: Vec<String>,
    pub guard_hits: Vec<String>,
    pub root_wipe: bool,
    pub never_reasons: Vec<String>,
}

/// Format a hook decision identically to `deny-hook.sh`'s `decide()`.
/// Returns `(stdout_json_line, optional_stderr_line, exit_code)`.
pub fn format_decision(
    kind: DecisionKind,
    reason: &str,
    strict: bool,
    headless_strict: bool,
    goose_mode: bool,
) -> (String, Option<String>, i32) {
    let dec = match kind {
        DecisionKind::Ask if strict || headless_strict => "deny",
        DecisionKind::Ask => "ask",
        DecisionKind::Deny => "deny",
    };
    let top_dec = if dec == "deny" && goose_mode {
        "block"
    } else {
        dec
    };
    // Claude Code's own path prints ONLY the nested block: the host validates the whole reply,
    // and a top-level `decision` other than approve|block makes it drop the reply and run the
    // call (AR-01). The strict, headless-strict and goose bytes keep their top-level decision.
    let nested_only = !strict && !headless_strict && !goose_mode;
    let obj = if nested_only {
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": dec,
                "permissionDecisionReason": reason,
            }
        })
    } else {
        json!({
            "decision": top_dec,
            "reason": reason,
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": dec,
                "permissionDecisionReason": reason,
            }
        })
    };
    let line = serde_json::to_string(&obj).unwrap_or_else(|_| {
        if nested_only {
            format!(
                "{{\"hookSpecificOutput\":{{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"{dec}\",\"permissionDecisionReason\":\"denied by policy\"}}}}"
            )
        } else {
            format!(
                "{{\"decision\":\"{top_dec}\",\"reason\":\"denied by policy\",\"hookSpecificOutput\":{{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"{dec}\",\"permissionDecisionReason\":\"denied by policy\"}}}}"
            )
        }
    });
    // Headless-strict blocks with exit 2 too: on a Claude host an exit-0 deny there was dropped.
    if dec == "deny" && (strict || headless_strict) {
        (line, Some(reason.to_string()), 2)
    } else {
        (line, None, 0)
    }
}

pub fn emit_decision(
    kind: DecisionKind,
    reason: &str,
    strict: bool,
    headless_strict: bool,
    goose_mode: bool,
) -> i32 {
    let decision = format_decision(kind, reason, strict, headless_strict, goose_mode);
    emit_decision_unless_discarded(
        &mut io::stdout().lock(),
        &mut io::stderr(),
        decision,
        STDOUT_IS_DISCARDED.load(Ordering::Relaxed),
    )
}

/// Whether nothing can be read from this process's stdout. Set by the CLI entry point only: a
/// library caller or an in-process test evaluates with whatever stdout its own process was given.
static STDOUT_IS_DISCARDED: AtomicBool = AtomicBool::new(false);

/// Look at descriptor 1 once, before the evaluation (AR-137).
pub fn note_discarded_stdout() {
    STDOUT_IS_DISCARDED.store(stdout_is_null_device(), Ordering::Relaxed);
}

/// Is descriptor 1 the null device? A stdout closed before start reads the same, because the
/// runtime reopens a closed standard descriptor on the null device before `main`.
#[cfg(unix)]
fn stdout_is_null_device() -> bool {
    use std::os::fd::AsFd;
    let Ok(copy) = io::stdout().as_fd().try_clone_to_owned() else {
        return true; // descriptor 1 is not open: nothing can be written to it
    };
    match (
        std::fs::File::from(copy).metadata(),
        std::fs::metadata("/dev/null"),
    ) {
        (Ok(out), Ok(null)) => is_same_char_device(&out, &null),
        (Err(_), _) => true,
        (_, Err(_)) => false,
    }
}

#[cfg(unix)]
fn is_same_char_device(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    a.file_type().is_char_device() && b.file_type().is_char_device() && a.rdev() == b.rdev()
}

/// Not looked at on Windows: telling `NUL` apart needs a dependency or `unsafe`, so a hook whose
/// stdout is discarded there still exits 0 in the lanes below.
#[cfg(not(unix))]
fn stdout_is_null_device() -> bool {
    false
}

/// A lane that exits 0 tells the host to read stdout. Where stdout is closed or the null device
/// there is nothing to read and the call would run, so the decision is refused with exit 2
/// (AR-137). A lane that exits 2 anyway keeps its status and its stderr bytes.
fn emit_decision_unless_discarded<O: Write, E: Write>(
    out: &mut O,
    err: &mut E,
    decision: (String, Option<String>, i32),
    stdout_is_discarded: bool,
) -> i32 {
    if stdout_is_discarded && decision.2 == 0 {
        let _ = writeln!(
            err,
            "deny-hook: the hook decision could not be written to stdout (it is closed or the null device). Fail-closed: refusing tool call."
        );
        return 2;
    }
    emit_decision_to(out, err, decision)
}

/// Write a formatted decision (AR-72). A decision that cannot be written in full (a reader gone,
/// a full device) is a refusal: exit 2 with the reason on stderr, never a panic (exit 101).
/// Writes to stderr never panic either. A write to a closed or a null stdout does not fail:
/// `emit_decision` looks for those first (AR-137).
pub fn emit_decision_to<O: Write, E: Write>(
    out: &mut O,
    err: &mut E,
    (stdout_line, stderr_line, code): (String, Option<String>, i32),
) -> i32 {
    let written = writeln!(out, "{stdout_line}").and_then(|()| out.flush());
    if let Err(why) = written {
        let _ = writeln!(
            err,
            "deny-hook: the hook decision could not be written to stdout ({why}). Fail-closed: refusing tool call."
        );
        if let Some(line) = stderr_line {
            let _ = writeln!(err, "{line}");
        }
        return 2;
    }
    if let Some(line) = stderr_line {
        let _ = writeln!(err, "{line}");
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Value {
        serde_json::from_str(line).expect("decision line is JSON")
    }

    /// AR-72: a decision whose write fails (reader gone, full device) exits 2
    /// with the reason on stderr in every lane, and a healthy write keeps the lane's own code.
    #[test]
    fn a_decision_that_cannot_be_written_is_a_refusal() {
        struct Failing(io::ErrorKind);
        impl Write for Failing {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::from(self.0))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        struct FailingFlush(Vec<u8>);
        impl Write for FailingFlush {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::from(io::ErrorKind::StorageFull))
            }
        }
        let lanes = [
            (DecisionKind::Deny, true, false, false),
            (DecisionKind::Deny, false, false, false),
            (DecisionKind::Ask, false, false, false),
            (DecisionKind::Deny, false, false, true),
            (DecisionKind::Ask, false, true, false),
        ];
        for (kind, strict, headless, goose) in lanes {
            let lane = format!("{kind:?} strict={strict} headless={headless} goose={goose}");
            let dec = || format_decision(kind, "why", strict, headless, goose);

            let mut err = Vec::new();
            let code = emit_decision_to(&mut Failing(io::ErrorKind::BrokenPipe), &mut err, dec());
            let err = String::from_utf8(err).expect("utf8");
            assert_eq!(code, 2, "a broken pipe must refuse: {lane}");
            assert!(
                err.contains("could not be written to stdout"),
                "{lane}: {err}"
            );
            assert!(err.contains("Fail-closed"), "{lane}: {err}");

            let mut err = Vec::new();
            let code = emit_decision_to(&mut FailingFlush(Vec::new()), &mut err, dec());
            assert_eq!(code, 2, "a failed flush (full device) must refuse: {lane}");

            let mut out = Vec::new();
            let mut err = Vec::new();
            let (line, want_err, want_code) = dec();
            let code = emit_decision_to(&mut out, &mut err, dec());
            assert_eq!(
                code, want_code,
                "a healthy write keeps the lane's code: {lane}"
            );
            assert_eq!(String::from_utf8(out).expect("utf8"), format!("{line}\n"));
            let want_err = want_err.map(|e| format!("{e}\n")).unwrap_or_default();
            assert_eq!(String::from_utf8(err).expect("utf8"), want_err, "{lane}");
        }
        let code = emit_decision_to(
            &mut Failing(io::ErrorKind::BrokenPipe),
            &mut Failing(io::ErrorKind::BrokenPipe),
            format_decision(DecisionKind::Deny, "why", true, false, false),
        );
        assert_eq!(code, 2, "a broken stderr too must not panic");
    }

    /// AR-137: where exit 0 tells the host to read stdout, a discarded stdout refuses; a lane that
    /// exits 2 anyway, and a stdout that can be read, change by nothing.
    #[test]
    fn a_discarded_stdout_refuses_only_where_exit_zero_carries_the_decision() {
        let lanes = [
            (DecisionKind::Deny, false, false, false),
            (DecisionKind::Ask, false, false, false),
            (DecisionKind::Deny, false, false, true),
            (DecisionKind::Ask, false, false, true),
            (DecisionKind::Deny, true, false, false),
            (DecisionKind::Ask, false, true, false),
        ];
        for (kind, strict, headless, goose) in lanes {
            let lane = format!("{kind:?} strict={strict} headless={headless} goose={goose}");
            let run = |discarded: bool| {
                let (mut out, mut err) = (Vec::new(), Vec::new());
                let decision = format_decision(kind, "why", strict, headless, goose);
                let code = emit_decision_unless_discarded(&mut out, &mut err, decision, discarded);
                let text = |b: Vec<u8>| String::from_utf8(b).expect("utf8");
                (code, text(out), text(err))
            };
            let (line, _, own_code) = format_decision(kind, "why", strict, headless, goose);
            let (code, out, err) = run(false);
            assert_eq!((code, out.trim_end()), (own_code, line.as_str()), "{lane}");
            let (discarded_code, discarded_out, discarded_err) = run(true);
            assert_eq!(discarded_code, 2, "{lane}");
            if own_code == 0 {
                assert_eq!((discarded_out.as_str(), err.as_str()), ("", ""), "{lane}");
                assert!(
                    discarded_err.contains("could not be written to stdout")
                        && discarded_err.contains("Fail-closed"),
                    "{lane}: {discarded_err}"
                );
            } else {
                assert_eq!((discarded_out, discarded_err), (out, err), "{lane}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_null_device_is_told_from_a_file_and_from_another_device() {
        let null = std::fs::metadata("/dev/null").expect("/dev/null");
        let opened = std::fs::File::open("/dev/null").expect("open");
        assert!(is_same_char_device(
            &opened.metadata().expect("fstat"),
            &null
        ));
        let zero = std::fs::metadata("/dev/zero").expect("/dev/zero");
        assert!(!is_same_char_device(&zero, &null));
        let dir = std::fs::metadata(std::env::temp_dir()).expect("a directory");
        assert!(!is_same_char_device(&dir, &null));
    }

    #[test]
    fn claude_path_prints_only_the_nested_decision() {
        for (kind, want) in [(DecisionKind::Deny, "deny"), (DecisionKind::Ask, "ask")] {
            let (line, err, code) = format_decision(kind, "why", false, false, false);
            let doc = parse(&line);
            let keys: Vec<&String> = doc.as_object().expect("object").keys().collect();
            assert_eq!(keys, vec!["hookSpecificOutput"], "{line}");
            assert_eq!(doc["hookSpecificOutput"]["permissionDecision"], want);
            assert_eq!(doc["hookSpecificOutput"]["hookEventName"], "PreToolUse");
            assert_eq!(doc["hookSpecificOutput"]["permissionDecisionReason"], "why");
            assert_eq!((err, code), (None, 0));
        }
    }

    #[test]
    fn strict_headless_and_goose_lanes_keep_their_bytes_and_block() {
        let (line, err, code) = format_decision(DecisionKind::Deny, "why", true, false, false);
        assert_eq!(parse(&line)["decision"], "deny");
        assert_eq!((err.as_deref(), code), (Some("why"), 2));

        for kind in [DecisionKind::Deny, DecisionKind::Ask] {
            let (line, err, code) = format_decision(kind, "why", false, true, false);
            let doc = parse(&line);
            assert_eq!(doc["decision"], "deny");
            assert_eq!(doc["hookSpecificOutput"]["permissionDecision"], "deny");
            assert_eq!((err.as_deref(), code), (Some("why"), 2));
        }

        let (line, err, code) = format_decision(DecisionKind::Deny, "why", false, false, true);
        assert_eq!(parse(&line)["decision"], "block");
        assert_eq!((err, code), (None, 0));
    }
}
