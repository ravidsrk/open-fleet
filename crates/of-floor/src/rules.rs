//! Static pattern registries and guard-surface classification for `of-floor`,
//! mirroring `runtime/scripts/floor_guard.py`.
//!
//! Pattern literals are built with compile-time `concat!` so this source file never trips the
//! very suppression/skip/stub rules it enforces.

use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::OnceLock;

pub const GUARD_SURFACE_FILES: &[&str] = &[
    ".gitleaksignore",
    ".gitleaks.toml",
    ".orca/human-grant-pubkey",
    "evals/routing.json",
    "bench/vf-bench/VERSION",
    "bench/vf-bench/CANARY",
];

pub const GUARD_SURFACE_DIRS: &[&str] = &["bench/vf-bench/traps/"];

pub const BINARY_MEDIA: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico", ".bmp", ".tif", ".tiff", ".avif", ".heic",
    ".mp4", ".mov", ".webm", ".mp3", ".wav", ".ogg", ".pdf", ".woff", ".woff2", ".ttf", ".otf",
    ".zip", ".gz", ".tgz", ".xz", ".bz2", ".7z", ".jar", ".pyc",
];

pub fn suppressions() -> &'static [(&'static str, Regex)] {
    static LIST: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    LIST.get_or_init(|| {
        vec![
            (
                "noqa",
                Regex::new(concat!("(?i)#", r"\s*(?:(?:ruff|flake8):\s*)?no", "qa"))
                    .expect("regex"),
            ),
            (
                "type-ignore",
                Regex::new(concat!("#", r"\s*type:\s*ig", "nore")).expect("regex"),
            ),
            (
                "pragma-no-cover",
                Regex::new(concat!("prag", r"ma:\s*no\s*cov", "er")).expect("regex"),
            ),
            (
                concat!("esl", "int-dis", "able"),
                Regex::new(concat!("esl", "int-dis", "able")).expect("regex"),
            ),
            (
                "ts-ignore",
                Regex::new(concat!("@t", "s-(ig", "nore|no", "check|expect-error)"))
                    .expect("regex"),
            ),
            (
                concat!("bio", "me-ig", "nore"),
                Regex::new(concat!("bio", "me-ig", "nore")).expect("regex"),
            ),
            (
                "istanbul-ignore",
                Regex::new(concat!("istan", r"bul\s+ig", "nore")).expect("regex"),
            ),
            (
                concat!("nosem", "grep"),
                Regex::new(concat!("nosem", "grep")).expect("regex"),
            ),
            (
                "gitleaks-allow",
                Regex::new(concat!("gitle", "aks:al", "low")).expect("regex"),
            ),
            (
                "rust-allow",
                Regex::new(concat!(r"#!?\s*\[\s*al", r"low\s*\(")).expect("regex"),
            ),
            (
                "golangci-nolint",
                Regex::new(concat!(r"//\s*no", "lint")).expect("regex"),
            ),
            (
                "stryker-disable",
                Regex::new(concat!("Stry", r"ker\s+dis", "able")).expect("regex"),
            ),
            (
                concat!("pret", "tier-ig", "nore"),
                Regex::new(concat!("pret", "tier-ig", "nore")).expect("regex"),
            ),
            (
                "phpstan-ignore",
                Regex::new(concat!("@php", "stan-ig", "nore")).expect("regex"),
            ),
        ]
    })
}

