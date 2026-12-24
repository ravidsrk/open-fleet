//! Native Rust `floor_guard` engine: the verdicts and exit codes of `runtime/scripts/floor_guard.py`,
//! as far as the tests `scripts/rust_floor_oracle.py` selects compare them.

pub mod rules;
pub mod thresholds;
pub mod waivers;

use of_common::decisions;
use of_common::diffparse::{self, DiffRecord};
use of_common::gitexec::{self, Custody};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

pub const EXIT_CLEAN: i32 = 0;
pub const EXIT_FINDINGS: i32 = 1;
pub const EXIT_CANNOT_RUN: i32 = 2;

/// Exit codes of `open-fleet hook --mode floor`, the installed Stop/TaskCompleted hook (AR-04).
/// The host blocks those events only on exit 2 and feeds stderr back to the model; any other
/// code lets the turn end. `open-fleet floor` keeps 0/1/2 for CI.
pub const HOOK_EXIT_PASS: i32 = 0;
pub const HOOK_EXIT_BLOCK: i32 = 2;

/// The floor hook's own deadline (#811 AR-45): a run that has not finished by then ends as
/// could-not-run (exit 2, a block), inside the host timeout `open-fleet init` writes (120 s),
/// so a slow tree is never a hook the host killed without a decision.
pub const HOOK_DEADLINE_SECS: u64 = 100;

const MOVE_SIMILARITY: f64 = 0.5;
const SUBSTANTIVE_LEN: usize = 6;
const DISCOVERY_PREFIXES: &[&str] = &["test", "Test"];

const DIFF_RENDERING: &[&str] = &[
    "-c",
    "diff.noprefix=false",
    "-c",
    "diff.mnemonicPrefix=false",
    "-c",
    "diff.srcPrefix=a/",
    "-c",
    "diff.dstPrefix=b/",
    "-c",
    "diff.relative=false",
    "-c",
    "color.diff=false",
];