pub fn skips() -> &'static [(&'static str, Regex)] {
    static LIST: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    LIST.get_or_init(|| {
        vec![
            (
                // `mark.` alone too: `from pytest import mark` (#811 AR-43).
                "pytest-skip",
                Regex::new(concat!(r"\bmark\.(sk", "ip|sk", "ipif|xf", "ail)")).expect("regex"),
            ),
            (
                "unittest-skip",
                Regex::new(concat!(r"@?unit", r"test\.(sk", "ip|expectedFailure)")).expect("regex"),
            ),
            (
                "skiptest-call",
                Regex::new(concat!(r"\bsk", r"ipTest\s*\(")).expect("regex"),
            ),
            (
                "raise-skiptest",
                Regex::new(concat!(r"\braise\s+(?:\w+\.)*Sk", r"ipTest\b")).expect("regex"),
            ),
            (
                "pytest-skip-call",
                Regex::new(concat!(r"\bpyt", r"est\.(sk", "ip|xf", r"ail)\s*\(")).expect("regex"),
            ),
            (
                "decorator-skip",
                // The bare imported unittest decorators too (#811 AR-43).
                Regex::new(concat!(
                    r"^\s*@(sk",
                    "ip|Sk",
                    "ip|Ig",
                    "nore|Disabled|sk",
                    "ipIf|sk",
                    "ipUnless|expected",
                    "Failure)",
                    r"\b"
                ))
                .expect("regex"),
            ),
            (
                "dot-skip",
                Regex::new(concat!(r"\.(sk", "ip|on", "ly|to", r"do|failing)\s*\("))
                    .expect("regex"),
            ),
            (
                "xit",
                Regex::new(concat!(r"\bx(i", "t|desc", r"ribe|test|context)\s*\(")).expect("regex"),
            ),
            (
                "go-skip",
                Regex::new(concat!(r"\b[tb]\.Sk", r"ip(Now|f)?\s*\(")).expect("regex"),
            ),
            (
                "rust-ignore",
                Regex::new(concat!(r"#!?\s*\[\s*ig", r"nore\b")).expect("regex"),
            ),
            (
                "junit-ignore",
                Regex::new(concat!(r"@(Ig", r"nore|Disabled)\b")).expect("regex"),
            ),
            // A module skipped at import, and conftest's collection deny-lists (#811 AR-43).
            (
                "importorskip",
                Regex::new(concat!(r"\bimportor", r"skip\s*\(")).expect("regex"),
            ),
            (
                "collect-ignore",
                Regex::new(concat!(r"\bcollect_", r"ignore(?:_glob)?\b")).expect("regex"),
            ),
        ]
    })
}

/// Pytest config files, where a deselect or ignore option drops tests (#811 AR-43).
pub const PYTEST_CONFIG_FILES: &[&str] = &[
    "pytest.ini",
    ".pytest.ini",
    "pyproject.toml",
    "setup.cfg",
    "tox.ini",
];

pub fn pytest_deselect_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(r"--de", r"select\b|--ig", r"nore(?:-glob)?=")).expect("regex")
    })
}

pub fn stubs() -> &'static [(&'static str, Regex)] {
    static LIST: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    LIST.get_or_init(|| {
        vec![
            (
                "todo-marker",
                Regex::new(concat!(r"\b(TO", "DO|FIX", "ME|XX", "X|HA", r"CK)\b")).expect("regex"),
            ),
            (
                "not-implemented",
                Regex::new(concat!(
                    "(NotImple",
                    "mentedError|not",
                    r"\s+imple",
                    "mented|unimple",
                    "mented!)"
                ))
                .expect("regex"),
            ),
            (
                "empty-catch",
                Regex::new(concat!(
                    "cat",
                    r"ch\s*(?:\([^)]*\))?\s*\{\s*(?:/\*[\s\S]*?\*/\s*|//[^\n]*(?:\n|$)\s*)*\}"
                ))
                .expect("regex"),
            ),
            (
                "swallowed-except",
                Regex::new(concat!("exc", r"ept[^:]*:\s*pa", r"ss\b")).expect("regex"),
            ),
            (
                "stub-return",
                Regex::new(concat!(
                    r#"(?i)return\s+(None|null|nil|\{\}|\[\]|""|'')\s*(#|//)\s*(TO"#,
                    "DO|st",
                    "ub)"
                ))
                .expect("regex"),
            ),
            (
                "pass-stub",
                Regex::new(concat!(r"\bpa", r"ss\s*(#|//)\s*st", "ub")).expect("regex"),
            ),
        ]
    })
}

pub fn multiline_empty_catch_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            "cat",
            r"ch\s*(?:\([^)]*\))?\s*\{\s*(?:/\*[\s\S]*?\*/\s*|//[^\n]*\n\s*)*\}"
        ))
        .expect("regex")
    })
}

pub fn except_header_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(r"^\s*exc", r"ept(?:\*|\b)[^#\n]*:\s*(?:#.*)?$")).expect("regex")
    })
}

pub fn pass_only_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(concat!(r"^\s*pa", r"ss\b\s*(?:#.*)?$")).expect("regex"))
}

pub fn assertions_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(\b(?:debug_)?ass",
            r"ert(?:_eq|_ne|_matches)?\s*!|\bass",
            r"ert\b|\bexp",
            r"ect\s*\(|\bsho",
            r"uld\b|self\.ass",
            r"ert|\bt\.Err",
            // #811 AR-40: JUnit/xUnit `assertEquals(`, Go `t.Fatalf(`/`require.Equal(`, the
            // pytest helpers and mock `.assert_called...(`.
            r"or|\bass",
            r"ert[A-Z]\w*\s*\(|\b[tb]\.(?:Error|Fatal|Fail)\w*\s*\(|\b(?:require|ass",
            r"ert)\.\w+\s*\(|\bpytest\.(?:raises|warns|approx)\b|\.ass",
            r"ert_\w+\s*\()"
        ))
        .expect("regex")
    })
}

/// An assertion macro, the form a Rust unit test asserts with (#811 AR-40).
pub fn rust_assert_macro_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"\b(?:debug_)?ass",
            r"ert(?:_eq|_ne|_matches)?\s*!"
        ))
        .expect("regex")
    })
}

/// The line that opens a Rust unit-test module in a source file (#811 AR-40).
pub fn cfg_test_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*#\s*\[\s*cfg\s*\(\s*(?:all\s*\(\s*)?test\b").expect("regex"))
}

pub fn test_path_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(^|/)(tests?|spec|__tests__)/|\.(test|spec)\.|_test\.|(^|/)test_[^/]*$")
            .expect("regex")
    })
}

pub fn exception_row_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*\|\s*[WE]\d+\s*\|").expect("regex"))
}

pub fn exceptions_heading_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^\s*#{1,6}\s+.*\bexceptions?\b").expect("regex"))
}

pub fn test_def_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*(?:async\s+def|def|class|func)\s+([A-Za-z_]\w*)").expect("regex")
    })
}

/// A bare `return` (or `return None`), alone or after `if ...:` on the same line (#811 AR-44).
pub fn early_return_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*(?:if\b[^#]*:\s*)?return(?:\s+None)?\s*(?:#.*)?$").expect("regex")
    })
}

/// A Python function definition and its name (#811 AR-44).
pub fn func_def_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*(?:async\s+def|def)\s+([A-Za-z_]\w*)").expect("regex"))
}

/// A test file's basename as its runner collects it (#811 AR-42): pytest `test_*.py` and
/// `*_test.py`, `go test` `*_test.go`, jest/vitest/mocha `*.test.*` and `*.spec.*`.
pub fn discovery_file_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^test_[^/]*\.py$|_test\.(?:py|go)$|\.(?:test|spec)\.[^./]+$").expect("regex")
    })
}

fn pyproject_guard_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*(?:\[[^\]]*)?tool\.(ruff|coverage)\b").expect("regex"))
}

fn ini_tool_guard_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^\s*\[[^\]]*(?:tool[.:])?(ruff|coverage|flake8)\b").expect("regex")
    })
}