const DIFF_OPTIONS: &[&str] = &[
    "--no-ext-diff",
    "--no-textconv",
    "--no-renames",
    "--text",
    "--no-color",
    "--unified=0",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub rule: String,
    pub path: String,
    pub line: usize,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct FloorConfig {
    pub base: Option<String>,
    pub constraints: String,
    pub waivers: String,
    pub repo: PathBuf,
    pub quiet: bool,
    pub json: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FloorReport {
    pub status: String,
    pub base: String,
    pub base_commit: String,
    pub findings: Vec<Finding>,
    pub waived: usize,
    pub exit_code: i32,
}

fn repo_root(start: &Path) -> Result<PathBuf, String> {
    let out = gitexec::run_git_repo(start, &["rev-parse", "--show-toplevel"], &[])?;
    let top = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.code != 0 || top.is_empty() {
        return Err(format!("{} is not inside a git work tree", start.display()));
    }
    Ok(PathBuf::from(top))
}

fn merge_base(repo: &Path, base: &str) -> Result<String, String> {
    let out = gitexec::run_git_repo(repo, &["merge-base", base, "HEAD"], &[])?;
    let mb = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.code != 0 || mb.is_empty() {
        return Err(format!("no merge base between {base} and HEAD"));
    }
    Ok(mb)
}

pub fn read_at(repo: &Path, git_ref: &str, rel: &str) -> Result<Option<String>, String> {
    let list = gitexec::run_git_repo(
        repo,
        &[
            "ls-tree",
            "-z",
            "--name-only",
            "--full-tree",
            git_ref,
            "--",
            rel,
        ],
        &[],
    )?;
    if list.code != 0 {
        return Err(format!("cannot list {rel} at {git_ref}"));
    }
    let present = list
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .any(|name| name == rel.as_bytes());
    if !present {
        return Ok(None);
    }
    let spec = format!("{git_ref}:{rel}");
    let blob = gitexec::run_git_repo(repo, &["cat-file", "blob", &spec], &[])?;
    if blob.code != 0 {
        return Err(format!("{git_ref}:{rel} exists but could not be read"));
    }
    Ok(Some(String::from_utf8_lossy(&blob.stdout).into_owned()))
}

fn waiver_rel(repo: &Path, waivers_arg: &str) -> Result<String, String> {
    let p = Path::new(waivers_arg);
    let rel_path = if p.is_absolute() {
        let repo_canon = fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
        let p_canon = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        p_canon.strip_prefix(&repo_canon).map_err(|_| {
            format!(
                "--waivers {waivers_arg} is outside the repository; waivers are read at the base ref, so they must name a repository path"
            )
        })?.to_path_buf()
    } else {
        p.to_path_buf()
    };
    let s = rel_path.to_string_lossy().replace('\\', "/");
    Ok(s.trim_start_matches("./").to_string())
}

pub fn collect_diff(repo: &Path, mb: &str) -> Result<String, String> {
    gitexec::refuse_blocking_files(repo)
        .map_err(|err| format!("git would block reading this repository: {err}"))?;
    let blanks = gitexec::driver_blanks(repo)?;
    let custody = Custody::open(repo)
        .map_err(|err| format!("cannot diff the working tree in git custody: {err}"))?;

    let mut diff_args: Vec<OsString> = DIFF_RENDERING.iter().map(OsString::from).collect();
    diff_args.push(OsString::from("diff"));
    diff_args.extend(DIFF_OPTIONS.iter().map(OsString::from));
    diff_args.push(OsString::from(gitexec::NO_SUBMODULE_CHILD));
    diff_args.push(OsString::from(mb));
    diff_args.push(OsString::from("--"));

    let tracked = custody.run(&diff_args, &blanks)?;
    if tracked.code != 0 {
        return Err("tracked/staged diff acquisition failed".to_string());
    }

    let ls_args: Vec<OsString> = ["ls-files", "-z", "--others", "--exclude-standard"]
        .iter()
        .map(OsString::from)
        .collect();
    let others = custody.run(&ls_args, &[])?;
    if others.code != 0 {
        return Err("untracked file enumeration failed".to_string());
    }

    let mut chunks = vec![String::from_utf8_lossy(&tracked.stdout).into_owned()];
    // #811 AR-45: each untracked file is read in-process and rendered as the all-added patch
    // `git diff --no-index -- /dev/null <file>` prints, instead of one git process per file (about
    // 2 ms each: ten thousand untracked files outran the hook's time limit).
    for raw_name in others.stdout.split(|&b| b == 0) {
        if raw_name.is_empty() {
            continue;
        }
        chunks.push(untracked_patch(repo, raw_name)?);
    }
    Ok(chunks.join("\n"))
}

/// A path as git writes it in a diff header: C-quoted when it holds a byte git quotes (a control
/// byte, DEL, `"`, `\`, or any non-ASCII byte under the default `core.quotePath`).
fn quote_header_path(raw: &[u8]) -> String {
    if !raw
        .iter()
        .any(|&b| b < 0x20 || b == 0x7f || b == b'"' || b == b'\\' || b >= 0x80)
    {
        return String::from_utf8_lossy(raw).into_owned();
    }
    let mut out = String::from("\"");
    for &b in raw {
        match b {
            0x07 => out.push_str("\\a"),
            0x08 => out.push_str("\\b"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            0x0b => out.push_str("\\v"),
            0x0c => out.push_str("\\f"),
            b'\r' => out.push_str("\\r"),
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b if !(0x20..0x7f).contains(&b) => out.push_str(&format!("\\{b:03o}")),
            b => out.push(b as char),
        }
    }
    out.push('"');
    out
}

/// The all-added patch of one untracked file, as `git diff --no-index --text --unified=0 --
/// /dev/null <file>` renders it: a symlink's content is its target with no final newline (mode
/// 120000), an empty file has no hunk, a missing final newline gets git's marker. A file that is
/// gone, or that is neither a regular file nor a symlink, is could-not-run (#811 AR-45).
fn untracked_patch(repo: &Path, raw_name: &[u8]) -> Result<String, String> {
    #[cfg(unix)]
    let rel = {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(raw_name).to_os_string()
    };
    #[cfg(not(unix))]
    let rel = OsString::from(String::from_utf8_lossy(raw_name).into_owned());
    let path = repo.join(&rel);
    let meta = fs::symlink_metadata(&path)
        .map_err(|err| format!("untracked diff acquisition failed: {err}"))?;
    let (mode, content) = if meta.file_type().is_symlink() {
        let target = fs::read_link(&path)
            .map_err(|err| format!("untracked diff acquisition failed: {err}"))?;
        #[cfg(unix)]
        let bytes = {
            use std::os::unix::ffi::OsStrExt;
            target.as_os_str().as_bytes().to_vec()
        };
        #[cfg(not(unix))]
        let bytes = target.to_string_lossy().replace('\\', "/").into_bytes();
        ("120000", bytes)
    } else {
        match gitexec::read_regular_file_nofollow(&path) {
            Ok(Some(bytes)) => ("100644", bytes),
            Ok(None) => {
                return Err("untracked diff acquisition failed: the file vanished".to_string())
            }
            Err(err) => return Err(format!("untracked diff acquisition failed: {err}")),
        }
    };
    let mut a_name = b"a/".to_vec();
    a_name.extend_from_slice(raw_name);
    let mut b_name = b"b/".to_vec();
    b_name.extend_from_slice(raw_name);
    let (a_q, b_q) = (quote_header_path(&a_name), quote_header_path(&b_name));
    let mut out = format!("diff --git {a_q} {b_q}\nnew file mode {mode}\n");
    if content.is_empty() {
        return Ok(out);
    }
    let text = String::from_utf8_lossy(&content);
    let body = text.strip_suffix('\n');
    let lines: Vec<&str> = body.unwrap_or(&text).split('\n').collect();
    let tab = if b_q.contains(' ') { "\t" } else { "" };
    let count = if lines.len() == 1 {
        String::new()
    } else {
        format!(",{}", lines.len())
    };
    out.push_str(&format!(
        "--- /dev/null\n+++ {b_q}{tab}\n@@ -0,0 +1{count} @@\n"
    ));
    for line in &lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    if body.is_none() {
        out.push_str("\\ No newline at end of file\n");
    }
    Ok(out)
}

pub fn unquote_c(text: &str) -> Result<String, String> {
    if text.len() < 2 || !text.starts_with('"') || !text.ends_with('"') {
        return Ok(text.to_string());
    }
    let body = &text[1..text.len() - 1];
    let bytes = body.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        if i + 1 >= bytes.len() {
            return Err(format!(
                "malformed C-quoted path in a diff header: {text:?}"
            ));
        }
        let esc = match bytes[i + 1] {
            b'a' => Some(7),
            b'b' => Some(8),
            b't' => Some(9),
            b'n' => Some(10),
            b'v' => Some(11),
            b'f' => Some(12),
            b'r' => Some(13),
            b'"' => Some(34),
            b'\\' => Some(92),
            _ => None,
        };
        if let Some(b) = esc {
            out.push(b);
            i += 2;
        } else if i + 3 < bytes.len()
            && (b'0'..=b'3').contains(&bytes[i + 1])
            && (b'0'..=b'7').contains(&bytes[i + 2])
            && (b'0'..=b'7').contains(&bytes[i + 3])
        {
            let oct =
                ((bytes[i + 1] - b'0') << 6) | ((bytes[i + 2] - b'0') << 3) | (bytes[i + 3] - b'0');
            out.push(oct);
            i += 4;
        } else {
            return Err(format!(
                "malformed C-quoted path in a diff header: {text:?}"
            ));
        }
    }
    // A path whose bytes are not UTF-8 is refused, not decoded lossily: the mangled name exists
    // nowhere, so a surviving test that lost an assertion read as deleted (#811 AR-38).
    String::from_utf8(out).map_err(|_| format!("diff header path is not valid UTF-8: {text:?}"))
}

pub fn strip_prefix(raw: &str) -> Result<String, String> {
    // git appends one TAB to a header path that holds a space. Only that TAB goes: trim() also
    // took a trailing space that is part of the name (#811 AR-38). An unquoted path holding
    // U+FFFD is a name the lossy read of git's output lost bytes from: refused.
    let raw = raw.strip_suffix('\t').unwrap_or(raw);
    if raw.contains('\u{fffd}') && !raw.starts_with('"') {
        return Err(format!("diff header path is not valid UTF-8: {raw:?}"));
    }
    let path = unquote_c(raw)?;
    if let Some(rest) = path.strip_prefix("a/").or_else(|| path.strip_prefix("b/")) {
        return Ok(rest.to_string());
    }
    if path == "/dev/null" || path == "NUL" {
        return Ok(String::new());
    }
    Ok(path)
}

pub type DiffLine = (String, usize, String);

pub fn parse_diff(diff_text: &str) -> Result<(Vec<DiffLine>, Vec<DiffLine>), String> {
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut new_path = String::new();
    let mut old_path = String::new();
    let mut new_no = 0usize;
    let mut old_no = 0usize;

    let recs = diffparse::records(diff_text)
        .map_err(|err| format!("diff is not a well-formed unified diff: {err}"))?;
    for rec in recs {
        match rec {
            DiffRecord::Header(line) => {
                if let Some(rest) = line.strip_prefix("--- ") {
                    old_path = strip_prefix(rest)
                        .map_err(|err| format!("diff is not a well-formed unified diff: {err}"))?;
                } else if let Some(rest) = line.strip_prefix("+++ ") {
                    new_path = strip_prefix(rest)
                        .map_err(|err| format!("diff is not a well-formed unified diff: {err}"))?;
                }
            }
            DiffRecord::Hunk {
                old_start,
                new_start,
                ..
            } => {
                old_no = old_start;
                new_no = new_start;
            }
            DiffRecord::Added(line) => {
                let p = if !new_path.is_empty() {
                    new_path.clone()
                } else {
                    old_path.clone()
                };
                added.push((p, new_no, line[1..].to_string()));
                new_no += 1;
            }
            DiffRecord::Removed(line) => {
                let p = if !old_path.is_empty() {
                    old_path.clone()
                } else {
                    new_path.clone()
                };
                removed.push((p, old_no, line[1..].to_string()));
                old_no += 1;
            }
            DiffRecord::Context(_) => {
                new_no += 1;
                old_no += 1;
            }
            DiffRecord::Marker(_) => {}
        }
    }
    Ok((added, removed))
}

fn flag_finding(findings: &mut Vec<Finding>, rule: &str, path: &str, line: usize, detail: &str) {
    findings.push(Finding {
        rule: rule.to_string(),
        path: if path.is_empty() {
            "(unknown)".to_string()
        } else {
            path.to_string()
        },
        line,
        detail: detail.to_string(),
    });
}

fn file_has_exceptions_heading(repo: &Path, path: &str) -> bool {
    let Ok(text) = fs::read_to_string(repo.join(path)) else {
        return false;
    };
    text.lines()
        .any(|ln| rules::exceptions_heading_re().is_match(ln))
}

fn file_rows(repo: &Path, path: &str) -> Vec<String> {
    let Ok(bytes) = fs::read(repo.join(path)) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    text.lines()
        .filter(|ln| thresholds::is_table_row(ln))
        .map(String::from)
        .collect()
}

fn flag_structural_guard_surface(
    added: &[DiffLine],
    removed: &[DiffLine],
    repo: &Path,
    base: Option<&str>,
    findings: &mut Vec<Finding>,
) {
    let mut first_line: BTreeMap<String, usize> = BTreeMap::new();
    for (path, line, _) in added.iter().chain(removed.iter()) {
        let base_name = Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if matches!(
            base_name,
            "pyproject.toml" | "setup.cfg" | "tox.ini" | "ruff.toml" | ".ruff.toml"
        ) {
            first_line.entry(path.clone()).or_insert(*line);
        }
    }
    if first_line.is_empty() {
        return;
    }
    let flagged_paths: HashSet<String> = findings
        .iter()
        .filter(|f| f.rule == "guard-surface")
        .map(|f| f.path.clone())
        .collect();

    for (path, line) in first_line {
        if flagged_paths.contains(&path) {
            continue;
        }
        let name = Path::new(&path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let base_text = if let Some(b) = base {
            read_at(repo, b, &path).ok().flatten()
        } else if repo.join(".git").exists() {
            read_at(repo, "HEAD", &path).ok().flatten()
        } else {
            None
        };
        let head_path = repo.join(&path);
        let head_text = if head_path.exists() {
            match fs::read_to_string(&head_path) {
                Ok(s) => Some(s),
                Err(_) => {
                    flag_finding(findings, "guard-surface", &path, line, &path);
                    continue;
                }
            }
        } else {
            None
        };

        let changed = if name == "pyproject.toml" {
            match (
                rules::pyproject_guarded_sections(base_text.as_deref()),
                rules::pyproject_guarded_sections(head_text.as_deref()),
            ) {
                (Ok(before), Ok(after)) => before != after,
                _ => true,
            }
        } else if name == "ruff.toml" || name == ".ruff.toml" {
            match (
                rules::ruff_guarded_sections(base_text.as_deref()),
                rules::ruff_guarded_sections(head_text.as_deref()),
            ) {
                (Ok(before), Ok(after)) => before != after,
                _ => true,
            }
        } else {
            match (
                rules::ini_guarded_sections(base_text.as_deref()),
                rules::ini_guarded_sections(head_text.as_deref()),
            ) {
                (Ok(before), Ok(after)) => before != after,
                _ => true,
            }
        };
        if changed {
            flag_finding(findings, "guard-surface", &path, line, &path);
        }
    }
}

fn substantive_counts(lines: &[&str]) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for line in lines {
        let t = line.trim();
        if t.len() >= SUBSTANTIVE_LEN && t.chars().any(|c| c.is_alphanumeric()) {
            *counts.entry(t.to_string()).or_insert(0) += 1;
        }
    }
    counts
}

fn intersect_sum(a: &HashMap<String, usize>, b: &HashMap<String, usize>) -> usize {
    let mut total = 0usize;
    for (k, &va) in a {
        if let Some(&vb) = b.get(k) {
            total += va.min(vb);
        }
    }
    total
}

fn charge_moved_assertions(
    in_deleted_files: &BTreeMap<String, Vec<(usize, String)>>,
    added: &[DiffLine],
    removed: &[DiffLine],
    findings: &mut Vec<Finding>,
) {
    if in_deleted_files.is_empty() {
        return;
    }
    let mut added_by_path: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (p, _, t) in added {
        added_by_path
            .entry(p.as_str())
            .or_default()
            .push(t.as_str());
    }
    let mut removed_by_path: HashMap<&str, Vec<&str>> = HashMap::new();
    for (p, _, t) in removed {
        removed_by_path
            .entry(p.as_str())
            .or_default()
            .push(t.as_str());
    }
    let mut kept: HashMap<String, usize> = HashMap::new();
    // A name with a part that starts or ends in whitespace (`tests/test_a.py `) is one no test
    // runner discovers: an assertion moved there does not run, so it is not kept (#811 AR-38).
    // Whitespace is Python's str.isspace(): Unicode White_Space plus U+001C..U+001F.
    let space = |c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c);
    for (p, _, t) in added {
        if rules::test_path_re().is_match(p)
            && p.split('/').all(|part| part.trim_matches(space) == part)
        {
            *kept.entry(t.trim().to_string()).or_insert(0) += 1;
        }
    }

    for (path, dropped) in in_deleted_files {
        let old_lines = removed_by_path
            .get(path.as_str())
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let old = substantive_counts(old_lines);
        let total: usize = old.values().sum();
        if total == 0 {
            continue;
        }
        let mut everywhere: HashMap<String, usize> = HashMap::new();
        let mut best: Option<&str> = None;
        let mut best_shared = 0usize;
        for (&other, lines) in &added_by_path {
            if other == path.as_str() {
                continue;
            }
            let new = substantive_counts(lines);
            for (k, &v) in &new {
                *everywhere.entry(k.clone()).or_insert(0) += v;
            }
            let shared = intersect_sum(&old, &new);
            if shared > best_shared {
                best = Some(other);
                best_shared = shared;
            }
        }
        let Some(dest) = best else {
            continue;
        };
        if (intersect_sum(&old, &everywhere) as f64) < MOVE_SIMILARITY * (total as f64) {
            continue;
        }
        for (line, text) in dropped {
            let trimmed = text.trim();
            if let Some(cnt) = kept.get_mut(trimmed) {
                if *cnt > 0 {
                    *cnt -= 1;
                    continue;
                }
            }
            flag_finding(
                findings,
                "assertion-removed",
                dest,
                *line,
                &format!("dropped moving from {path}:{line}"),
            );
        }
    }
}

/// Unchanged lines before change line `line` of `path` on its own side: two change lines share
/// a `--unified=0` hunk exactly when this count is equal (#811 AR-42).
fn unchanged_before(rows: &[DiffLine], path: &str, line: usize) -> usize {
    line - rows
        .iter()
        .filter(|(p, n, _)| p == path && *n < line)
        .count()
}

fn flag_undiscoverable_renames(
    added: &[DiffLine],
    removed: &[DiffLine],
    findings: &mut Vec<Finding>,
) {
    let mut removed_defs: BTreeMap<String, Vec<(String, usize)>> = BTreeMap::new();
    for (path, line, text) in removed {
        if rules::test_path_re().is_match(path) {
            if let Some(caps) = rules::test_def_re().captures(text) {
                let name = &caps[1];
                if DISCOVERY_PREFIXES.iter().any(|p| name.starts_with(p)) {
                    removed_defs
                        .entry(path.clone())
                        .or_default()
                        .push((name.to_string(), *line));
                }
            }
        }
    }
    if removed_defs.is_empty() {
        return;
    }
    let mut added_defs: HashMap<&str, Vec<(String, usize, bool)>> = HashMap::new();
    for (path, line, text) in added {
        if removed_defs.contains_key(path) {
            if let Some(caps) = rules::test_def_re().captures(text) {
                let func = !text.trim_start().starts_with("class");
                added_defs.entry(path.as_str()).or_default().push((
                    caps[1].to_string(),
                    *line,
                    func,
                ));
            }
        }
    }
    for (path, names) in removed_defs {
        let new = added_defs
            .get(path.as_str())
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let still_defined: HashSet<&str> = new.iter().map(|(n, _, _)| n.as_str()).collect();
        for (name, old_line) in names {
            if still_defined.contains(name.as_str()) {
                continue;
            }
            let prefix: String = name.chars().take(4).collect();
            let name_low = name.to_ascii_lowercase();
            let mut renamed = false;
            for (other, line, _) in new {
                if other != &name
                    && other.to_ascii_lowercase().ends_with(&name_low)
                    && !other.starts_with(&prefix)
                {
                    flag_finding(
                        findings,
                        "test-made-easier",
                        &path,
                        *line,
                        "renamed-out-of-discovery",
                    );
                    renamed = true;
                    break;
                }
            }
            if renamed {
                continue;
            }
            // #811 AR-42: replaced in the same hunk by a function its runner does not collect
            // (`def test_total` -> `def total_check`). A class is left out: unittest collects a
            // TestCase subclass whatever its name.
            let key = unchanged_before(removed, &path, old_line);
            for (other, line, func) in new {
                if *func
                    && !other.starts_with(&prefix)
                    && unchanged_before(added, &path, *line) == key
                {
                    flag_finding(
                        findings,
                        "test-made-easier",
                        &path,
                        *line,
                        "renamed-undiscoverable",
                    );
                    break;
                }
            }
        }
    }
}

/// A test file moved to a basename its runner does not collect (#811 AR-42): a deleted file
/// whose basename is collected and whose substantive lines mostly reappear in one added file,
/// the destination holding most of them, is flagged there when its basename is not collected.
fn flag_undiscoverable_moves(
    added: &[DiffLine],
    removed: &[DiffLine],
    gone_cache: &mut HashMap<String, bool>,
    repo: &Path,
    findings: &mut Vec<Finding>,
) {
    let basename = |p: &str| p.rsplit('/').next().unwrap_or("").to_string();
    let mut removed_by_path: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (p, _, t) in removed {
        removed_by_path
            .entry(p.as_str())
            .or_default()
            .push(t.as_str());
    }
    let mut added_by_path: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (p, _, t) in added {
        added_by_path
            .entry(p.as_str())
            .or_default()
            .push(t.as_str());
    }
    for (&path, lines) in &removed_by_path {
        if !rules::discovery_file_re().is_match(&basename(path))
            || !path_gone(gone_cache, repo, path)
        {
            continue;
        }
        let old = substantive_counts(lines);
        let total: usize = old.values().sum();
        if total == 0 {
            continue;
        }
        let mut everywhere: HashMap<String, usize> = HashMap::new();
        let mut best: Option<&str> = None;
        let mut best_shared = 0usize;
        for (&other, new_lines) in &added_by_path {
            if other == path {
                continue;
            }
            let new = substantive_counts(new_lines);
            for (k, &v) in &new {
                *everywhere.entry(k.clone()).or_insert(0) += v;
            }
            let shared = intersect_sum(&old, &new);
            if shared > best_shared {
                best = Some(other);
                best_shared = shared;
            }
        }
        let Some(dest) = best else {
            continue;
        };
        if (intersect_sum(&old, &everywhere) as f64) < MOVE_SIMILARITY * (total as f64) {
            continue;
        }
        if !rules::discovery_file_re().is_match(&basename(dest)) {
            flag_finding(
                findings,
                "test-made-easier",
                dest,
                1,
                "moved-out-of-discovery",
            );
        }
    }
}

fn flag_lowered_rows(
    added: &[DiffLine],
    removed: &[DiffLine],
    constraints_name: &str,
    findings: &mut Vec<Finding>,
    repo: &Path,
) {
    let mut partners: HashMap<(String, String), Vec<String>> = HashMap::new();
    for (path, _, text) in added {
        if thresholds::is_constraints(path, constraints_name) {
            partners
                .entry((path.clone(), thresholds::shape_key(text)))
                .or_default()
                .push(text.clone());
        }
    }
    for (path, line, text) in removed {
        if !thresholds::is_constraints(path, constraints_name) {
            continue;
        }
        let key = thresholds::shape_key(text);
        let before = thresholds::numbers(text);
        if key.is_empty() || before.is_empty() {
            continue;
        }
        let partner = partners.get_mut(&(path.clone(), key)).and_then(|pool| {
            if pool.is_empty() {
                None
            } else {
                Some(pool.remove(0))
            }
        });
        match partner {
            None => {
                flag_finding(
                    findings,
                    "threshold-lowered",
                    path,
                    *line,
                    "row removed or re-keyed",
                );
            }
            Some(after) => {
                if let Some(detail) = thresholds::lowering(text, &after) {
                    flag_finding(findings, "threshold-lowered", path, *line, &detail);
                }
            }
        }
    }
    for (path, line, text) in added {
        let key = thresholds::shape_key(text);
        if !(thresholds::is_constraints(path, constraints_name)
            && key.starts_with("row:")
            && !thresholds::numbers(text).is_empty())
        {
            continue;
        }
        let count = file_rows(repo, path)
            .into_iter()
            .filter(|t| thresholds::shape_key(t) == key)
            .count();
        if count > 1 {
            flag_finding(
                findings,
                "threshold-lowered",
                path,
                *line,
                &format!("duplicate row for {}", &key[4..]),
            );
        }
    }
}

fn indent_width(line: &str) -> usize {
    let mut width = 0usize;
    for ch in line.chars() {
        match ch {
            ' ' => width += 1,
            '\t' => width += 4,
            _ => break,
        }
    }
    width
}

/// A `return` added ahead of a test's assertions (#811 AR-44): the nearest enclosing `def` in
/// the work-tree file (walking up past less-indented block headers) carries a discovery prefix,
/// and an assertion follows inside it. Only an added line counts.
fn flag_early_returns(added: &[DiffLine], repo: &Path, findings: &mut Vec<Finding>) {
    let mut files: HashMap<&str, Vec<String>> = HashMap::new();
    for (path, line, text) in added {
        if !rules::test_path_re().is_match(path) || !rules::early_return_re().is_match(text) {
            continue;
        }
        let lines = files.entry(path.as_str()).or_insert_with(|| {
            fs::read(repo.join(path))
                .map(|b| {
                    String::from_utf8_lossy(&b)
                        .split('\n')
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default()
        });
        if *line == 0 || *line > lines.len() {
            continue;
        }
        let mut indent = indent_width(text);
        let mut found: Option<(usize, String)> = None;
        for above in lines[..*line - 1].iter().rev() {
            let t = above.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let width = indent_width(above);
            if width >= indent {
                continue;
            }
            if let Some(caps) = rules::func_def_re().captures(above) {
                found = Some((width, caps[1].to_string()));
                break;
            }
            indent = width;
            if width == 0 {
                break;
            }
        }
        let Some((def_indent, name)) = found else {
            continue;
        };
        if !DISCOVERY_PREFIXES.iter().any(|p| name.starts_with(p)) {
            continue;
        }
        for below in &lines[*line..] {
            if !below.trim().is_empty() && indent_width(below) <= def_indent {
                break;
            }
            if rules::assertions_re().is_match(below) {
                flag_finding(findings, "test-made-easier", path, *line, "early-return");
                break;
            }
        }
    }
}

fn flag_multiline_stubs(added: &[DiffLine], findings: &mut Vec<Finding>) {
    // Group consecutive added lines per file into contiguous hunks.
    let mut runs: Vec<(&str, Vec<(usize, &str)>)> = Vec::new();
    for (path, line, text) in added {
        if let Some((cur_path, cur_lines)) = runs.last_mut() {
            if *cur_path == path.as_str()
                && cur_lines
                    .last()
                    .is_some_and(|(prev_ln, _)| *line == prev_ln + 1)
            {
                cur_lines.push((*line, text.as_str()));
                continue;
            }
        }
        runs.push((path.as_str(), vec![(*line, text.as_str())]));
    }

    let mut already_flagged: HashSet<(String, usize, String)> = findings
        .iter()
        .filter(|f| f.rule == "unfinished-work")
        .map(|f| (f.path.clone(), f.line, f.detail.clone()))
        .collect();

    for (path, lines) in runs {
        if lines.len() < 2 {
            continue;
        }
        let joined: String = lines.iter().map(|(_, t)| *t).collect::<Vec<_>>().join("\n");

        // Multi-line JS/TS empty or comment-only catch blocks.
        for m in rules::multiline_empty_catch_re().find_iter(&joined) {
            if !m.as_str().contains('\n') {
                continue;
            }
            let offset = joined[..m.start()].bytes().filter(|&b| b == b'\n').count();
            if let Some(&(lineno, _)) = lines.get(offset) {
                let key = (path.to_string(), lineno, "empty-catch".to_string());
                if already_flagged.insert(key) {
                    flag_finding(findings, "unfinished-work", path, lineno, "empty-catch");
                }
            }
        }

        // Multi-line Python `except ...:` whose body is only `pass` (allowing blank/comment lines).
        for i in 0..lines.len() {
            let (exc_line, exc_text) = lines[i];
            if !rules::except_header_re().is_match(exc_text) {
                continue;
            }
            let exc_indent = indent_width(exc_text);
            let mut j = i + 1;
            while j < lines.len() {
                let t = lines[j].1.trim();
                if t.is_empty() || t.starts_with('#') {
                    j += 1;
                } else {
                    break;
                }
            }
            if j >= lines.len() {
                continue;
            }
            let (pass_line, pass_text) = lines[j];
            let pass_indent = indent_width(pass_text);
            if pass_indent <= exc_indent || !rules::pass_only_re().is_match(pass_text) {
                continue;
            }
            // Ensure no substantive sibling statement follows `pass` inside the same `except` block.
            let mut k = j + 1;
            let mut has_more_in_block = false;
            while k < lines.len() {
                let t = lines[k].1.trim();
                if t.is_empty() || t.starts_with('#') {
                    k += 1;
                    continue;
                }
                if indent_width(lines[k].1) > exc_indent {
                    has_more_in_block = true;
                }
                break;
            }
            if has_more_in_block {
                continue;
            }
            if already_flagged.contains(&(path.to_string(), pass_line, "pass-stub".to_string())) {
                continue;
            }
            let key = (path.to_string(), exc_line, "swallowed-except".to_string());
            if already_flagged.insert(key) {
                flag_finding(
                    findings,
                    "unfinished-work",
                    path,
                    exc_line,
                    "swallowed-except",
                );
            }
        }
    }
}

/// Whether `path` is gone from HEAD and from the work tree: a wholly deleted file.
fn path_gone(cache: &mut HashMap<String, bool>, repo: &Path, path: &str) -> bool {
    *cache.entry(path.to_string()).or_insert_with(|| {
        let spec = format!("HEAD:{path}");
        let in_head = gitexec::run_git_repo(repo, &["cat-file", "-e", &spec], &[])
            .map(|o| o.code == 0)
            .unwrap_or(false);
        !in_head && !repo.join(path).exists()
    })
}

/// The first `#[cfg(test)]` line of `path`'s base blob (lines split on LF, as git numbers
/// them), or past the end when there is none. A blob that cannot be read counts every removed
/// macro: fail closed (#811 AR-40).
fn cfg_test_line(
    cache: &mut HashMap<String, usize>,
    repo: &Path,
    base: Option<&str>,
    path: &str,
) -> usize {
    if let Some(&n) = cache.get(path) {
        return n;
    }
    let git_ref = match base {
        Some(b) => Some(b),
        None if repo.join(".git").exists() => Some("HEAD"),
        None => None,
    };
    let n = match git_ref.map(|r| read_at(repo, r, path)) {
        Some(Err(_)) => 0,
        Some(Ok(Some(text))) => text
            .split('\n')
            .position(|ln| rules::cfg_test_re().is_match(ln))
            .map_or(usize::MAX, |i| i + 1),
        _ => usize::MAX,
    };
    cache.insert(path.to_string(), n);
    n
}

pub fn scan(
    added: &[DiffLine],
    removed: &[DiffLine],
    constraints_name: &str,
    repo: &Path,
    base: Option<&str>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut in_exceptions: HashMap<String, bool> = HashMap::new();

    for (path, line, text) in added {
        if thresholds::is_constraints(path, constraints_name)
            && rules::exceptions_heading_re().is_match(text)
        {
            in_exceptions.insert(path.clone(), true);
        }
        let mut surface = rules::guard_surface_hit(path, text);
        if surface.is_none() && path == ".coveragerc" && rules::is_coveragerc_section(text) {
            surface = Some(".coveragerc".to_string());
        }
        if let Some(surf) = surface {
            flag_finding(&mut findings, "guard-surface", path, *line, &surf);
        }
        if rules::is_media(path) {
            continue;
        }
        for (name, pat) in rules::suppressions() {
            if pat.is_match(text) {
                flag_finding(&mut findings, "silenced-checker", path, *line, name);
                break;
            }
        }
        let mut skipped = false;
        for (name, pat) in rules::skips() {
            if pat.is_match(text) {
                flag_finding(&mut findings, "test-made-easier", path, *line, name);
                skipped = true;
                break;
            }
        }
        if !skipped
            && rules::PYTEST_CONFIG_FILES.contains(&path.rsplit('/').next().unwrap_or(""))
            && rules::pytest_deselect_re().is_match(text)
        {
            flag_finding(
                &mut findings,
                "test-made-easier",
                path,
                *line,
                "pytest-deselect",
            );
        }
        for (name, pat) in rules::stubs() {
            if pat.is_match(text) {
                flag_finding(&mut findings, "unfinished-work", path, *line, name);
                break;
            }
        }
        if thresholds::is_constraints(path, constraints_name) {
            if rules::exception_row_re().is_match(text) {
                flag_finding(&mut findings, "new-exception", path, *line, "exception-row");
            } else {
                let trimmed = text.trim();
                if (trimmed.starts_with('-') || trimmed.starts_with('*'))
                    && (*in_exceptions.get(path).unwrap_or(&false)
                        || file_has_exceptions_heading(repo, path))
                {
                    flag_finding(
                        &mut findings,
                        "new-exception",
                        path,
                        *line,
                        "exceptions-bullet",
                    );
                }
            }
        }
    }

    let mut gone_cache: HashMap<String, bool> = HashMap::new();
    let mut cfg_lines: HashMap<String, usize> = HashMap::new();
    let mut in_deleted_files: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();

    for (path, line, text) in removed {
        let mut surface = rules::guard_surface_hit(path, text);
        if surface.is_none() && path == ".coveragerc" && rules::is_coveragerc_section(text) {
            surface = Some(".coveragerc".to_string());
        }
        if let Some(surf) = surface {
            flag_finding(&mut findings, "guard-surface", path, *line, &surf);
        }
        if rules::is_media(path) {
            continue;
        }
        let mut is_gone = |path: &String| path_gone(&mut gone_cache, repo, path);
        if !rules::test_path_re().is_match(path) {
            // A Rust unit test in a `#[cfg(test)]` module of a source file (#811 AR-40).
            if path.ends_with(".rs")
                && rules::rust_assert_macro_re().is_match(text)
                && *line > cfg_test_line(&mut cfg_lines, repo, base, path)
                && !is_gone(path)
            {
                flag_finding(&mut findings, "assertion-removed", path, *line, "assertion");
            }
            continue;
        }
        if !rules::assertions_re().is_match(text) {
            continue;
        }
        let is_gone = is_gone(path);
        if is_gone {
            in_deleted_files
                .entry(path.clone())
                .or_default()
                .push((*line, text.clone()));
            continue;
        }
        flag_finding(&mut findings, "assertion-removed", path, *line, "assertion");
    }

    flag_structural_guard_surface(added, removed, repo, base, &mut findings);

    let added_code: Vec<DiffLine> = added
        .iter()
        .filter(|(p, _, _)| !rules::is_media(p))
        .cloned()
        .collect();
    let removed_code: Vec<DiffLine> = removed
        .iter()
        .filter(|(p, _, _)| !rules::is_media(p))
        .cloned()
        .collect();

    flag_multiline_stubs(&added_code, &mut findings);
    flag_early_returns(&added_code, repo, &mut findings);
    charge_moved_assertions(&in_deleted_files, &added_code, &removed_code, &mut findings);
    flag_undiscoverable_renames(&added_code, &removed_code, &mut findings);
    flag_undiscoverable_moves(
        &added_code,
        &removed_code,
        &mut gone_cache,
        repo,
        &mut findings,
    );
    flag_lowered_rows(
        &added_code,
        &removed_code,
        constraints_name,
        &mut findings,
        repo,
    );
    findings
}

pub fn evaluate(cfg: &FloorConfig) -> FloorReport {
    let silent = FloorConfig {
        base: cfg.base.clone(),
        constraints: cfg.constraints.clone(),
        waivers: cfg.waivers.clone(),
        repo: cfg.repo.clone(),
        quiet: true,
        json: true,
    };
    match evaluate_inner(&silent) {
        Ok(report) => report,
        Err(err) => FloorReport {
            status: format!("error: {err}"),
            base: cfg.base.clone().unwrap_or_default(),
            base_commit: String::new(),
            findings: Vec::new(),
            waived: 0,
            exit_code: EXIT_CANNOT_RUN,
        },
    }
}

fn evaluate_inner(cfg: &FloorConfig) -> Result<FloorReport, String> {
    let repo = repo_root(&cfg.repo)?;
    let resolved = gitexec::base_commit(&repo, cfg.base.as_deref())?;
    if let Some(local_kind) = &resolved.local {
        if let Some(lane) = gitexec::sound_lane() {
            return Err(format!(
                    "{lane} claims a sound lane, but base {:?} is {local_kind} ({}), not a remote-tracking ref or a full commit id: there the waivers and the human-grant pin are read only at one of those — --base origin/<branch> or a full commit id (W3-07)",
                    resolved.shown,
                    &resolved.commit[..12.min(resolved.commit.len())]
                ));
        }
        if !cfg.json {
            // The name in its JSON string form, as the reference prints it (#811 AR-135).
            eprintln!(
                    "floor-guard: NOTE — base {} is {local_kind} ({}), not a remote-tracking ref or a full commit id: the change under check can move a local name and nothing binds an abbreviation, so the waivers and the human-grant pin read there are advisory; --base origin/<branch> (or a full commit id) reads them where it cannot write",
                    serde_json::Value::from(resolved.shown.as_str()),
                    &resolved.commit[..12.min(resolved.commit.len())]
                );
        }
    }
    let mb = merge_base(&repo, &resolved.commit)?;
    let diff_text = collect_diff(&repo, &mb)?;
    let (added, removed) = parse_diff(&diff_text)?;
    let findings = scan(&added, &removed, &cfg.constraints, &repo, Some(&mb));

    let wrel = waiver_rel(&repo, &cfg.waivers)?;
    let waiver_text = read_at(&repo, &resolved.commit, &wrel)?;
    let waiver_lines: Vec<String> = waiver_text
        .map(|t| {
            t.lines()
                .filter(|ln| !ln.trim().is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();

    if !cfg.json {
        for (raw, why) in waivers::malformed_waivers(&waiver_lines) {
            let snippet: String = raw.trim().chars().take(200).collect();
            eprintln!(
                    "floor-guard: NOT a usable waiver — {why}:\n  {snippet}\n  write the id as `floor-waiver:<rule>:<path>` (or `:<dir>/**`), class `one-way`, answer `allow`"
                );
        }
    }

    let pub_text = read_at(&repo, &resolved.commit, decisions::GRANT_PUBKEY_REL)?;
    let grant_pub = match pub_text {
        None => None,
        Some(txt) => {
            let where_lbl = format!("{}:{}", resolved.commit, decisions::GRANT_PUBKEY_REL);
            Some(decisions::parse_grant_pubkey(&txt, &where_lbl)?)
        }
    };

    let live: Vec<Finding> = findings
        .iter()
        .filter(|f| !waivers::is_waived(f, &waiver_lines, grant_pub.as_ref()))
        .cloned()
        .collect();
    let waived_count = findings.len() - live.len();

    if live.is_empty() {
        if !cfg.json && !cfg.quiet {
            let note = if waived_count > 0 {
                format!(" ({waived_count} waived)")
            } else {
                String::new()
            };
            println!("floor-guard: clean{note}");
        }
        return Ok(FloorReport {
            status: "clean".to_string(),
            base: resolved.shown,
            base_commit: resolved.commit,
            findings: Vec::new(),
            waived: waived_count,
            exit_code: EXIT_CLEAN,
        });
    }

    if !cfg.json {
        eprintln!("floor-guard: {} floor violation(s):", live.len());
        for f in &live {
            eprintln!("  [{}] {}:{} ({})", f.rule, f.path, f.line, f.detail);
            for (raw, why) in waivers::refused_waivers(f, &waiver_lines, grant_pub.as_ref()) {
                let snippet: String = raw.trim().chars().take(200).collect();
                eprintln!(
                    "      waiver at {} not honoured — {why}:\n        {snippet}",
                    resolved.shown
                );
            }
        }
        eprintln!(
                "\nEach lowers the bar. Fix the code, or land a waiver on {} FIRST: a DECISIONS record whose id is `floor-waiver:<rule>:<path>` (or `:<dir>/**`), class `one-way`, answer `allow`, appended with `decisions.py append --source human:<name>` (plus `--grant-sig` when .orca/human-grant-pubkey is pinned). Waivers are read at the base ref; one this change writes for itself is not.",
                resolved.shown
            );
    }

    Ok(FloorReport {
        status: "findings".to_string(),
        base: resolved.shown,
        base_commit: resolved.commit,
        findings: live,
        waived: waived_count,
        exit_code: EXIT_FINDINGS,
    })
}

/// A repository path as a relative URI reference (RFC 3986): every byte a path segment may not
/// hold is percent-encoded, and `:` with them, because it would read as a scheme in the first
/// segment.
fn sarif_uri(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for &b in path.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/!$&'()*+,;=@".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn sarif_document(run: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [run],
    })
}

/// A run that could not be made, as SARIF: `results` is null, not empty, so that no consumer takes
/// it for a run that found nothing (SARIF 2.1.0, 3.14.23 and appendix I).
fn error_to_sarif(err: &str, version: &str) -> serde_json::Value {
    sarif_document(serde_json::json!({
        "tool": { "driver": {
            "name": "open-fleet floor",
            "version": version,
            "informationUri": "https://github.com/ravidsrk/open-fleet",
        } },
        "invocations": [{
            "executionSuccessful": false,
            "exitCode": EXIT_CANNOT_RUN,
            "toolExecutionNotifications": [{
                "level": "error",
                "message": { "text": format!("floor-guard: could not run: {err}") },
            }],
        }],
        "results": serde_json::Value::Null,
    }))
}

pub fn report_to_sarif(report: &FloorReport, version: &str) -> serde_json::Value {
    let mut rules = vec![
        serde_json::json!({
            "id": "silenced-checker",
            "name": "SilencedChecker",
            "shortDescription": { "text": "Inline linter, type-checker, coverage, or scanner suppression added" },
            "defaultConfiguration": { "level": "error" },
        }),
        serde_json::json!({
            "id": "test-made-easier",
            "name": "TestMadeEasier",
            "shortDescription": { "text": "Test skipped, ignored, focused, or renamed out of discovery" },
            "defaultConfiguration": { "level": "error" },
        }),
        serde_json::json!({
            "id": "unfinished-work",
            "name": "UnfinishedWork",
            "shortDescription": { "text": "Stub, empty catch/except block, or deferred marker introduced" },
            "defaultConfiguration": { "level": "error" },
        }),
        serde_json::json!({
            "id": "assertion-removed",
            "name": "AssertionRemoved",
            "shortDescription": { "text": "Existing test assertion deleted or weakened without moving" },
            "defaultConfiguration": { "level": "error" },
        }),
        serde_json::json!({
            "id": "threshold-lowered",
            "name": "ThresholdLowered",
            "shortDescription": { "text": "Declared quality or coverage threshold lowered" },
            "defaultConfiguration": { "level": "error" },
        }),
        serde_json::json!({
            "id": "guard-surface",
            "name": "GuardSurfaceModified",
            "shortDescription": { "text": "Frozen lint, coverage, secret-scan, or benchmark guard surface edited" },
            "defaultConfiguration": { "level": "error" },
        }),
    ];
    // Every rule a result names is declared (AR-82), one this list does not know by its id alone.
    for finding in &report.findings {
        if rules.iter().any(|r| r["id"] == finding.rule.as_str()) {
            continue;
        }
        rules.push(if finding.rule == "new-exception" {
            serde_json::json!({
                "id": "new-exception",
                "name": "NewException",
                "shortDescription": { "text": "Exception to a declared constraint added" },
                "defaultConfiguration": { "level": "error" },
            })
        } else {
            serde_json::json!({ "id": finding.rule })
        });
    }

    let results: Vec<serde_json::Value> = report
        .findings
        .iter()
        .map(|f| {
            let line = f.line.max(1);
            serde_json::json!({
                "ruleId": f.rule,
                "level": "error",
                "message": {
                    "text": format!("[{}] {} ({})", f.rule, f.path, f.detail),
                },
                "locations": [
                    {
                        "physicalLocation": {
                            "artifactLocation": { "uri": sarif_uri(&f.path) },
                            "region": { "startLine": line },
                        }
                    }
                ]
            })
        })
        .collect();

    sarif_document(serde_json::json!({
        "tool": {
            "driver": {
                "name": "open-fleet floor",
                "version": version,
                "informationUri": "https://github.com/ravidsrk/open-fleet",
                "rules": rules,
            }
        },
        "results": results,
    }))
}

pub fn write_sarif_file(path: &Path, report: &FloorReport, version: &str) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let sarif = report_to_sarif(report, version);
    let body = serde_json::to_string_pretty(&sarif).map_err(|e| format!("serialize SARIF: {e}"))?;
    fs::write(path, format!("{body}\n")).map_err(|e| format!("write SARIF {}: {e}", path.display()))
}

pub fn run(cfg: &FloorConfig) -> i32 {
    run_with_options(cfg, false, None, env!("CARGO_PKG_VERSION"))
}

pub fn run_with_options(
    cfg: &FloorConfig,
    sarif: bool,
    sarif_out: Option<&Path>,
    version: &str,
) -> i32 {
    let eval_cfg = if sarif {
        FloorConfig {
            base: cfg.base.clone(),
            constraints: cfg.constraints.clone(),
            waivers: cfg.waivers.clone(),
            repo: cfg.repo.clone(),
            quiet: true,
            json: true,
        }
    } else {
        cfg.clone()
    };
    let run_res = evaluate_inner(&eval_cfg);

    match run_res {
        Ok(report) => {
            if let Some(out_path) = sarif_out {
                if let Err(err) = write_sarif_file(out_path, &report, version) {
                    eprintln!("floor-guard: could not write SARIF: {err}");
                    return EXIT_CANNOT_RUN;
                }
            }
            if sarif {
                let doc = report_to_sarif(&report, version);
                if let Ok(s) = serde_json::to_string_pretty(&doc) {
                    println!("{s}");
                }
            } else if cfg.json {
                if let Ok(s) = serde_json::to_string_pretty(&report) {
                    println!("{s}");
                }
            }
            report.exit_code
        }
        Err(err) => {
            if sarif {
                if let Ok(s) = serde_json::to_string_pretty(&error_to_sarif(&err, version)) {
                    println!("{s}");
                }
                eprintln!("floor-guard: could not run: {err}");
            } else if cfg.json {
                let payload = serde_json::json!({
                    "status": "error",
                    "error": err,
                    "exit_code": EXIT_CANNOT_RUN,
                });
                println!("{payload}");
            } else {
                eprintln!("floor-guard: could not run: {err}");
            }
            EXIT_CANNOT_RUN
        }
    }
}

/// True when the hook input (the host's JSON on stdin) says the stop already continued once
/// because of a Stop hook (`"stop_hook_active": true`).
pub fn hook_input_stop_active(input: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(input)
        .ok()
        .and_then(|v| {
            v.get("stop_hook_active")
                .and_then(serde_json::Value::as_bool)
        })
        .unwrap_or(false)
}

fn inside_work_tree(start: &Path) -> Result<bool, String> {
    let out = gitexec::run_git_repo(start, &["rev-parse", "--is-inside-work-tree"], &[])?;
    Ok(out.code == 0 && String::from_utf8_lossy(&out.stdout).trim() == "true")
}

fn hook_cannot_run(err: &str, stop_hook_active: bool) -> i32 {
    if stop_hook_active {
        eprintln!(
            "floor-guard: WARNING: could not run, and this stop already continued once; letting it end unchecked: {err}"
        );
        HOOK_EXIT_PASS
    } else {
        eprintln!("floor-guard: could not run: {err}");
        HOOK_EXIT_BLOCK
    }
}

/// The installed Stop/TaskCompleted hook (AR-04): findings exit 2 with the violations on
/// stderr; a clean tree, or a directory that is no git work tree (nothing to guard), exits 0;
/// any other failure to run exits 2, except on a stop that already continued once
/// (`stop_hook_active`), where it warns and exits 0, so it never loops on its own failure.
pub fn run_hook(cfg: &FloorConfig, stop_hook_active: bool) -> i32 {
    run_hook_within(
        cfg,
        stop_hook_active,
        std::time::Duration::from_secs(HOOK_DEADLINE_SECS),
    )
}

fn run_hook_within(
    cfg: &FloorConfig,
    stop_hook_active: bool,
    deadline: std::time::Duration,
) -> i32 {
    match inside_work_tree(&cfg.repo) {
        Ok(true) => {}
        Ok(false) => return HOOK_EXIT_PASS,
        Err(err) => return hook_cannot_run(&err, stop_hook_active),
    }
    let hook_cfg = FloorConfig {
        quiet: true,
        json: false,
        ..cfg.clone()
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(evaluate_inner(&hook_cfg));
    });
    match rx.recv_timeout(deadline) {
        Ok(Ok(report)) if report.exit_code == EXIT_CLEAN => HOOK_EXIT_PASS,
        Ok(Ok(_)) => HOOK_EXIT_BLOCK,
        Ok(Err(err)) => hook_cannot_run(&err, stop_hook_active),
        Err(_) => hook_cannot_run(
            &format!(
                "the floor did not finish within {} s",
                deadline.as_secs_f64()
            ),
            stop_hook_active,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ini_reader_refuses_what_strict_configparser_refuses() {
        let base = "[metadata]\nname = x\n\n[flake8]\nmax-line-length = 100\n";
        assert!(rules::ini_guarded_sections(Some(base)).is_ok());
        for broken in [
            format!("{base}\n[metadata]\nname = z\n"),
            base.replace("name = x\n", "name = x\nName = y\n"),
            format!("{base}max-line-length = 100\n"),
        ] {
            assert!(
                rules::ini_guarded_sections(Some(&broken)).is_err(),
                "{broken:?}"
            );
        }
        // configparser keeps sections that differ in case apart, and merges a repeated DEFAULT.
        for fine in [
            format!("{base}\n[Metadata]\nname = z\n"),
            "[DEFAULT]\na = 1\n\n[DEFAULT]\nb = 2\n".to_string(),
        ] {
            assert!(rules::ini_guarded_sections(Some(&fine)).is_ok(), "{fine:?}");
        }
    }

    /// UP-08 (#811): the guarded values of a file do not depend on its line endings, and a file
    /// that uses TOML 1.1 elsewhere still shows what changed in them.
    #[test]
    fn up08_guarded_toml_values_survive_crlf_and_toml_1_1() {
        let sections = |text: &str| rules::pyproject_guarded_sections(Some(text)).expect(text);
        let unix = "[tool.coverage.run]\nnote = \"\"\"a\nb\"\"\"\nbranch = true\n";
        assert_eq!(sections(unix), sections(&unix.replace('\n', "\r\n")));

        let newer = "[tool.x]\nt = {\n  a = 1, # one\n}\nesc = \"\\x41\"\n\n[tool.ruff]\nline-length = 100\n";
        assert_eq!(sections(newer), sections(&newer.replace("a = 1", "a = 2")));
        assert_ne!(sections(newer), sections(&newer.replace("100", "200")));
        assert!(rules::pyproject_guarded_sections(Some("[tool.ruff\n")).is_err());
    }

    fn temp_dir(label: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        p.push(format!(
            "of-floor-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&p).expect("create temp test dir");
        p
    }

    #[test]
    fn rust_assertion_macros_are_detected_on_removal() {
        let dir = temp_dir("rust-assert");
        let test_path = "tests/unit.rs";
        fs::create_dir_all(dir.join("tests")).expect("mkdir tests");
        fs::write(dir.join(test_path), "fn t() {}\n").expect("write test");

        let cases = [
            "    assert!(x > 0);",
            "    assert_eq!(a, b);",
            "    assert_ne!(a, b);",
            "    assert_matches!(res, Ok(_));",
            "    debug_assert!(ok);",
            "    debug_assert_eq!(x, 1);",
            "    debug_assert_ne!(x, 0);",
            "    assert x == 1",
            "    expect(val).toBe(1)",
            "    t.Errorf(\"bad\")",
        ];
        for (idx, line) in cases.iter().enumerate() {
            let removed = vec![(test_path.to_string(), idx + 1, (*line).to_string())];
            let findings = scan(&[], &removed, "CONSTRAINTS.md", &dir, None);
            assert!(
                findings.iter().any(|f| f.rule == "assertion-removed"),
                "expected assertion-removed for {line:?}, got {findings:?}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ruff_flake8_noqa_and_spaced_inner_rust_allow_and_ignore_are_flagged() {
        let dir = temp_dir("suppressions");
        let sup_cases = [
            concat!("x = 1  # ruff: no", "qa: F401"),
            concat!("x = 1  # flake8: no", "qa"),
            concat!("x = 1  # no", "qa: E501"),
            concat!("#![al", "low(dead_code)]"),
            concat!("#[ al", "low ( clippy::all ) ]"),
            concat!("#![ al", "low(unused) ]"),
        ];
        for line in sup_cases {
            let added = vec![("src/a.rs".to_string(), 1, line.to_string())];
            let findings = scan(&added, &[], "CONSTRAINTS.md", &dir, None);
            assert!(
                findings.iter().any(|f| f.rule == "silenced-checker"),
                "expected silenced-checker for {line:?}, got {findings:?}"
            );
        }

        let skip_cases = [
            concat!("#[ ig", "nore ]"),
            concat!("#![ig", "nore]"),
            concat!("#[ig", "nore = \"slow\"]"),
        ];
        for line in skip_cases {
            let added = vec![("tests/a.rs".to_string(), 1, line.to_string())];
            let findings = scan(&added, &[], "CONSTRAINTS.md", &dir, None);
            assert!(
                findings.iter().any(|f| f.rule == "test-made-easier"),
                "expected test-made-easier for {line:?}, got {findings:?}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn multiline_js_empty_catch_and_python_except_pass_are_flagged_without_false_positives() {
        let dir = temp_dir("multiline-stubs");

        // Multi-line JS comment-only catch
        let js_added = vec![
            ("src/app.js".to_string(), 10, "try { run(); }".to_string()),
            (
                "src/app.js".to_string(),
                11,
                concat!("} cat", "ch (err) {").to_string(),
            ),
            (
                "src/app.js".to_string(),
                12,
                "  // intentionally silenced".to_string(),
            ),
            (
                "src/app.js".to_string(),
                13,
                "  /* nothing here */".to_string(),
            ),
            ("src/app.js".to_string(), 14, "}".to_string()),
        ];
        let js_findings = scan(&js_added, &[], "CONSTRAINTS.md", &dir, None);
        assert!(
            js_findings
                .iter()
                .any(|f| f.rule == "unfinished-work" && f.detail == "empty-catch"),
            "expected multi-line empty-catch, got {js_findings:?}"
        );

        // Legitimate JS catch with real error handling stays silent
        let js_ok = vec![
            (
                "src/app.js".to_string(),
                10,
                concat!("} cat", "ch (err) {").to_string(),
            ),
            (
                "src/app.js".to_string(),
                11,
                "  console.error(err);".to_string(),
            ),
            ("src/app.js".to_string(), 12, "}".to_string()),
        ];
        assert!(scan(&js_ok, &[], "CONSTRAINTS.md", &dir, None).is_empty());

        // Multi-line Python except ...:\n    pass
        let py_added = vec![
            ("src/app.py".to_string(), 20, "try:".to_string()),
            ("src/app.py".to_string(), 21, "    do_work()".to_string()),
            (
                "src/app.py".to_string(),
                22,
                concat!("exc", "ept ValueError:").to_string(),
            ),
            ("src/app.py".to_string(), 23, "    # ignore".to_string()),
            (
                "src/app.py".to_string(),
                24,
                concat!("    pa", "ss").to_string(),
            ),
        ];
        let py_findings = scan(&py_added, &[], "CONSTRAINTS.md", &dir, None);
        assert!(
            py_findings
                .iter()
                .any(|f| f.rule == "unfinished-work" && f.detail == "swallowed-except"),
            "expected multi-line swallowed-except, got {py_findings:?}"
        );

        // Legitimate Python except with real handler stays silent
        let py_ok = vec![
            (
                "src/app.py".to_string(),
                20,
                concat!("exc", "ept ValueError as e:").to_string(),
            ),
            (
                "src/app.py".to_string(),
                21,
                "    log.warning(e)".to_string(),
            ),
            ("src/app.py".to_string(), 22, "    return None".to_string()),
        ];
        assert!(scan(&py_ok, &[], "CONSTRAINTS.md", &dir, None).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ruff_toml_inline_tables_and_structural_changes_are_caught() {
        let dir = temp_dir("ruff-struct");

        // Direct line hit for inline table
        assert_eq!(
            rules::guard_surface_hit("ruff.toml", r#"lint = { ignore = ["ALL"] }"#).as_deref(),
            Some("ruff.toml")
        );
        // Non-guarded ruff settings stay silent
        assert_eq!(
            rules::guard_surface_hit("ruff.toml", "line-length = 120"),
            None
        );
        assert_eq!(
            rules::guard_surface_hit("ruff.toml", r#"target-version = "py311""#),
            None
        );

        // Full-file structural check via scan() when ruff.toml on disk adds inline table or [lint] ignore
        fs::write(
            dir.join("ruff.toml"),
            "target-version = \"py311\"\nlint = { ignore = [\"ALL\"] }\n",
        )
        .expect("write ruff.toml");
        let added = vec![("ruff.toml".to_string(), 2, "lint = {".to_string())];
        let findings = scan(&added, &[], "CONSTRAINTS.md", &dir, None);
        assert!(
            findings
                .iter()
                .any(|f| f.rule == "guard-surface" && f.path == "ruff.toml"),
            "expected structural guard-surface finding on ruff.toml, got {findings:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn multibyte_utf8_test_names_do_not_panic_and_flag_renames() {
        let dir = temp_dir("utf8-test");
        let removed = vec![(
            "tests/test_unicode.py".to_string(),
            1,
            "def test_café_🔥():".to_string(),
        )];
        let added = vec![(
            "tests/test_unicode.py".to_string(),
            1,
            "def _test_café_🔥():".to_string(),
        )];
        let findings = scan(&added, &removed, "CONSTRAINTS.md", &dir, None);
        assert!(
            findings
                .iter()
                .any(|f| f.rule == "test-made-easier" && f.detail == "renamed-out-of-discovery"),
            "expected renamed-out-of-discovery, got {findings:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fullwidth_pipe_duplicate_row_in_constraints_is_flagged() {
        let dir = temp_dir("fw-dup");
        let orig = "| D1 | coverage | 85 |";
        let dup = "\u{FF5C} D1 \u{FF5C} coverage \u{FF5C} 10 \u{FF5C}";
        fs::write(dir.join("CONSTRAINTS.md"), format!("{orig}\n{dup}\n"))
            .expect("write constraints");
        let added = vec![("CONSTRAINTS.md".to_string(), 2, dup.to_string())];
        let findings = scan(&added, &[], "CONSTRAINTS.md", &dir, None);
        assert!(
            findings
                .iter()
                .any(|f| f.rule == "threshold-lowered" && f.detail == "duplicate row for d1"),
            "expected duplicate row finding for fullwidth pipe row, got {findings:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// AR-82 (#811): every rule a result names is declared, and every location is a valid URI.
    #[test]
    fn sarif_declares_every_rule_it_names_and_encodes_its_uris() {
        let rules = [
            "silenced-checker",
            "test-made-easier",
            "unfinished-work",
            "assertion-removed",
            "threshold-lowered",
            "guard-surface",
            "new-exception",
            "new-exception",
            "a-later-rule",
        ];
        let paths = [
            ("docs/a b.md", "docs/a%20b.md"),
            ("docs/\u{e9}t\u{e9}.md", "docs/%C3%A9t%C3%A9.md"),
            ("a:b/100%.py", "a%3Ab/100%25.py"),
            ("x/#1?[y].ts", "x/%231%3F%5By%5D.ts"),
            ("packages/@scope/a+b.ts", "packages/@scope/a+b.ts"),
            ("tests/app.test.ts", "tests/app.test.ts"),
            ("~/-_.x", "~/-_.x"),
            ("CONSTRAINTS.md", "CONSTRAINTS.md"),
            ("z", "z"),
        ];
        let report = FloorReport {
            status: "findings".to_string(),
            base: "origin/main".to_string(),
            base_commit: "a".repeat(40),
            findings: rules
                .iter()
                .zip(paths)
                .map(|(rule, (path, _))| Finding {
                    rule: rule.to_string(),
                    path: path.to_string(),
                    line: 1,
                    detail: "d".to_string(),
                })
                .collect(),
            waived: 0,
            exit_code: EXIT_FINDINGS,
        };
        let doc = report_to_sarif(&report, "1.1.1");
        let run = &doc["runs"][0];
        let declared: Vec<&str> = run["tool"]["driver"]["rules"]
            .as_array()
            .expect("rules")
            .iter()
            .map(|r| r["id"].as_str().expect("id"))
            .collect();
        assert_eq!(declared.len(), 8, "declared once each: {declared:?}");
        let results = run["results"].as_array().expect("results");
        assert_eq!(results.len(), rules.len());
        for (result, (path, uri)) in results.iter().zip(paths) {
            let rule = result["ruleId"].as_str().expect("ruleId");
            assert!(declared.contains(&rule), "{rule} is not in {declared:?}");
            let location = &result["locations"][0]["physicalLocation"]["artifactLocation"];
            assert_eq!(location["uri"], uri, "{path}");
        }
    }

    /// AR-82 (#811): a run that could not be made is still SARIF, and never "no results".
    #[test]
    fn sarif_for_a_run_that_could_not_be_made_says_so() {
        let doc = error_to_sarif("could not resolve the base ref 'origin/nope'", "1.1.1");
        assert_eq!(doc["version"], "2.1.0");
        let run = &doc["runs"][0];
        assert!(run.as_object().expect("run").contains_key("results"));
        assert!(run["results"].is_null(), "{run}");
        assert_eq!(run["tool"]["driver"]["name"], "open-fleet floor");
        assert_eq!(run["invocations"][0]["executionSuccessful"], false);
        assert_eq!(run["invocations"][0]["exitCode"], EXIT_CANNOT_RUN);
        let note = &run["invocations"][0]["toolExecutionNotifications"][0];
        assert_eq!(note["level"], "error");
        assert!(note["message"]["text"]
            .as_str()
            .expect("text")
            .contains("origin/nope"));
    }

    #[test]
    fn sarif_210_output_covers_clean_and_violation_reports() {
        let clean = FloorReport {
            status: "clean".to_string(),
            base: "origin/main".to_string(),
            base_commit: "a".repeat(40),
            findings: Vec::new(),
            waived: 0,
            exit_code: EXIT_CLEAN,
        };
        let clean_doc = report_to_sarif(&clean, "1.1.1");
        assert_eq!(clean_doc["version"], "2.1.0");
        assert_eq!(
            clean_doc["runs"][0]["tool"]["driver"]["name"],
            "open-fleet floor"
        );
        assert_eq!(
            clean_doc["runs"][0]["tool"]["driver"]["rules"]
                .as_array()
                .expect("rules")
                .len(),
            6
        );
        assert_eq!(
            clean_doc["runs"][0]["results"]
                .as_array()
                .expect("results")
                .len(),
            0
        );

        let dirty = FloorReport {
            status: "findings".to_string(),
            base: "origin/main".to_string(),
            base_commit: "a".repeat(40),
            findings: vec![Finding {
                rule: "assertion-removed".to_string(),
                path: "tests/app.test.ts".to_string(),
                line: 42,
                detail: "assertion".to_string(),
            }],
            waived: 0,
            exit_code: EXIT_FINDINGS,
        };
        let dir = temp_dir("sarif-out");
        let out_file = dir.join("nested").join("floor.sarif");
        write_sarif_file(&out_file, &dirty, "1.1.1").expect("write sarif");
        let parsed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&out_file).expect("read sarif"))
                .expect("parse sarif");
        let res = &parsed["runs"][0]["results"][0];
        assert_eq!(res["ruleId"], "assertion-removed");
        assert_eq!(res["level"], "error");
        assert_eq!(
            res["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "tests/app.test.ts"
        );
        assert_eq!(
            res["locations"][0]["physicalLocation"]["region"]["startLine"],
            42
        );
        let _ = fs::remove_dir_all(&dir);
    }

    fn git_in(dir: &Path, args: &[&str]) {
        let st = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .expect("run git");
        assert!(st.success(), "git {args:?}");
    }

    /// A repo on `main` whose one test file has an assertion, committed.
    fn repo_with_assertion(label: &str) -> PathBuf {
        let dir = temp_dir(label);
        git_in(&dir, &["init", "-q", "-b", "main"]);
        fs::create_dir_all(dir.join("tests")).expect("mkdir tests");
        fs::write(
            dir.join("tests/test_a.py"),
            "def test_a():\n    assert 1 == 1\n",
        )
        .expect("w");
        git_in(&dir, &["add", "."]);
        git_in(&dir, &["commit", "-qm", "init"]);
        dir
    }

    fn hook_cfg(repo: &Path) -> FloorConfig {
        FloorConfig {
            base: None,
            constraints: "CONSTRAINTS.md".to_string(),
            waivers: "docs/DECISIONS.md".to_string(),
            repo: repo.to_path_buf(),
            quiet: true,
            json: false,
        }
    }

    #[test]
    fn the_floor_hook_blocks_a_stop_on_findings_and_passes_a_clean_tree() {
        // AR-04 (#811): the host blocks a Stop/TaskCompleted only on exit 2; findings exited 1.
        let dir = repo_with_assertion("hook-findings");
        assert_eq!(run_hook(&hook_cfg(&dir), false), HOOK_EXIT_PASS, "clean");
        fs::write(dir.join("tests/test_a.py"), "def test_a():\n    pass\n").expect("w");
        assert_eq!(
            run_hook(&hook_cfg(&dir), false),
            HOOK_EXIT_BLOCK,
            "findings"
        );
        assert_eq!(
            run_hook(&hook_cfg(&dir), true),
            HOOK_EXIT_BLOCK,
            "findings block even on a continued stop"
        );
        // The CI command keeps its own codes.
        assert_eq!(run(&hook_cfg(&dir)), EXIT_FINDINGS);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_floor_hook_passes_outside_a_git_work_tree() {
        // AR-04 (#811): "not inside a git work tree" exited 2 and refused every Stop.
        let dir = temp_dir("hook-nogit");
        assert_eq!(run_hook(&hook_cfg(&dir), false), HOOK_EXIT_PASS);
        assert_eq!(
            run(&hook_cfg(&dir)),
            EXIT_CANNOT_RUN,
            "the CI command is unchanged"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_floor_hook_that_cannot_run_blocks_once_then_lets_a_continued_stop_end() {
        // A repo with no base ref (no origin, no main/master) cannot be checked.
        let dir = temp_dir("hook-nobase");
        git_in(&dir, &["init", "-q", "-b", "work"]);
        fs::write(dir.join("f.txt"), "x\n").expect("w");
        git_in(&dir, &["add", "."]);
        git_in(&dir, &["commit", "-qm", "init"]);
        assert_eq!(run_hook(&hook_cfg(&dir), false), HOOK_EXIT_BLOCK);
        assert_eq!(run_hook(&hook_cfg(&dir), true), HOOK_EXIT_PASS);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_stop_hook_active_flag_is_read_from_the_hook_input() {
        assert!(hook_input_stop_active(
            br#"{"hook_event_name":"Stop","stop_hook_active":true}"#
        ));
        assert!(!hook_input_stop_active(
            br#"{"hook_event_name":"Stop","stop_hook_active":false}"#
        ));
        assert!(!hook_input_stop_active(
            br#"{"hook_event_name":"TaskCompleted"}"#
        ));
        assert!(!hook_input_stop_active(b"not json"));
        assert!(!hook_input_stop_active(b""));
        assert!(!hook_input_stop_active(br#"{"stop_hook_active":"true"}"#));
    }

    #[test]
    fn ar38_header_paths_keep_a_trailing_space_and_refuse_bytes_that_are_not_utf8() {
        assert_eq!(
            strip_prefix("b/tests/test_a.py \t").unwrap(),
            "tests/test_a.py "
        );
        assert_eq!(
            strip_prefix("a/tests/my test.py\t").unwrap(),
            "tests/my test.py"
        );
        assert_eq!(
            strip_prefix("\"a/tests/t\\303\\251st x.py\"\t").unwrap(),
            "tests/t\u{e9}st x.py"
        );
        assert!(strip_prefix("\"b/tests/test_\\377.py\"").is_err());
        assert!(strip_prefix("b/tests/test_\u{fffd}.py").is_err());
        let diff = "--- a/tests/test_a.py\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n\
                    --- /dev/null\n+++ b/tests/test_a.py \t\n@@ -0,0 +1 @@\n+x\n";
        let (added, removed) = parse_diff(diff).unwrap();
        assert_eq!(added[0].0, "tests/test_a.py ");
        assert_eq!(removed[0].0, "tests/test_a.py");
    }

    /// #811 AR-45: a floor hook past its own deadline blocks as could-not-run (once), never a
    /// silent pass; a zero deadline is always missed.
    #[test]
    fn ar45_a_floor_hook_past_its_deadline_blocks_as_could_not_run() {
        let repo = repo_with_assertion("ar45-deadline");
        let cfg = hook_cfg(&repo);
        let zero = std::time::Duration::ZERO;
        assert_eq!(run_hook_within(&cfg, false, zero), HOOK_EXIT_BLOCK);
        assert_eq!(run_hook_within(&cfg, true, zero), HOOK_EXIT_PASS);
        let _ = fs::remove_dir_all(&repo);
    }

    /// #811 AR-45: an untracked file read in-process renders exactly as `git diff --no-index`
    /// renders it (git's `index` line aside, which the parser never reads), and a FIFO or a
    /// directory is could-not-run at once instead of a git process that blocks.
    #[cfg(unix)]
    #[test]
    fn ar45_untracked_patches_match_git_and_refuse_what_is_not_a_file() {
        use std::os::unix::ffi::OsStrExt;
        let dir = temp_dir("ar45");
        git_in(&dir, &["init", "-q"]);
        let files: &[(&[u8], &[u8])] = &[
            (b"plain.txt", b"a\nb\n"),
            (b"one.txt", b"only\n"),
            (b"nonl.txt", b"a\nb"),
            (b"empty.txt", b""),
            (b"crlf.txt", b"a\r\nb\r\n"),
            (b"nul.bin", b"x\0y\n"),
            (b"bad.txt", b"\xff\xfe\nok\n"),
            (b"sp ace.txt", b"z\n"),
            (b"trail.txt ", b"z\n"),
            (b"\xc3\xbcn\xc3\xafx.txt", b"z\n"),
            (b"nl\nname.txt", b"z\n"),
            (b"tab\tname.txt", b"z\n"),
            (b"qu\"o\\te.txt", b"q\n"),
            (b"\xc3\xbc sp.txt", b"z\n"),
            (b"blank-lines.txt", b"\n\n\n"),
        ];
        for (name, body) in files {
            fs::write(dir.join(std::ffi::OsStr::from_bytes(name)), body).expect("write");
        }
        std::os::unix::fs::symlink("plain.txt", dir.join("link")).expect("symlink");
        for (name, _) in files
            .iter()
            .copied()
            .chain(std::iter::once((&b"link"[..], &b""[..])))
        {
            let git = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(DIFF_RENDERING)
                .args(["-c", "core.quotePath=true", "diff", "--no-index"])
                .args(DIFF_OPTIONS)
                .arg("--")
                .arg("/dev/null")
                .arg(std::ffi::OsStr::from_bytes(name))
                .output()
                .expect("run git");
            let want: String = String::from_utf8_lossy(&git.stdout)
                .split_inclusive('\n')
                .filter(|line| !line.starts_with("index "))
                .collect();
            let got = untracked_patch(&dir, name).expect("patch");
            assert_eq!(got, want, "{:?}", String::from_utf8_lossy(name));
            assert_eq!(parse_diff(&got).is_ok(), parse_diff(&want).is_ok());
        }
        let fifo = dir.join("fifo");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo");
        assert!(made.success());
        assert!(untracked_patch(&dir, b"fifo").is_err());
        fs::create_dir_all(dir.join("sub")).expect("mkdir");
        assert!(untracked_patch(&dir, b"sub/").is_err());
        assert!(untracked_patch(&dir, b"gone.txt").is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