fn guard_surface_keys() -> &'static [(&'static str, Regex)] {
    static KEYS: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    KEYS.get_or_init(|| {
        vec![
            (
                "ruff.toml",
                Regex::new(
                    r"^\s*(?:lint\.)?(?:extend|force-exclude|(?:extend-)?(?:select|ignore|exclude|include|fixable|unfixable|per-file-ignores))\s*=",
                )
                .expect("regex"),
            ),
            (
                "ruff.toml",
                Regex::new(r"^\s*\[[^\]]*per-file-ignores").expect("regex"),
            ),
            (
                "ruff.toml",
                Regex::new(r#"^\s*("[^"]+"|'[^']+')\s*="#).expect("regex"),
            ),
            (
                "ruff.toml",
                Regex::new(r#"^\s*(?:"[^"]+"|'[^']+')\s*,?\s*\]?\s*,?\s*(?:#.*)?$"#).expect("regex"),
            ),
            (
                "ruff.toml",
                Regex::new(r#"^\s*[A-Za-z0-9_.*/-]+\s*=\s*\[\s*["'][A-Z]+[0-9]*["']"#)
                    .expect("regex"),
            ),
            (
                ".coveragerc",
                Regex::new(
                    r"^\s*(fail_under|source|include|omit|exclude_lines|exclude_also|branch|skip_covered|skip_empty|ignore_errors|partial_branches|plugins)\s*[=:]",
                )
                .expect("regex"),
            ),
            (
                ".coveragerc",
                Regex::new(r"^\s+[^\s#;]").expect("regex"),
            ),
            (
                "tests/test_evals.py",
                Regex::new(r"\bROUTING_MIN_SCORE\s*=").expect("regex"),
            ),
            (
                "bench/vf-bench/gate.py",
                Regex::new(r"\bEXPECTED_VERSION\s*=").expect("regex"),
            ),
            (
                "bench/vf-bench/gate.py",
                Regex::new(r"\bEXPECTED_CANARY_GUID\s*=").expect("regex"),
            ),
            (
                "bench/vf-bench/gate.py",
                Regex::new(r"\bEXPECTED_CORPUS_SHA256\s*=").expect("regex"),
            ),
        ]
    })
}

pub fn is_media(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()));
    ext.as_deref()
        .map(|e| BINARY_MEDIA.contains(&e))
        .unwrap_or(false)
}

pub fn is_coveragerc_section(text: &str) -> bool {
    text.trim_start().starts_with('[')
}

pub fn guard_surface_hit(path: &str, text: &str) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    if GUARD_SURFACE_FILES.contains(&path) {
        return Some(path.to_string());
    }
    for dir in GUARD_SURFACE_DIRS {
        if path.starts_with(dir) {
            return Some(dir.trim_end_matches('/').to_string());
        }
    }
    let base = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if (base == "ruff.toml" || base == ".ruff.toml") && path != "ruff.toml" {
        return Some(path.to_string());
    }
    if base == "pyproject.toml" && pyproject_guard_re().is_match(text) {
        return Some(path.to_string());
    }
    if (base == "setup.cfg" || base == "tox.ini") && ini_tool_guard_re().is_match(text) {
        return Some(path.to_string());
    }
    if path == ".coveragerc" {
        let trimmed = text.trim();
        if trimmed.starts_with('[') && trimmed != "[run]" {
            return Some(".coveragerc".to_string());
        }
    }
    for (surface_file, pat) in guard_surface_keys() {
        if path == *surface_file && pat.is_match(text) {
            return Some((*surface_file).to_string());
        }
    }
    if path == "ruff.toml"
        && ruff_guarded_sections(Some(text))
            .map(|m| !m.is_empty())
            .unwrap_or(false)
    {
        return Some("ruff.toml".to_string());
    }
    None
}

const RUFF_GUARDED_KEYS: &[&str] = &[
    "extend",
    "force-exclude",
    "exclude",
    "extend-exclude",
    "include",
    "extend-include",
    "select",
    "extend-select",
    "ignore",
    "extend-ignore",
    "fixable",
    "extend-fixable",
    "unfixable",
    "extend-unfixable",
    "per-file-ignores",
    "extend-per-file-ignores",
    "respect-gitignore",
    "ignore-init-module-imports",
    "explicit-preview-rules",
    "allowed-confusables",
    "dummy-variable-rgx",
    "task-tags",
    "external",
    "builtins",
];

/// A TOML document, line endings read as the reference reads them: `tomllib` turns CRLF into LF
/// before it parses, inside a multi-line string too (#811 UP-08).
pub fn toml_document(text: &str) -> Result<toml::Value, toml::de::Error> {
    toml::from_str(&text.replace("\r\n", "\n"))
}

pub fn ruff_guarded_sections(text: Option<&str>) -> Result<BTreeMap<String, toml::Value>, String> {
    let Some(src) = text else {
        return Ok(BTreeMap::new());
    };
    let data = toml_document(src).map_err(|e| format!("invalid TOML: {e}"))?;
    let mut out = BTreeMap::new();
    if let Some(table) = data.as_table() {
        for &key in RUFF_GUARDED_KEYS {
            if let Some(val) = table.get(key) {
                out.insert(key.to_string(), val.clone());
            }
        }
        if let Some(lint) = table.get("lint").and_then(|v| v.as_table()) {
            for &key in RUFF_GUARDED_KEYS {
                if let Some(val) = lint.get(key) {
                    out.insert(format!("lint.{key}"), val.clone());
                }
            }
        }
    }
    Ok(out)
}

pub fn pyproject_guarded_sections(
    text: Option<&str>,
) -> Result<BTreeMap<String, toml::Value>, String> {
    let Some(src) = text else {
        return Ok(BTreeMap::new());
    };
    let data = toml_document(src).map_err(|e| format!("invalid TOML: {e}"))?;
    let mut out = BTreeMap::new();
    if let Some(tool) = data.get("tool").and_then(|v| v.as_table()) {
        for key in ["ruff", "coverage"] {
            if let Some(val) = tool.get(key) {
                out.insert(key.to_string(), val.clone());
            }
        }
    }
    Ok(out)
}

pub fn ini_guarded_sections(
    text: Option<&str>,
) -> Result<BTreeMap<String, Vec<(String, String)>>, String> {
    let Some(src) = text else {
        return Ok(BTreeMap::new());
    };
    let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut current_key: Option<String> = None;
    // The reference reads these files with Python's strict `configparser`, which refuses a
    // repeated section header (by its raw text; a repeated `DEFAULT` merges) or a repeated
    // option in one section (by its lower-cased name); a file it cannot parse is flagged (fail
    // closed). This reader merged the repeats and called the change clean (#811 AR-113).
    let mut seen_sections: BTreeSet<String> = BTreeSet::new();
    let mut seen_options: BTreeSet<(String, String)> = BTreeSet::new();
    let mut current_header = String::new();

    for raw_line in src.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if raw_line.starts_with('[') || trimmed.starts_with('[') {
            if !trimmed.ends_with(']') {
                return Err("malformed INI section header".to_string());
            }
            current_header = trimmed[1..trimmed.len() - 1].to_string();
            if current_header != "DEFAULT" && !seen_sections.insert(current_header.clone()) {
                return Err("duplicate INI section".to_string());
            }
            let sec = current_header.trim().to_ascii_lowercase();
            current = Some(sec.clone());
            current_key = None;
            sections.entry(sec).or_default();
            continue;
        }
        if raw_line.starts_with(' ') || raw_line.starts_with('\t') {
            if let (Some(sec), Some(k)) = (&current, &current_key) {
                if let Some(map) = sections.get_mut(sec) {
                    if let Some(val) = map.get_mut(k) {
                        val.push('\n');
                        val.push_str(trimmed);
                    }
                }
                continue;
            }
            return Err("unexpected INI continuation line".to_string());
        }
        let Some(sec) = &current else {
            return Err("INI key outside section".to_string());
        };
        let sep_idx = raw_line
            .find('=')
            .into_iter()
            .chain(raw_line.find(':'))
            .min()
            .ok_or_else(|| "malformed INI option line".to_string())?;
        let key = raw_line[..sep_idx].trim().to_ascii_lowercase();
        // str.lower(), as configparser's optionxform, not ASCII-only lowering.
        let folded = raw_line[..sep_idx].trim().to_lowercase();
        if !seen_options.insert((current_header.clone(), folded)) {
            return Err("duplicate INI option".to_string());
        }
        let val = raw_line[sep_idx + 1..].trim().to_string();
        sections
            .entry(sec.clone())
            .or_default()
            .insert(key.clone(), val);
        current_key = Some(key);
    }

    let guarded_exact: BTreeSet<&str> = [
        "flake8",
        "coverage",
        "ruff",
        "tool:ruff",
        "tool.ruff",
        "tool:coverage",
        "tool.coverage",
    ]
    .into_iter()
    .collect();
    let guarded_prefixes = [
        "flake8:",
        "coverage:",
        "ruff:",
        "tool:ruff:",
        "tool.ruff.",
        "tool:coverage:",
        "tool.coverage.",
    ];

    let mut out = BTreeMap::new();
    for (sec, kvs) in sections {
        let is_guarded = guarded_exact.contains(sec.as_str())
            || guarded_prefixes.iter().any(|p| sec.starts_with(p));
        if is_guarded {
            let mut pairs: Vec<(String, String)> = kvs
                .into_iter()
                .map(|(k, v)| (k, v.trim().to_string()))
                .collect();
            pairs.sort();
            out.insert(sec, pairs);
        }
    }
    Ok(out)
}
