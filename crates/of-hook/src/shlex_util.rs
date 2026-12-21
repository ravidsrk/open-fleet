//! POSIX shell lexing, glob matching, path/home helpers, command wrapper peeling,
//! and diff/patch target extraction ported faithfully from `runtime/scripts/deny-hook.sh`.

use crate::types::{QCR, QNL};
use regex::Regex;
use std::sync::OnceLock;

const SQ: char = '\'';
const DQ: char = '"';

pub(crate) const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "mksh", "ash", "yash", "posh", "hush",
];

pub(crate) const AWKS: &[&str] = &["awk", "gawk", "mawk", "nawk"];

const BUSYBOX_EXTRA_APPLETS: &[&str] = &[
    "sed", "tar", "unzip", "cpio", "rm", "rmdir", "cp", "mv", "dd", "tee", "wget", "vi", "ln",
    "install", "chmod", "chown", "chgrp", "env", "xargs", "timeout", "nohup", "nice", "chroot",
    "setsid", "truncate", "shred", "unlink", "sort", "patch", "find", "cat", "head", "tail", "tac",
    "uniq",
];

const SEND_VERBS: &[&str] = &[
    "create",
    "merge",
    "comment",
    "review",
    "close",
    "reopen",
    "edit",
    "delete",
    "upload",
    "ready",
    "pin",
    "unpin",
    "lock",
    "unlock",
    "transfer",
    "revert",
    "update-branch",
    "develop",
    "delete-asset",
];

const GH_OPERAND_FLAGS: &[&str] = &["-R", "--repo", "--hostname"];

const GH_API_VAL_LONG: &[&str] = &[
    "--header",
    "--jq",
    "--template",
    "--preview",
    "--cache",
    "--hostname",
    "--repo",
];
const GH_API_VAL_SHORT: &str = "HqtpR";

const WRAPPERS: &[&str] = &["command", "builtin"];
const ENV_OPERAND_FLAGS: &[&str] = &["-u", "--unset", "-a", "--argv0", "-C", "--chdir"];
const NICE_OPERAND_FLAGS: &[&str] = &["-n", "--adjustment"];
const TIME_OPERAND_FLAGS: &[&str] = &["-o", "--output", "-f", "--format"];
const NOHUP_OPERAND_FLAGS: &[&str] = &[];
const SUDO_SHORT_OPERAND_CHARS: &str = "uUghpCDTRrt";
const SUDO_LONG_OPERAND_FLAGS: &[&str] = &[
    "--user",
    "--other-user",
    "--group",
    "--host",
    "--prompt",
    "--close-from",
    "--chdir",
    "--command-timeout",
    "--chroot",
    "--role",
    "--type",
];

const RECEIPT_LAUNCHERS: &[&str] = &["timeout", "stdbuf", "ionice", "chrt", "taskset", "doas"];
const KEYWORDS: &[&str] = &["if", "then", "elif", "else", "do", "while", "until"];

const GIT_GLOBAL_ARG: &[&str] = &[
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--config-env",
    "--super-prefix",
    "--attr-source",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PeelMode {
    Basic,
    Extended,
    Receipt,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum RedirFd {
    Num(String),
    Amp,
    Var(String),
}

impl RedirFd {
    pub(crate) fn from_digits(digits: &str) -> Self {
        let trimmed = digits.trim_start_matches('0');
        Self::Num(if trimmed.is_empty() {
            "0".to_string()
        } else {
            trimmed.to_string()
        })
    }

    pub(crate) fn is_zero(&self) -> bool {
        matches!(self, Self::Num(s) if s == "0")
    }

    pub(crate) fn is_stdout_or_amp(&self) -> bool {
        matches!(self, Self::Amp) || matches!(self, Self::Num(s) if s == "1")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ShellToken {
    Redirect {
        op: String,
        fd: RedirFd,
        raw: String,
    },
    Word {
        val: String,
        raw: String,
    },
}

#[inline]
pub(crate) fn is_blank(ch: char) -> bool {
    ch == ' ' || ch == '\t'
}

#[inline]
fn py_isspace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\x1c'..='\x1f')
}

#[inline]
fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

#[inline]
pub(crate) fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_') && chars.all(is_ident_char)
}

#[inline]
pub(crate) fn is_env_assign(w: &str) -> bool {
    match w.find('=') {
        Some(idx) => is_ident(&w[..idx]),
        None => false,
    }
}

#[inline]
pub(crate) fn basename(s: &str) -> &str {
    s.rsplit('/').next().unwrap_or(s)
}

pub(crate) fn is_wrapper_word(head: &str) -> bool {
    WRAPPERS.contains(&head)
}

pub(crate) fn is_receipt_launcher(head: &str) -> bool {
    RECEIPT_LAUNCHERS.contains(&head)
}

pub(crate) fn is_keyword(head: &str) -> bool {
    KEYWORDS.contains(&head)
}

pub(crate) fn wrapper_operands(head: &str) -> Option<&'static [&'static str]> {
    match head {
        "env" => Some(ENV_OPERAND_FLAGS),
        "nice" => Some(NICE_OPERAND_FLAGS),
        "time" => Some(TIME_OPERAND_FLAGS),
        "nohup" => Some(NOHUP_OPERAND_FLAGS),
        _ => None,
    }
}

pub(crate) fn launcher_spec(head: &str) -> Option<(&'static str, &'static [&'static str], usize)> {
    match head {
        "timeout" => Some(("sk", &["--signal", "--kill-after"], 1)),
        "stdbuf" => Some(("ioe", &["--input", "--output", "--error"], 0)),
        "ionice" => Some((
            "cnpPu",
            &["--class", "--classdata", "--pid", "--pgid", "--uid"],
            0,
        )),
        "chrt" => Some((
            "TPD",
            &["--sched-runtime", "--sched-period", "--sched-deadline"],
            1,
        )),
        "taskset" => Some(("", &[], 1)),
        "doas" => Some(("auC", &[], 0)),
        "setsid" => Some(("", &[], 0)),
        "exec" => Some(("a", &[], 0)),
        "xargs" => Some((
            "adEILnPsJRS",
            &[
                "--arg-file",
                "--delimiter",
                "--eof",
                "--max-args",
                "--max-lines",
                "--max-procs",
                "--max-chars",
                "--process-slot-var",
            ],
            0,
        )),
        "chroot" => Some(("", &["--userspec", "--groups"], 1)),
        "unshare" => Some((
            "SGRw",
            &[
                "--setuid",
                "--setgid",
                "--root",
                "--wd",
                "--propagation",
                "--setgroups",
                "--map-user",
                "--map-group",
                "--map-users",
                "--map-groups",
            ],
            0,
        )),
        "prlimit" => Some(("p", &["--pid", "--output", "--sort"], 0)),
        "linux32" | "linux64" | "i386" | "x86_64" | "uname26" | "eatmydata" | "unbuffer"
        | "dumb-init" | "ifne" | "chronic" => Some(("", &[], 0)),
        "gosu" | "su-exec" => Some(("", &[], 1)),
        "tini" => Some(("el", &[], 0)),
        "setpriv" => Some((
            "",
            &[
                "--reuid",
                "--regid",
                "--groups",
                "--inh-caps",
                "--ambient-caps",
                "--bounding-set",
                "--securebits",
                "--apparmor-profile",
                "--selinux-label",
            ],
            0,
        )),
        "rlwrap" => Some((
            "aAbcCDfFgGhHiklLmMnoOpPqQrRsStvwWy",
            &[
                "--command-name",
                "--file",
                "--history-filename",
                "--prompt-colour",
                "--substitute-prompt",
            ],
            0,
        )),
        "ssh-agent" => Some(("aEOPt", &[], 0)),
        "dbus-run-session" => Some(("", &["--config-file", "--dbus-daemon"], 0)),
        "fakeroot" => Some(("lsbi", &[], 0)),
        "fakechroot" => Some(("lsebc", &[], 0)),
        "nsenter" => Some((
            "tmupinUCrwdSGa",
            &[
                "--target", "--mount", "--uts", "--ipc", "--net", "--pid", "--user", "--cgroup",
                "--root", "--wd", "--wdns", "--setuid", "--setgid",
            ],
            0,
        )),
        "numactl" => Some((
            "mCNpi",
            &[
                "--membind",
                "--cpunodebind",
                "--physcpubind",
                "--interleave",
                "--preferred",
            ],
            0,
        )),
        "ltrace" => Some((
            "abcefgilnopsuwxST",
            &["--config", "--debug", "--output", "--attach", "--library"],
            0,
        )),
        "strace" => Some((
            "eopsuEabIOPSXU",
            &[
                "--output",
                "--attach",
                "--string-limit",
                "--user",
                "--env",
                "--columns",
                "--trace-path",
                "--summary-sort-by",
                "--signal",
                "--status",
                "--trace",
                "--abbrev",
                "--verbose",
                "--raw",
                "--read",
                "--write",
                "--inject",
                "--fault",
                "--quiet",
                "--decode-fds",
            ],
            0,
        )),
        _ => None,
    }
}

pub(crate) fn is_write_redirect_op(op: &str) -> bool {
    matches!(op, ">" | ">>" | ">|" | ">&" | "&>" | "&>>" | "<>")
}

fn is_busybox_applet(word: &str) -> bool {
    AWKS.contains(&word) || SHELLS.contains(&word) || BUSYBOX_EXTRA_APPLETS.contains(&word)
}

pub(crate) fn is_awk(head: &str) -> bool {
    if AWKS.contains(&head) || matches!(head, "goawk" | "original-awk") {
        return true;
    }
    head.ends_with("awk")
        && head[..head.len() - 3]
            .bytes()
            .all(|b| b.is_ascii_lowercase())
}

pub(crate) fn canon_interp(head: &str) -> &str {
    for (prefix, key) in [
        ("python", "python"),
        ("luajit", "luajit"),
        ("lua", "lua"),
        ("ruby", "ruby"),
        ("php", "php"),
        ("perl", "perl"),
        ("tclsh", "tclsh"),
        ("wish", "wish"),
        ("expect", "expect"),
        ("erb", "erb"),
        ("irb", "irb"),
        ("rake", "rake"),
        ("jshell", "jshell"),
    ] {
        if let Some(rest) = head.strip_prefix(prefix) {
            if rest.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                return key;
            }
        }
    }
    head
}

pub(crate) fn peel_shell(ws: &[String]) -> Vec<String> {
    if let Some(first) = ws.first() {
        let (head, rest) = peel_busybox(basename(first), &ws[1..]);
        if SHELLS.contains(&head.as_str()) && rest.len() + 1 < ws.len() {
            let mut out = Vec::with_capacity(1 + rest.len());
            out.push(head);
            out.extend(rest);
            return out;
        }
    }
    ws.to_vec()
}

pub(crate) fn operands(rest: &[String], opt_arg: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut end = false;
    while i < rest.len() {
        let w = &rest[i];
        if !end && w == "--" {
            end = true;
        } else if !end && w.starts_with('-') && w != "-" {
            if opt_arg.contains(&w.as_str()) {
                i += 1;
            }
        } else {
            out.push(w.clone());
        }
        i += 1;
    }
    out
}

/// Exact POSIX `shlex.split(s)` parity (`posix=True`, `comments=False`).
pub fn shlex_split(s: &str) -> Result<Vec<String>, String> {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut i = 0;
    let mut out = Vec::new();

    while i < n {
        // Skip shlex whitespace (' ', '\t', '\r', '\n').
        while i < n && matches!(chars[i], ' ' | '\t' | '\r' | '\n') {
            i += 1;
        }
        if i >= n {
            break;
        }

        let mut token = String::new();
        let mut state: Option<char> = None; // None = unquoted word, Some('\'') or Some('"')

        while i < n {
            let ch = chars[i];
            match state {
                None => {
                    if matches!(ch, ' ' | '\t' | '\r' | '\n') {
                        break;
                    } else if ch == SQ || ch == DQ {
                        state = Some(ch);
                        i += 1;
                    } else if ch == '\\' {
                        if i + 1 >= n {
                            return Err("No escaped character".to_string());
                        }
                        token.push(chars[i + 1]);
                        i += 2;
                    } else {
                        token.push(ch);
                        i += 1;
                    }
                }
                Some(SQ) => {
                    if ch == SQ {
                        state = None;
                    } else {
                        token.push(ch);
                    }
                    i += 1;
                }
                Some(DQ) => {
                    if ch == DQ {
                        state = None;
                        i += 1;
                    } else if ch == '\\' {
                        if i + 1 >= n {
                            return Err("No escaped character".to_string());
                        }
                        let nxt = chars[i + 1];
                        if nxt == DQ || nxt == '\\' {
                            token.push(nxt);
                        } else {
                            token.push('\\');
                            token.push(nxt);
                        }
                        i += 2;
                    } else {
                        token.push(ch);
                        i += 1;
                    }
                }
                Some(_) => {
                    token.push(ch);
                    i += 1;
                }
            }
        }

        if state.is_some() {
            return Err("No closing quotation".to_string());
        }
        out.push(token);
    }

    Ok(out)
}

/// Exact Python `shlex.quote(s)` parity.
pub fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    let all_safe = s.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-'
            )
    });
    if all_safe {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

/// Exact Python `shlex.join(words)` parity.
pub fn shlex_join(words: &[String]) -> String {
    words
        .iter()
        .map(|w| shlex_quote(w))
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone, Copy)]
enum PosixClass {
    Alpha,
    Alnum,
    Digit,
    Lower,
    Upper,
    Space,
    Blank,
    Punct,
    Xdigit,
    Graph,
    Print,
    Cntrl,
    Ascii,
    Word,
}

impl PosixClass {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "alpha" => Some(Self::Alpha),
            "alnum" => Some(Self::Alnum),
            "digit" => Some(Self::Digit),
            "lower" => Some(Self::Lower),
            "upper" => Some(Self::Upper),
            "space" => Some(Self::Space),
            "blank" => Some(Self::Blank),
            "punct" => Some(Self::Punct),
            "xdigit" => Some(Self::Xdigit),
            "graph" => Some(Self::Graph),
            "print" => Some(Self::Print),
            "cntrl" => Some(Self::Cntrl),
            "ascii" => Some(Self::Ascii),
            "word" => Some(Self::Word),
            _ => None,
        }
    }

    fn matches(self, ch: char) -> bool {
        match self {
            Self::Alpha => ch.is_ascii_alphabetic(),
            Self::Alnum => ch.is_ascii_alphanumeric(),
            Self::Digit => ch.is_ascii_digit(),
            Self::Lower => ch.is_ascii_lowercase(),
            Self::Upper => ch.is_ascii_uppercase(),
            Self::Space => matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c'),
            Self::Blank => matches!(ch, ' ' | '\t'),
            Self::Punct => ch.is_ascii_punctuation(),
            Self::Xdigit => ch.is_ascii_hexdigit(),
            Self::Graph => ch.is_ascii_graphic(),
            Self::Print => ch.is_ascii_graphic() || ch == ' ',
            Self::Cntrl => ch.is_ascii_control(),
            Self::Ascii => ch.is_ascii(),
            Self::Word => ch.is_ascii_alphanumeric() || ch == '_',
        }
    }
}

#[derive(Debug, Clone)]
enum GlobAtom {
    Literal(char),
    Any,
    Star,
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
        classes: Vec<PosixClass>,
    },
}

fn compile_fnmatch(pat: &str) -> Vec<GlobAtom> {
    let chars: Vec<char> = pat.chars().collect();
    let n = chars.len();
    let mut atoms = Vec::new();
    let mut i = 0;

    while i < n {
        match chars[i] {
            '*' => {
                if !matches!(atoms.last(), Some(GlobAtom::Star)) {
                    atoms.push(GlobAtom::Star);
                }
                i += 1;
            }
            '?' => {
                atoms.push(GlobAtom::Any);
                i += 1;
            }
            '[' => {
                let mut j = i + 1;
                let negated = if j < n && (chars[j] == '!' || chars[j] == '^') {
                    j += 1;
                    true
                } else {
                    false
                };
                let mut k = j;
                if k < n && chars[k] == ']' {
                    k += 1;
                }
                while k < n && chars[k] != ']' {
                    if chars[k] == '[' && k + 1 < n && chars[k + 1] == ':' {
                        let mut m = k + 2;
                        while m + 1 < n && !(chars[m] == ':' && chars[m + 1] == ']') {
                            m += 1;
                        }
                        if m + 1 < n {
                            k = m + 2;
                            continue;
                        }
                    }
                    k += 1;
                }
                if k >= n {
                    atoms.push(GlobAtom::Literal('['));
                    i += 1;
                } else {
                    let mut ranges = Vec::new();
                    let mut classes = Vec::new();
                    let mut p = j;
                    while p < k {
                        if chars[p] == '[' && p + 1 < k && chars[p + 1] == ':' {
                            let mut m = p + 2;
                            while m + 1 < k && !(chars[m] == ':' && chars[m + 1] == ']') {
                                m += 1;
                            }
                            if m + 1 < k {
                                let cname: String = chars[p + 2..m].iter().collect();
                                if let Some(pc) = PosixClass::from_name(&cname) {
                                    classes.push(pc);
                                    p = m + 2;
                                    continue;
                                }
                            }
                        }
                        if p + 2 < k && chars[p + 1] == '-' {
                            ranges.push((chars[p], chars[p + 2]));
                            p += 3;
                        } else {
                            ranges.push((chars[p], chars[p]));
                            p += 1;
                        }
                    }
                    atoms.push(GlobAtom::Class {
                        negated,
                        ranges,
                        classes,
                    });
                    i = k + 1;
                }
            }
            ch => {
                atoms.push(GlobAtom::Literal(ch));
                i += 1;
            }
        }
    }

    atoms
}

/// Bash/POSIX fnmatch (`*`, `?`, `[seq]`, `[!seq]`, `[^seq]`, `[[:class:]]`).
pub fn fnmatchcase(name: &str, pat: &str) -> bool {
    let atoms = compile_fnmatch(pat);
    let chars: Vec<char> = name.chars().collect();
    let m = chars.len();

    let mut dp = vec![false; m + 1];
    dp[0] = true;

    for atom in &atoms {
        let mut next = vec![false; m + 1];
        match atom {
            GlobAtom::Star => {
                let mut seen = false;
                for j in 0..=m {
                    if dp[j] {
                        seen = true;
                    }
                    next[j] = seen;
                }
            }
            GlobAtom::Any => {
                for j in 0..m {
                    if dp[j] {
                        next[j + 1] = true;
                    }
                }
            }
            GlobAtom::Literal(expected) => {
                for j in 0..m {
                    if dp[j] && chars[j] == *expected {
                        next[j + 1] = true;
                    }
                }
            }
            GlobAtom::Class {
                negated,
                ranges,
                classes,
            } => {
                for j in 0..m {
                    if dp[j] {
                        let ch = chars[j];
                        let in_set = ranges.iter().any(|&(lo, hi)| lo <= ch && ch <= hi)
                            || classes.iter().any(|c| c.matches(ch));
                        if in_set != *negated {
                            next[j + 1] = true;
                        }
                    }
                }
            }
        }
        dp = next;
    }

    dp[m]
}

/// Exact POSIX `os.path.normpath` parity.
pub(crate) fn posix_normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let initial_slashes = if path.starts_with('/') {
        if path.starts_with("//") && !path.starts_with("///") {
            2
        } else {
            1
        }
    } else {
        0
    };

    let mut comps: Vec<&str> = Vec::new();
    for comp in path.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp != ".."
            || (initial_slashes == 0 && comps.is_empty())
            || comps.last().copied() == Some("..")
        {
            comps.push(comp);
        } else if !comps.is_empty() {
            comps.pop();
        }
    }

    let mut out = String::new();
    for _ in 0..initial_slashes {
        out.push('/');
    }
    out.push_str(&comps.join("/"));
    if out.is_empty() {
        ".".to_string()
    } else {
        out
    }
}

#[cfg(unix)]
fn lookup_pw_dir_by_name(user: &str) -> Option<String> {
    use std::ffi::{CStr, CString};

    let c_user = CString::new(user).ok()?;
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buf = vec![0u8; 4096];
    let mut result: *mut libc::passwd = std::ptr::null_mut();

    loop {
        let rc = unsafe {
            libc::getpwnam_r(
                c_user.as_ptr(),
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::ERANGE && buf.len() < 1024 * 1024 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }
        let pw = unsafe { pwd.assume_init() };
        if pw.pw_dir.is_null() {
            return None;
        }
        let dir = unsafe { CStr::from_ptr(pw.pw_dir) };
        return Some(dir.to_string_lossy().into_owned());
    }
}

#[cfg(not(unix))]
fn lookup_pw_dir_by_name(_user: &str) -> Option<String> {
    None
}

#[cfg(unix)]
fn lookup_current_pw_dir() -> Option<String> {
    use std::ffi::CStr;

    let uid = unsafe { libc::getuid() };
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buf = vec![0u8; 4096];
    let mut result: *mut libc::passwd = std::ptr::null_mut();

    loop {
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::ERANGE && buf.len() < 1024 * 1024 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }
        let pw = unsafe { pwd.assume_init() };
        if pw.pw_dir.is_null() {
            return None;
        }
        let dir = unsafe { CStr::from_ptr(pw.pw_dir) };
        return Some(dir.to_string_lossy().into_owned());
    }
}

#[cfg(not(unix))]
fn lookup_current_pw_dir() -> Option<String> {
    None
}

pub(crate) fn expanduser(path: &str, home: &str) -> String {
    if !path.starts_with('~') {
        return path.to_string();
    }
    let slash_pos = path[1..].find('/').map(|idx| idx + 1).unwrap_or(path.len());
    let user = &path[1..slash_pos];
    let userhome = if user.is_empty() {
        if !home.is_empty() {
            home.to_string()
        } else {
            match lookup_current_pw_dir() {
                Some(dir) => dir,
                None => return path.to_string(),
            }
        }
    } else {
        match lookup_pw_dir_by_name(user) {
            Some(dir) => dir,
            None => return path.to_string(),
        }
    };
    let trimmed = userhome.trim_end_matches('/');
    let joined = format!("{trimmed}{}", &path[slash_pos..]);
    if joined.is_empty() {
        "/".to_string()
    } else {
        joined
    }
}

fn match_home_var_prefix(p: &str) -> Option<&str> {
    if let Some(rest) = p.strip_prefix("$HOME") {
        if rest.is_empty() || rest.starts_with('/') {
            return Some(rest);
        }
    }
    if let Some(rest) = p.strip_prefix("${HOME}") {
        if rest.is_empty() || rest.starts_with('/') {
            return Some(rest);
        }
    }
    None
}

/// Exact port of `_home_path` (`L4227–4239`): unconditional `~`, `~user`, `$HOME`, `${HOME}`.
pub fn home_path(p: &str, home: &str) -> String {
    if p.starts_with('~') {
        return expanduser(p, home);
    }
    if let Some(rest) = match_home_var_prefix(p) {
        let base = if !home.is_empty() {
            home.to_string()
        } else {
            expanduser("~", home)
        };
        return format!("{base}{rest}");
    }
    p.to_string()
}

/// Exact port of `_sh_home_path` (`L4242–4252`): quote-aware `~` / `$HOME` / `${HOME}` expansion.
pub fn sh_home_path(val: &str, rawslice: &str, home: &str) -> String {
    if val.starts_with('~') {
        return if rawslice.starts_with('~') {
            home_path(val, home)
        } else {
            val.to_string()
        };
    }
    if match_home_var_prefix(val).is_some() {
        let inner = rawslice.strip_prefix(DQ).unwrap_or(rawslice);
        return if inner.starts_with('$') {
            home_path(val, home)
        } else {
            val.to_string()
        };
    }
    val.to_string()
}

/// Exact port of `_unquote_c_path` (`L1727–1750`).
pub fn unquote_c_path(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2 && trimmed.starts_with(DQ) && trimmed.ends_with(DQ) {
        let inner: Vec<char> = trimmed[1..trimmed.len() - 1].chars().collect();
        let n = inner.len();
        let mut raw: Vec<u8> = Vec::with_capacity(n);
        let mut i = 0;
        while i < n {
            let ch = inner[i];
            if ch == '\\' && i + 1 < n {
                let nxt = inner[i + 1];
                let mapped = match nxt {
                    'a' => Some(7u8),
                    'b' => Some(8),
                    'f' => Some(12),
                    'n' => Some(10),
                    'r' => Some(13),
                    't' => Some(9),
                    'v' => Some(11),
                    '\\' => Some(92),
                    '"' => Some(34),
                    _ => None,
                };
                if let Some(b) = mapped {
                    raw.push(b);
                    i += 2;
                } else if ('0'..='7').contains(&nxt)
                    && i + 3 < n
                    && ('0'..='7').contains(&inner[i + 2])
                    && ('0'..='7').contains(&inner[i + 3])
                {
                    let oct = ((nxt as u32 - '0' as u32) << 6)
                        | ((inner[i + 2] as u32 - '0' as u32) << 3)
                        | (inner[i + 3] as u32 - '0' as u32);
                    raw.push((oct & 0xFF) as u8);
                    i += 4;
                } else {
                    let mut buf = [0u8; 4];
                    raw.extend_from_slice(nxt.encode_utf8(&mut buf).as_bytes());
                    i += 2;
                }
            } else {
                let mut buf = [0u8; 4];
                raw.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                i += 1;
            }
        }
        String::from_utf8_lossy(&raw).into_owned()
    } else {
        trimmed.to_string()
    }
}

fn split_patch_lines(blob: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = blob.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            out.push(&blob[start..i]);
            i += 1;
            start = i;
        } else if bytes[i] == b'\r' {
            out.push(&blob[start..i]);
            i += if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                2
            } else {
                1
            };
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        out.push(&blob[start..]);
    }
    out
}

/// Exact port of `patch_targets` (`L1753–1770`).
pub fn patch_targets(blob: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in split_patch_lines(blob) {
        let mut is_diff_hdr = false;
        let captured = if let Some(rest) = line
            .strip_prefix("*** Add File:")
            .or_else(|| line.strip_prefix("*** Update File:"))
            .or_else(|| line.strip_prefix("*** Delete File:"))
            .or_else(|| line.strip_prefix("*** Move to:"))
        {
            let trimmed = rest.trim_start();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        } else if let Some(rest) = line
            .strip_prefix("+++ ")
            .or_else(|| line.strip_prefix("--- "))
        {
            is_diff_hdr = true;
            let end = rest.find(['\t', '\r', '\n']).unwrap_or(rest.len());
            if end > 0 {
                Some(&rest[..end])
            } else {
                None
            }
        } else {
            None
        };

        if let Some(raw_cand) = captured {
            let mut cand = unquote_c_path(raw_cand);
            if is_diff_hdr {
                if let Some(stripped) = cand.strip_prefix("a/").or_else(|| cand.strip_prefix("b/"))
                {
                    cand = stripped.to_string();
                }
            }
            let cand = cand.trim();
            if !cand.is_empty() && cand != "/dev/null" {
                found.push(cand.to_string());
            }
        }
    }
    found
}

/// Exact port of `policy_word` (`L1270–1276`).
pub fn policy_word(w: &str) -> String {
    let word = w.replace(QNL, "\n").replace(QCR, "\r");
    if word.is_empty() {
        return "\\000".to_string();
    }
    let mut out = String::with_capacity(word.len());
    for ch in word.chars() {
        if py_isspace(ch) || ch == SQ || ch == DQ || ch == '\\' {
            out.push_str(&format!("\\{:03o}", ch as u32));
        } else {
            out.push(ch);
        }
    }
    out
}

fn norm_join(sep_chars: &str) -> String {
    let core: String = sep_chars.chars().filter(|&c| c != '\n').collect();
    if core.is_empty() {
        "start".to_string()
    } else if core == "|" || core == "|&" {
        "|".to_string()
    } else if core == ";" {
        ";".to_string()
    } else if core == "&&" {
        "&&".to_string()
    } else {
        "seq".to_string()
    }
}

/// Scan a balanced `${...}` parameter expansion starting at `dollar_i` (`chars[dollar_i] == '$'`,
/// `chars[dollar_i + 1] == '{'`), returning the exclusive end index right after the matching `}`.
pub(crate) fn balanced_param_brace_end_chars(chars: &[char], dollar_i: usize) -> Option<usize> {
    let n = chars.len();
    if dollar_i + 1 >= n || chars[dollar_i] != '$' || chars[dollar_i + 1] != '{' {
        return None;
    }
    let mut j = dollar_i + 2;
    let mut depth = 1usize;
    let mut quote: Option<char> = None;
    let mut ansi = false;
    while j < n {
        let c = chars[j];
        if let Some(q) = quote {
            if c == '\\' && (q == DQ || ansi) && j + 1 < n {
                j += 2;
                continue;
            }
            if c == q {
                quote = None;
                ansi = false;
            }
            j += 1;
            continue;
        }
        if c == '\\' && j + 1 < n {
            j += 2;
            continue;
        }
        if c == '$' && j + 1 < n && chars[j + 1] == SQ {
            quote = Some(SQ);
            ansi = true;
            j += 2;
            continue;
        }
        if c == SQ || c == DQ {
            quote = Some(c);
            ansi = false;
            j += 1;
            continue;
        }
        if c == '$' && j + 1 < n && chars[j + 1] == '{' {
            depth += 1;
            j += 2;
            continue;
        }
        if c == '}' {
            depth -= 1;
            j += 1;
            if depth == 0 {
                return Some(j);
            }
            continue;
        }
        j += 1;
    }
    None
}

/// Exact port of `_split` (`L1148–1263`): quote-aware segment splitter returning `(join, seg)`.
pub fn split_segments(cmd: &str) -> Vec<(String, String)> {
    let chars: Vec<char> = cmd.chars().collect();
    let n = chars.len();
    let mut segs: Vec<(String, String)> = Vec::new();
    let mut cur = String::new();
    let mut cur_join = "start".to_string();
    let mut sep_run = String::new();
    let mut i = 0;
    let mut quote: Option<char> = None;
    let mut word_start = true;
    let mut ansi = false;
    let mut dollar = false;
    let mut arith_paren_depth = 0usize;
    let mut arith_bracket_depth = 0usize;

    while i < n {
        let ch = chars[i];
        let was_dollar = dollar;
        dollar = false;

        if ch == '\\' && quote != Some(SQ) && i + 1 < n && chars[i + 1] == '\n' {
            i += 2;
            continue;
        }
        if let Some(q) = quote {
            sep_run.clear();
            cur.push(if ch == '\n' { QNL } else { ch });
            if ch == '\\' && (q == DQ || ansi) && i + 1 < n {
                cur.push(if chars[i + 1] == '\n' {
                    QNL
                } else {
                    chars[i + 1]
                });
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
                ansi = false;
            }
            word_start = false;
            i += 1;
            continue;
        }
        if arith_paren_depth > 0 {
            sep_run.clear();
            cur.push(if ch == '\n' { QNL } else { ch });
            if ch == SQ || ch == DQ {
                quote = Some(ch);
                ansi = ch == SQ && was_dollar;
            } else if ch == '\\' && i + 1 < n {
                cur.push(chars[i + 1]);
                word_start = false;
                i += 2;
                continue;
            } else if ch == '(' {
                arith_paren_depth += 1;
            } else if ch == ')' {
                arith_paren_depth -= 1;
            }
            word_start = false;
            dollar = ch == '$';
            i += 1;
            continue;
        }
        if arith_bracket_depth > 0 {
            sep_run.clear();
            cur.push(if ch == '\n' { QNL } else { ch });
            if ch == SQ || ch == DQ {
                quote = Some(ch);
                ansi = ch == SQ && was_dollar;
            } else if ch == '\\' && i + 1 < n {
                cur.push(chars[i + 1]);
                word_start = false;
                i += 2;
                continue;
            } else if ch == '[' {
                arith_bracket_depth += 1;
            } else if ch == ']' {
                arith_bracket_depth -= 1;
            }
            word_start = false;
            dollar = ch == '$';
            i += 1;
            continue;
        }
        if ch == '$' && i + 2 < n && chars[i + 1] == '(' && chars[i + 2] == '(' {
            // Only treat `$((...))` as an indivisible arithmetic word if balanced `))` exists.
            let mut d = 2usize;
            let mut j = i + 3;
            let mut q: Option<char> = None;
            while j < n && d > 0 {
                let c = chars[j];
                if let Some(qc) = q {
                    if c == '\\' && qc == DQ && j + 1 < n {
                        j += 2;
                        continue;
                    }
                    if c == qc {
                        q = None;
                    }
                } else if c == SQ || c == DQ {
                    q = Some(c);
                } else if c == '\\' && j + 1 < n {
                    j += 2;
                    continue;
                } else if c == '(' {
                    d += 1;
                } else if c == ')' {
                    d -= 1;
                }
                j += 1;
            }
            if d == 0 {
                sep_run.clear();
                cur.push('$');
                cur.push('(');
                cur.push('(');
                arith_paren_depth = 2;
                word_start = false;
                i += 3;
                continue;
            }
        }
        if ch == '$' && i + 1 < n && chars[i + 1] == '[' {
            let mut d = 1usize;
            let mut j = i + 2;
            let mut q: Option<char> = None;
            while j < n && d > 0 {
                let c = chars[j];
                if let Some(qc) = q {
                    if c == '\\' && qc == DQ && j + 1 < n {
                        j += 2;
                        continue;
                    }
                    if c == qc {
                        q = None;
                    }
                } else if c == SQ || c == DQ {
                    q = Some(c);
                } else if c == '\\' && j + 1 < n {
                    j += 2;
                    continue;
                } else if c == '[' {
                    d += 1;
                } else if c == ']' {
                    d -= 1;
                }
                j += 1;
            }
            if d == 0 {
                sep_run.clear();
                cur.push('$');
                cur.push('[');
                arith_bracket_depth = 1;
                word_start = false;
                i += 2;
                continue;
            }
        }
        if ch == '$' && i + 1 < n && chars[i + 1] == '{' {
            if let Some(end) = balanced_param_brace_end_chars(&chars, i) {
                sep_run.clear();
                for &c in &chars[i..end] {
                    cur.push(if c == '\n' { QNL } else { c });
                }
                word_start = false;
                i = end;
                continue;
            }
        }
        if ch == SQ || ch == DQ {
            quote = Some(ch);
            ansi = ch == SQ && was_dollar;
            sep_run.clear();
            cur.push(ch);
            word_start = false;
            i += 1;
            continue;
        }
        if ch == '\\' && i + 1 < n {
            sep_run.clear();
            cur.push(ch);
            cur.push(chars[i + 1]);
            word_start = false;
            i += 2;
            continue;
        }
        if ch == '#' && word_start {
            while i < n && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '<' || ch == '>' || (ch == '&' && i + 1 < n && chars[i + 1] == '>') {
            let mut j = i + 1;
            while j < n && matches!(chars[j], '<' | '>' | '|' | '&') {
                j += 1;
            }
            sep_run.clear();
            for &c in &chars[i..j] {
                cur.push(c);
            }
            word_start = false;
            i = j;
            continue;
        }
        if matches!(ch, '@' | '+' | '*' | '?' | '!')
            && i + 1 < n
            && chars[i + 1] == '('
            && !cur.trim().is_empty()
            && (ch != '!'
                || !cur.split_whitespace().last().is_some_and(|w| {
                    matches!(
                        w,
                        "if" | "elif"
                            | "while"
                            | "until"
                            | "then"
                            | "else"
                            | "do"
                            | "!"
                            | "{"
                            | "("
                    )
                }))
        {
            // Keep balanced Bash extglob patterns (`@(.claude|foo)`, `+(a|b)`, `?(a|b)`, `*(a|b)`,
            // `!(a|b)`) intact in argument position so internal `|` alternation is never split into
            // a shell pipeline.
            let mut d = 1usize;
            let mut j = i + 2;
            let mut q: Option<char> = None;
            let mut in_bracket = false;
            let mut valid = true;
            while j < n && d > 0 {
                let c = chars[j];
                if let Some(qc) = q {
                    if c == '\\' && qc == DQ && j + 1 < n {
                        j += 2;
                        continue;
                    }
                    if c == qc {
                        q = None;
                    }
                } else if c == '\\' && j + 1 < n {
                    j += 2;
                    continue;
                } else if in_bracket {
                    if c == ']' {
                        in_bracket = false;
                    }
                } else if c == SQ || c == DQ {
                    q = Some(c);
                } else if c == '[' {
                    in_bracket = true;
                } else if c == '(' {
                    d += 1;
                } else if c == ')' {
                    d -= 1;
                } else if matches!(c, '\n' | ';' | '&') {
                    valid = false;
                    break;
                }
                j += 1;
            }
            if valid && d == 0 {
                sep_run.clear();
                for &c in &chars[i..j] {
                    cur.push(c);
                }
                word_start = false;
                i = j;
                continue;
            }
        }
        if matches!(ch, ';' | '|' | '&' | '\n') {
            if !cur.is_empty() {
                segs.push((cur_join.clone(), std::mem::take(&mut cur)));
            }
            sep_run.push(ch);
            cur_join = norm_join(&sep_run);
            word_start = true;
            i += 1;
            continue;
        }
        if !is_blank(ch) || !cur.trim().is_empty() {
            sep_run.clear();
        }
        cur.push(ch);
        // Never treat `(` or `)` as unconditional comment-starting boundaries here: after
        // `$((...))` and inside `[[ ... ]]` / extglob (`!(#a)`, `(a)#b`), `#` is a literal word
        // character, not a comment; `substitution_bodies_inner` fails closed on ambiguous
        // subshell `(:)#"` / `(#"` comment-quote desyncs before `split_segments` runs.
        word_start = is_blank(ch);
        dollar = ch == '$';
        i += 1;
    }

    if !cur.is_empty() {
        segs.push((cur_join, cur));
    }
    segs.into_iter()
        .filter(|(_, seg)| !seg.trim().is_empty())
        .collect()
}

fn match_ifs_expansion(chars: &[char], i: usize) -> Option<usize> {
    let n = chars.len();
    if i >= n || chars[i] != '$' {
        return None;
    }
    if i + 4 <= n && chars[i + 1] == 'I' && chars[i + 2] == 'F' && chars[i + 3] == 'S' {
        if i + 4 == n || !is_ident_char(chars[i + 4]) {
            return Some(i + 4);
        }
        return None;
    }
    if i + 5 <= n
        && chars[i + 1] == '{'
        && chars[i + 2] == 'I'
        && chars[i + 3] == 'F'
        && chars[i + 4] == 'S'
    {
        let k = i + 5;
        if k < n && chars[k] == '}' {
            return Some(k + 1);
        }
        if k < n && !is_ident_char(chars[k]) {
            let mut end = k + 1;
            while end < n && chars[end] != '}' {
                end += 1;
            }
            if end < n {
                return Some(end + 1);
            }
        }
    }
    None
}

fn match_redirect_op(chars: &[char], i: usize, target: bool) -> Option<(usize, String, RedirFd)> {
    const OPS: &[&str] = &[
        "&>>", "&>", ">>", ">|", ">&", "<>", "<<<", "<<-", "<<", "<&", ">", "<",
    ];
    let n = chars.len();
    let mut op_start = i;
    let mut var_fd: Option<String> = None;
    if !target {
        if op_start < n && chars[op_start] == '{' {
            let mut k = op_start + 1;
            let mut brace_valid = false;
            if k < n && (chars[k].is_ascii_alphabetic() || chars[k] == '_') {
                k += 1;
                while k < n && (chars[k].is_ascii_alphanumeric() || chars[k] == '_') {
                    k += 1;
                }
                if k < n && chars[k] == '[' {
                    let mut depth = 1usize;
                    k += 1;
                    while k < n && depth > 0 {
                        match chars[k] {
                            '[' => depth += 1,
                            ']' => depth -= 1,
                            ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' => break,
                            _ => {}
                        }
                        k += 1;
                    }
                    if depth == 0 && k < n && chars[k] == '}' {
                        brace_valid = true;
                    }
                } else if k < n && chars[k] == '}' {
                    brace_valid = true;
                }
            }
            if brace_valid {
                var_fd = Some(chars[op_start + 1..k].iter().collect());
                op_start = k + 1;
            }
        } else {
            while op_start < n && chars[op_start].is_ascii_digit() {
                op_start += 1;
            }
        }
    }
    for &op in OPS {
        if var_fd.is_some() && op.starts_with('&') {
            continue;
        }
        let op_chars: Vec<char> = op.chars().collect();
        if op_start + op_chars.len() <= n && chars[op_start..op_start + op_chars.len()] == op_chars
        {
            let end = op_start + op_chars.len();
            let fd = if let Some(v) = var_fd {
                RedirFd::Var(v)
            } else if op_start > i {
                let digits: String = chars[i..op_start].iter().collect();
                RedirFd::from_digits(&digits)
            } else if op.starts_with('&') {
                RedirFd::Amp
            } else if op.starts_with('>') {
                RedirFd::Num("1".to_string())
            } else {
                RedirFd::Num("0".to_string())
            };
            return Some((end, op.to_string(), fd));
        }
    }
    None
}

fn ansi_c(chars: &[char], mut j: usize) -> Result<(String, usize), String> {
    let n = chars.len();
    let mut out_bytes: Vec<u8> = Vec::new();
    let mut cut = false;
    let mut utf8_buf = [0u8; 4];

    while j < n {
        let ch = chars[j];
        if ch == SQ {
            let decoded = String::from_utf8(out_bytes)
                .map_err(|_| "invalid UTF-8 byte sequence in ANSI-C quote".to_string())?;
            let cleaned = decoded
                .replace('\n', &QNL.to_string())
                .replace('\r', &QCR.to_string());
            return Ok((cleaned, j + 1));
        }

        if ch == '\\' && j + 1 < n {
            let nxt = chars[j + 1];
            let simple: Option<u8> = match nxt {
                'a' => Some(0x07),
                'b' => Some(0x08),
                'e' | 'E' => Some(0x1b),
                'f' => Some(0x0c),
                'n' => Some(b'\n'),
                'r' => Some(b'\r'),
                't' => Some(b'\t'),
                'v' => Some(0x0b),
                '\\' => Some(b'\\'),
                '\'' => Some(b'\''),
                '"' => Some(b'"'),
                '?' => Some(b'?'),
                _ => None,
            };
            if let Some(b) = simple {
                if !cut {
                    out_bytes.push(b);
                }
                j += 2;
                continue;
            }
            if ('0'..='7').contains(&nxt) {
                let mut end = j + 1;
                while end < n && end < j + 4 && ('0'..='7').contains(&chars[end]) {
                    end += 1;
                }
                let digits: String = chars[j + 1..end].iter().collect();
                let code = (u32::from_str_radix(&digits, 8).unwrap_or(0) & 255) as u8;
                if code == 0 {
                    cut = true;
                } else if !cut {
                    out_bytes.push(code);
                }
                j = end;
                continue;
            }
            if matches!(nxt, 'x' | 'u' | 'U') {
                let max_len = match nxt {
                    'x' => 2,
                    'u' => 4,
                    _ => 8,
                };
                let mut end = j + 2;
                while end < n && end < j + 2 + max_len && chars[end].is_ascii_hexdigit() {
                    end += 1;
                }
                if end > j + 2 {
                    let digits: String = chars[j + 2..end].iter().collect();
                    let code = u32::from_str_radix(&digits, 16).unwrap_or(0x110000);
                    if code == 0 {
                        cut = true;
                    } else if nxt == 'x' {
                        if !cut {
                            out_bytes.push((code & 255) as u8);
                        }
                    } else if let Some(u_ch) = char::from_u32(code) {
                        if !cut {
                            out_bytes.extend_from_slice(u_ch.encode_utf8(&mut utf8_buf).as_bytes());
                        }
                    } else if !cut {
                        // Invalid Unicode scalar (surrogate `\uD800`..`\uDFFF` or `> 0x10FFFF`):
                        // fail closed instead of substituting `'?'` (a glob wildcard).
                        return Err("invalid Unicode escape in ANSI-C quote".to_string());
                    }
                    j = end;
                    continue;
                }
                if !cut {
                    out_bytes.push(b'\\');
                    out_bytes.extend_from_slice(nxt.encode_utf8(&mut utf8_buf).as_bytes());
                }
                j += 2;
                continue;
            }
            if nxt == 'c' && j + 2 < n && chars[j + 2] != SQ {
                let ctrl_ch = chars[j + 2];
                let (step, push_sq) = if ctrl_ch == '\\' && j + 3 < n && chars[j + 3] == '\\' {
                    (4, false)
                } else if ctrl_ch == '\\' && j + 3 < n && chars[j + 3] == SQ {
                    // Bash's lexer escapes `\'` before `ansicstr` runs, so `$'\c\''` emits
                    // `0x1c` (`\c\`) followed by literal `'` (`0x27`).
                    (4, true)
                } else {
                    (3, false)
                };
                let code = if ctrl_ch == '?' {
                    // GNU Bash `ansicstr` maps `\c?` to DEL (0x7F), not 0x1F.
                    0x7fu8
                } else if ctrl_ch == '@' {
                    0x00u8
                } else {
                    ((ctrl_ch.to_ascii_uppercase() as u32) & 0x1f) as u8
                };
                if code == 0 {
                    cut = true;
                } else if !cut {
                    out_bytes.push(code);
                    if push_sq {
                        out_bytes.push(b'\'');
                    }
                }
                j += step;
                continue;
            }
            if !cut {
                out_bytes.push(b'\\');
                out_bytes.extend_from_slice(nxt.encode_utf8(&mut utf8_buf).as_bytes());
            }
            j += 2;
            continue;
        }

        if ch == '\0' {
            cut = true;
        } else if !cut {
            out_bytes.extend_from_slice(ch.encode_utf8(&mut utf8_buf).as_bytes());
        }
        j += 1;
    }

    Err("unclosed ANSI-C quote".to_string())
}

fn unquote_word(text: &str) -> Result<String, String> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut quote: Option<char> = None;
    let mut param_depth = 0usize;

    while i < n {
        let ch = chars[i];
        let push_ch = |buf: &mut String, c: char| {
            buf.push(if c == '\r' { QCR } else { c });
        };
        if quote == Some(SQ) {
            if ch == SQ {
                quote = None;
            }
            push_ch(&mut out, ch);
            i += 1;
        } else if quote == Some(DQ) {
            if ch == '\\' && i + 1 < n {
                let nxt = chars[i + 1];
                if nxt == '$' || nxt == '`' {
                    push_ch(&mut out, nxt);
                } else {
                    out.push('\\');
                    push_ch(&mut out, nxt);
                }
                i += 2;
                continue;
            }
            if ch == DQ {
                quote = None;
            }
            push_ch(&mut out, ch);
            i += 1;
        } else if ch == '\\' && i + 1 < n {
            out.push('\\');
            push_ch(&mut out, chars[i + 1]);
            i += 2;
        } else if ch == '$' && i + 1 < n && chars[i + 1] == SQ {
            let (body, next_i) = ansi_c(&chars, i + 2)?;
            out.push(SQ);
            out.push_str(&body.replace(SQ, "'\\''"));
            out.push(SQ);
            i = next_i;
        } else if ch == '$' && i + 1 < n && chars[i + 1] == DQ {
            i += 1;
        } else if ch == '$' && i + 1 < n && chars[i + 1] == '{' {
            param_depth += 1;
            out.push('$');
            out.push('{');
            i += 2;
        } else if ch == '}' && param_depth > 0 {
            param_depth -= 1;
            out.push('}');
            i += 1;
        } else if param_depth > 0 && matches!(ch, ' ' | '\t') {
            out.push('\\');
            out.push(ch);
            i += 1;
        } else {
            if ch == SQ || ch == DQ {
                quote = Some(ch);
            }
            push_ch(&mut out, ch);
            i += 1;
        }
    }

    let words = shlex_split(&out)?;
    if words.is_empty() {
        Err("empty unquoted token".to_string())
    } else if words.len() == 1 {
        Ok(words.into_iter().next().unwrap())
    } else {
        Ok(words.join(" "))
    }
}

fn has_balanced_arith_parens(chars: &[char], start: usize) -> bool {
    let n = chars.len();
    let mut j = start;
    let mut d = 2usize;
    let mut q: Option<char> = None;
    while j < n && d > 0 {
        let c = chars[j];
        if let Some(qc) = q {
            if c == '\\' && qc == DQ && j + 1 < n {
                j += 2;
                continue;
            }
            if c == qc {
                q = None;
            }
        } else if c == '\\' && j + 1 < n {
            j += 2;
            continue;
        } else if c == SQ || c == DQ {
            q = Some(c);
        } else if c == '(' {
            d += 1;
        } else if c == ')' {
            d -= 1;
        }
        j += 1;
    }
    d == 0
}

fn has_balanced_arith_brackets(chars: &[char], start: usize) -> bool {
    let n = chars.len();
    let mut j = start;
    let mut d = 1usize;
    let mut q: Option<char> = None;
    while j < n && d > 0 {
        let c = chars[j];
        if let Some(qc) = q {
            if c == '\\' && qc == DQ && j + 1 < n {
                j += 2;
                continue;
            }
            if c == qc {
                q = None;
            }
        } else if c == '\\' && j + 1 < n {
            j += 2;
            continue;
        } else if c == SQ || c == DQ {
            q = Some(c);
        } else if c == '[' {
            d += 1;
        } else if c == ']' {
            d -= 1;
        }
        j += 1;
    }
    d == 0
}

pub(crate) fn try_shell_tokens(seg: &str) -> Result<Vec<ShellToken>, String> {
    let chars: Vec<char> = seg.chars().collect();
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0;
    let mut target = false;

    while i < n {
        if is_blank(chars[i]) {
            i += 1;
            continue;
        }
        if let Some((end, op, fd)) = match_redirect_op(&chars, i, target) {
            let raw: String = chars[i..end].iter().collect();
            out.push(ShellToken::Redirect { op, fd, raw });
            i = end;
            target = true;
            continue;
        }

        let start = i;
        let mut quote: Option<char> = None;
        let mut ansi = false;
        let mut dollar = false;
        let mut extglob_depth = 0usize;
        let mut arith_paren_depth = 0usize;
        let mut arith_bracket_depth = 0usize;
        let mut cuts: Vec<(usize, usize)> = Vec::new();

        while i < n {
            let ch = chars[i];
            if ch == '\\' && (quote != Some(SQ) || ansi) {
                i += 2;
                dollar = false;
                continue;
            }
            if let Some(q) = quote {
                if ch == q {
                    quote = None;
                    ansi = false;
                }
            } else if ch == SQ || ch == DQ {
                quote = Some(ch);
                ansi = ch == SQ && dollar;
            } else if arith_paren_depth > 0 {
                if ch == '(' {
                    arith_paren_depth += 1;
                } else if ch == ')' {
                    arith_paren_depth -= 1;
                }
            } else if arith_bracket_depth > 0 {
                if ch == '[' {
                    arith_bracket_depth += 1;
                } else if ch == ']' {
                    arith_bracket_depth -= 1;
                }
            } else if is_blank(ch) || matches!(ch, '<' | '>' | '&') {
                break;
            } else if target
                && ch == '('
                && i > start
                && matches!(chars[i - 1], '@' | '?' | '*' | '+' | '!')
            {
                extglob_depth += 1;
            } else if target && ch == ')' {
                if extglob_depth > 0 {
                    extglob_depth -= 1;
                } else if i > start {
                    break;
                }
            } else if ch == '$' {
                if i + 2 < n
                    && chars[i + 1] == '('
                    && chars[i + 2] == '('
                    && (target || has_balanced_arith_parens(&chars, i + 3))
                {
                    arith_paren_depth = 2;
                    dollar = false;
                    i += 3;
                    continue;
                }
                if i + 1 < n
                    && chars[i + 1] == '['
                    && (target || has_balanced_arith_brackets(&chars, i + 2))
                {
                    arith_bracket_depth = 1;
                    dollar = false;
                    i += 2;
                    continue;
                }
                if let Some(end) = match_ifs_expansion(&chars, i) {
                    cuts.push((i, end));
                    i = end;
                    dollar = false;
                    continue;
                }
                if i + 1 < n && chars[i + 1] == '{' {
                    if let Some(end) = balanced_param_brace_end_chars(&chars, i) {
                        i = end;
                        dollar = false;
                        continue;
                    }
                }
            }
            dollar = quote.is_none() && ch == '$';
            i += 1;
        }

        if i == start {
            return Err("unexpected operator".to_string());
        }
        let end_i = i.min(n);
        let mut edges = Vec::with_capacity(2 + cuts.len() * 2);
        edges.push(start);
        for (a, b) in cuts {
            edges.push(a);
            edges.push(b);
        }
        edges.push(end_i);

        let mut pieces: Vec<String> = Vec::new();
        let mut k = 0;
        while k + 1 < edges.len() {
            let piece: String = chars[edges[k]..edges[k + 1]].iter().collect();
            if !piece.is_empty() {
                pieces.push(piece);
            }
            k += 2;
        }
        if pieces.is_empty() {
            pieces.push(chars[start..end_i].iter().collect());
        }
        for piece in pieces {
            let val = unquote_word(&piece)?;
            out.push(ShellToken::Word { val, raw: piece });
        }
        target = false;
    }

    Ok(out)
}

/// Fallible port of `_tokenize` (`L2832–2843`) returning `Result<(args, writes), String>`.
pub fn try_tokenize_seg(seg: &str) -> Result<(Vec<String>, Vec<String>), String> {
    let mut args = Vec::new();
    let mut writes = Vec::new();
    let mut pending: Option<String> = None;

    for tok in try_shell_tokens(seg)? {
        match tok {
            ShellToken::Redirect { op, .. } => {
                pending = Some(op);
            }
            ShellToken::Word { val, .. } => {
                if let Some(op) = pending.take() {
                    if is_write_redirect_op(&op) {
                        writes.push(val);
                    }
                } else {
                    args.push(val);
                }
            }
        }
    }

    Ok((args, writes))
}

/// Exact port of `_tokenize` (`L2832–2843`) returning `(args, writes)`.
pub fn tokenize_seg(seg: &str) -> (Vec<String>, Vec<String>) {
    try_tokenize_seg(seg).unwrap_or_else(|_| {
        (
            seg.split_whitespace().map(str::to_string).collect(),
            Vec::new(),
        )
    })
}

/// Exact port of `_peel_busybox` (`L2882–2888`).
pub fn peel_busybox(head: &str, rest: &[String]) -> (String, Vec<String>) {
    if matches!(head, "busybox" | "busybox.static" | "toybox")
        && rest.first().is_some_and(|w| is_busybox_applet(w))
    {
        return (rest[0].clone(), rest[1..].to_vec());
    }
    (head.to_string(), rest.to_vec())
}

pub(crate) fn split_env_string(text: &str) -> Result<Vec<String>, String> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut i = 0;

    let flush = |words: &mut Vec<String>, cur: &mut String, started: &mut bool| {
        if *started {
            words.push(std::mem::take(cur));
            *started = false;
        }
    };

    while i < n {
        let ch = chars[i];
        if ch == '\\' {
            if i + 1 == n {
                return Err("env -S ends in a backslash".to_string());
            }
            let nxt = chars[i + 1];
            if quote == Some(SQ) && nxt != SQ && nxt != '\\' {
                cur.push(ch);
                started = true;
                i += 1;
                continue;
            }
            if nxt == 'c' {
                if quote.is_some() {
                    return Err("env -S has a quoted stop escape".to_string());
                }
                break;
            }
            if nxt == '_' && quote.is_none() {
                flush(&mut words, &mut cur, &mut started);
            } else {
                let mapped = match nxt {
                    'f' => '\x0c',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'v' => '\x0b',
                    '_' => ' ',
                    '#' => '#',
                    '$' => '$',
                    '"' => '"',
                    '\'' => '\'',
                    '\\' => '\\',
                    _ => return Err("unsupported env -S escape".to_string()),
                };
                cur.push(mapped);
                started = true;
            }
            i += 2;
            continue;
        }
        if Some(ch) == quote {
            quote = None;
        } else if quote.is_none() && (ch == SQ || ch == DQ) {
            quote = Some(ch);
            started = true;
        } else if quote != Some(SQ) && ch == '$' {
            return Err("env -S environment expansion cannot prove a receipt".to_string());
        } else if quote.is_none() && ch == '#' && !started {
            break;
        } else if quote.is_none() && matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c') {
            flush(&mut words, &mut cur, &mut started);
        } else {
            cur.push(ch);
            started = true;
        }
        i += 1;
    }

    if quote.is_some() {
        return Err("unclosed env -S quote".to_string());
    }
    flush(&mut words, &mut cur, &mut started);
    Ok(words)
}

pub(crate) fn peel_wrapper(
    ws: &[String],
    operand_flags: &[&str],
    is_env: bool,
) -> Result<(Vec<String>, bool), String> {
    peel_wrapper_with_assigns(ws, operand_flags, is_env, None)
}

pub(crate) fn peel_wrapper_with_assigns(
    ws: &[String],
    operand_flags: &[&str],
    is_env: bool,
    assigns: Option<&mut Vec<String>>,
) -> Result<(Vec<String>, bool), String> {
    Ok(match peel_wrapper_at(ws, operand_flags, is_env, assigns)? {
        Peeled::Suffix(i) => (ws[i..].to_vec(), false),
        Peeled::Owned(v) => (v, false),
        Peeled::Stopped => (ws.to_vec(), true),
    })
}

/// What a prefix peel leaves (AR-26): the input's suffix from an index, a freshly built list
/// (`env -S` splitting), or a stop (the caller keeps the input whole). Returning an index lets
/// `plain_words` walk one vector instead of copying the rest of it for every peeled word.
pub(crate) enum Peeled {
    Suffix(usize),
    Owned(Vec<String>),
    Stopped,
}

/// Index-walking core of [`peel_wrapper_with_assigns`]; same verdicts, no per-word copy.
fn peel_wrapper_at(
    ws: &[String],
    operand_flags: &[&str],
    is_env: bool,
    mut assigns: Option<&mut Vec<String>>,
) -> Result<Peeled, String> {
    let mut owned: Option<Vec<String>> = None;
    let mut pos = 1usize;
    let mut past_opts = false;
    let finish = |owned: Option<Vec<String>>, at: usize| match owned {
        None => Peeled::Suffix(at),
        Some(mut v) => {
            v.drain(..at);
            Peeled::Owned(v)
        }
    };
    loop {
        let cur: &[String] = &owned.as_deref().unwrap_or(ws)[pos..];
        if cur.is_empty() {
            break;
        }
        let word = cur[0].clone();
        if !past_opts {
            if matches!(word.as_str(), "-V" | "--help" | "--version") {
                return Ok(Peeled::Stopped);
            }
            if word == "--" {
                if is_env {
                    past_opts = true;
                    pos += 1;
                    continue;
                }
                return Ok(finish(owned, pos + 1));
            }
            if is_env && matches!(word.as_str(), "-S" | "--split-string") && cur.len() > 1 {
                let mut next = split_env_string(&cur[1])?;
                next.extend_from_slice(&cur[2..]);
                owned = Some(next);
                pos = 0;
                continue;
            }
            if is_env {
                if let Some(val) = word.strip_prefix("--split-string=") {
                    let mut next = split_env_string(val)?;
                    next.extend_from_slice(&cur[1..]);
                    owned = Some(next);
                    pos = 0;
                    continue;
                }
                if let Some(val) = word.strip_prefix("-S") {
                    if !val.is_empty() {
                        let mut next = split_env_string(val)?;
                        next.extend_from_slice(&cur[1..]);
                        owned = Some(next);
                        pos = 0;
                        continue;
                    }
                }
            }
            if operand_flags.contains(&word.as_str()) && cur.len() > 1 {
                pos += 2;
                continue;
            } else if is_env && word.starts_with('-') {
                let allowed_exact = matches!(
                    word.as_str(),
                    "-" | "-i" | "--ignore-environment" | "-v" | "--debug"
                );
                let allowed_long_eq = operand_flags.iter().any(|flag| {
                    flag.starts_with("--")
                        && word
                            .strip_prefix(*flag)
                            .is_some_and(|rest| rest.starts_with('='))
                });
                if !allowed_exact && !allowed_long_eq {
                    return Err("unsupported env option".to_string());
                }
                pos += 1;
                continue;
            } else if word.starts_with('-') {
                pos += 1;
                continue;
            }
        }
        // POSIX/GNU `env` treats ANY `NAME=VALUE` operand (including non-identifier keys such as
        // `BASH_FUNC_f%%=() { ...; }` or `1=2`) as an environment assignment before the command.
        if is_env && word.split_once('=').is_some_and(|(k, _)| !k.is_empty()) {
            if let Some(ref mut target) = assigns {
                target.push(word);
            }
            pos += 1;
            continue;
        }
        return Ok(finish(owned, pos));
    }
    Ok(finish(owned, pos))
}

pub(crate) fn peel_sudo(ws: &[String]) -> (Vec<String>, bool) {
    match peel_sudo_at(ws) {
        Some(i) => (ws[i..].to_vec(), false),
        None => (ws.to_vec(), true),
    }
}

/// Index form of [`peel_sudo`] (AR-26): `None` when the peel stops, else where the rest starts.
fn peel_sudo_at(ws: &[String]) -> Option<usize> {
    let mut i = 1;
    while i < ws.len() {
        let word = ws[i].as_str();
        if matches!(word, "-V" | "--help" | "--version") {
            return None;
        }
        if word == "sudo" {
            i += 1;
        } else if word == "--" {
            return Some(i + 1);
        } else if word.starts_with("--") {
            if word.contains('=') {
                i += 1;
            } else if word.len() > 2
                && SUDO_LONG_OPERAND_FLAGS.iter().any(|f| f.starts_with(word))
                && i + 1 < ws.len()
            {
                i += 2;
            } else {
                i += 1;
            }
        } else if word.starts_with('-') && word.len() > 1 {
            let cluster: Vec<char> = word[1..].chars().collect();
            let mut used = 1;
            for (k, &flag) in cluster.iter().enumerate() {
                if SUDO_SHORT_OPERAND_CHARS.contains(flag) {
                    used = if k + 1 == cluster.len() && i + 1 < ws.len() {
                        2
                    } else {
                        1
                    };
                    break;
                }
            }
            i += used;
        } else {
            return Some(i);
        }
    }
    Some(ws.len())
}

pub(crate) fn peel_wrapper_word(ws: &[String], head: &str, extended: bool) -> (Vec<String>, bool) {
    match peel_wrapper_word_at(ws, head, extended) {
        Some(i) => (ws[i..].to_vec(), false),
        None => (ws.to_vec(), true),
    }
}

/// Index form of [`peel_wrapper_word`] (AR-26).
fn peel_wrapper_word_at(ws: &[String], head: &str, extended: bool) -> Option<usize> {
    let mut i = 1usize;
    while i < ws.len() {
        let w = ws[i].as_str();
        if w == "--" {
            i += 1;
            break;
        }
        if extended
            && head == "command"
            && w.starts_with('-')
            && w.len() > 1
            && !w.starts_with("--")
        {
            if w[1..].contains('v') || w[1..].contains('V') {
                return None;
            }
            if w[1..].bytes().all(|b| b == b'p') {
                i += 1;
                continue;
            }
        }
        break;
    }
    Some(i)
}

pub(crate) struct ShellInvocation {
    pub has_c: bool,
    pub from_stdin: bool,
    pub interactive: bool,
    pub operand_idx: usize,
    pub rcfiles: Vec<String>,
    pub errexit: bool,
    pub nounset: bool,
    pub posix: bool,
    pub nocasematch: bool,
    pub xpg_echo: bool,
    pub extdebug: bool,
    pub keyword: bool,
    pub cdable_vars: bool,
    pub autocd: bool,
    pub dotglob: bool,
}

pub(crate) fn is_shell_short_opts(word: &str) -> bool {
    let Some(first) = word.chars().next() else {
        return false;
    };
    matches!(first, '-' | '+')
        && word.len() > 1
        && word[1..].bytes().all(|b| b.is_ascii_alphabetic())
}

pub(crate) fn parse_shell_invocation(ws: &[String]) -> ShellInvocation {
    let mut has_c = false;
    let mut from_stdin = false;
    let mut interactive = false;
    let mut rcfiles = Vec::new();
    let mut errexit = false;
    let mut nounset = false;
    let mut posix = false;
    let mut nocasematch = false;
    let mut xpg_echo = false;
    let mut extdebug = false;
    let mut keyword = false;
    let mut cdable_vars = false;
    let mut autocd = false;
    let mut dotglob = false;
    let mut i = 1usize;
    while i < ws.len() {
        let word = ws[i].as_str();
        if word == "--" {
            i += 1;
            break;
        }
        if word == "-" {
            if !has_c {
                from_stdin = true;
            }
            i += 1;
            break;
        }
        if word == "+" {
            i += 1;
            continue;
        }
        if matches!(word, "--rcfile" | "--init-file") {
            if i + 1 < ws.len() {
                rcfiles.push(ws[i + 1].clone());
            }
            i += 2;
            continue;
        }
        if let Some(val) = word
            .strip_prefix("--rcfile=")
            .or_else(|| word.strip_prefix("--init-file="))
        {
            if !val.is_empty() {
                rcfiles.push(val.to_string());
            }
            i += 1;
            continue;
        }
        if word == "--posix" {
            posix = true;
            i += 1;
            continue;
        }
        if word == "--interactive" {
            interactive = true;
            i += 1;
            continue;
        }
        if word == "--debugger" {
            extdebug = true;
            i += 1;
            continue;
        }
        if matches!(word, "-o" | "+o" | "-O" | "+O") {
            let enable = word.starts_with('-');
            if let Some(opt_name) = ws.get(i + 1).map(String::as_str) {
                if word.ends_with('o') {
                    if opt_name == "errexit" {
                        errexit = enable;
                    } else if opt_name == "nounset" {
                        nounset = enable;
                    } else if opt_name == "posix" {
                        posix = enable;
                    } else if opt_name == "keyword" {
                        keyword = enable;
                    }
                } else if opt_name == "nocasematch" {
                    nocasematch = enable;
                } else if opt_name == "xpg_echo" {
                    xpg_echo = enable;
                } else if opt_name == "extdebug" {
                    extdebug = enable;
                } else if opt_name == "cdable_vars" {
                    cdable_vars = enable;
                } else if opt_name == "autocd" {
                    autocd = enable;
                } else if opt_name == "dotglob" {
                    dotglob = enable;
                }
            }
            i += 2;
            continue;
        }
        if is_shell_short_opts(word) {
            let enable = word.starts_with('-');
            if word[1..].contains('c') {
                has_c = true;
            }
            if word[1..].contains('s') {
                from_stdin = true;
            }
            if enable && word[1..].contains('i') {
                interactive = true;
            }
            if word[1..].contains('e') {
                errexit = enable;
            }
            if word[1..].contains('u') {
                nounset = enable;
            }
            if word[1..].contains('k') {
                keyword = enable;
            }
            let mut o_count = 0usize;
            for b in word[1..].bytes() {
                if b == b'o' || b == b'O' {
                    o_count += 1;
                    if let Some(opt_name) = ws.get(i + o_count).map(String::as_str) {
                        if b == b'o' {
                            if opt_name == "errexit" {
                                errexit = enable;
                            } else if opt_name == "nounset" {
                                nounset = enable;
                            } else if opt_name == "posix" {
                                posix = enable;
                            } else if opt_name == "keyword" {
                                keyword = enable;
                            }
                        } else if opt_name == "nocasematch" {
                            nocasematch = enable;
                        } else if opt_name == "xpg_echo" {
                            xpg_echo = enable;
                        } else if opt_name == "extdebug" {
                            extdebug = enable;
                        } else if opt_name == "cdable_vars" {
                            cdable_vars = enable;
                        } else if opt_name == "autocd" {
                            autocd = enable;
                        } else if opt_name == "dotglob" {
                            dotglob = enable;
                        }
                    }
                }
            }
            i = (i + 1 + o_count).min(ws.len());
            continue;
        }
        if word.starts_with("--") {
            i += 1;
            continue;
        }
        break;
    }
    ShellInvocation {
        has_c,
        from_stdin,
        interactive,
        operand_idx: i,
        rcfiles,
        errexit,
        nounset,
        posix,
        nocasematch,
        xpg_echo,
        extdebug,
        keyword,
        cdable_vars,
        autocd,
        dotglob,
    }
}

pub(crate) fn is_sed_in_place_long(word: &str) -> bool {
    let Some(after) = word.strip_prefix("--") else {
        return false;
    };
    let name = after.split('=').next().unwrap_or("");
    !name.is_empty() && "in-place".starts_with(name)
}

pub(crate) fn long_opt_prefix(
    word: &str,
    canonical: &str,
    min_len: usize,
) -> (bool, Option<String>) {
    let Some(after) = word.strip_prefix("--") else {
        return (false, None);
    };
    let (name, eq_val) = match after.split_once('=') {
        Some((n, v)) => (n, Some(v.to_string())),
        None => (after, None),
    };
    if name.len() >= min_len && canonical.starts_with(name) {
        (true, eq_val)
    } else {
        (false, None)
    }
}

pub(crate) fn sed_scripts(rest: &[String]) -> Vec<String> {
    let mut scripts = Vec::new();
    let mut saw_script_flag = false;
    let mut i = 0usize;
    let mut end_opts = false;
    while i < rest.len() {
        let w = rest[i].as_str();
        if !end_opts && w == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        if !end_opts && w.starts_with("--") {
            let (is_expr, eq_expr) = long_opt_prefix(w, "expression", 1);
            if is_expr {
                saw_script_flag = true;
                if let Some(val) = eq_expr {
                    scripts.push(val);
                } else if i + 1 < rest.len() {
                    i += 1;
                    scripts.push(rest[i].clone());
                }
                i += 1;
                continue;
            }
            let (is_file, eq_file) = long_opt_prefix(w, "file", 2);
            if is_file {
                saw_script_flag = true;
                if eq_file.is_none() && i + 1 < rest.len() {
                    i += 1;
                }
                i += 1;
                continue;
            }
            let (is_ll, eq_ll) = long_opt_prefix(w, "line-length", 1);
            if is_ll {
                if eq_ll.is_none() && i + 1 < rest.len() {
                    i += 1;
                }
                i += 1;
                continue;
            }
            i += 1;
            continue;
        }
        if !end_opts && w.starts_with('-') && w.len() > 1 {
            for (byte_idx, flag) in w[1..].char_indices() {
                if matches!(flag, 'e' | 'f' | 'l') {
                    let after = 1 + byte_idx + flag.len_utf8();
                    let mut operand = w[after..].to_string();
                    if operand.is_empty() && i + 1 < rest.len() {
                        i += 1;
                        operand = rest[i].clone();
                    }
                    if flag == 'e' {
                        scripts.push(operand);
                        saw_script_flag = true;
                    } else if flag == 'f' {
                        saw_script_flag = true;
                    }
                    break;
                }
                if flag == 'i' {
                    break;
                }
            }
            i += 1;
            continue;
        }
        if !saw_script_flag {
            scripts.push(w.to_string());
        }
        break;
    }
    scripts
        .into_iter()
        .map(|s| s.replace(QNL, "\n").replace(QCR, "\r"))
        .collect()
}

pub(crate) fn sed_script_files(rest: &[String]) -> Vec<String> {
    let mut files = Vec::new();
    let mut i = 0usize;
    while i < rest.len() {
        let w = rest[i].as_str();
        if w == "--" {
            break;
        }
        if w.starts_with("--") {
            let (is_file, eq_file) = long_opt_prefix(w, "file", 2);
            if is_file {
                if let Some(val) = eq_file {
                    if !val.is_empty() {
                        files.push(val);
                    }
                } else if i + 1 < rest.len() {
                    i += 1;
                    files.push(rest[i].clone());
                }
                i += 1;
                continue;
            }
            let (is_expr, eq_expr) = long_opt_prefix(w, "expression", 1);
            if is_expr {
                if eq_expr.is_none() && i + 1 < rest.len() {
                    i += 1;
                }
                i += 1;
                continue;
            }
            let (is_ll, eq_ll) = long_opt_prefix(w, "line-length", 1);
            if is_ll {
                if eq_ll.is_none() && i + 1 < rest.len() {
                    i += 1;
                }
                i += 1;
                continue;
            }
            i += 1;
            continue;
        }
        if w.starts_with('-') && w.len() > 1 {
            for (byte_idx, flag) in w[1..].char_indices() {
                if matches!(flag, 'e' | 'f' | 'l') {
                    let after = 1 + byte_idx + flag.len_utf8();
                    let mut operand = w[after..].to_string();
                    if operand.is_empty() && i + 1 < rest.len() {
                        i += 1;
                        operand = rest[i].clone();
                    }
                    if flag == 'f' && !operand.is_empty() {
                        files.push(operand);
                    }
                    break;
                }
                if flag == 'i' {
                    break;
                }
            }
        }
        i += 1;
    }
    files
}

pub(crate) fn sed_w_targets(script: &str) -> Vec<String> {
    let chars: Vec<char> = script.chars().collect();
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < n {
        while i < n {
            let c = chars[i];
            if matches!(
                c,
                ' ' | '\t' | '\n' | '\r' | ';' | '{' | '}' | '!' | ',' | '+' | '~' | '$'
            ) || c.is_ascii_digit()
            {
                i += 1;
                continue;
            }
            if c == '/' || (c == '\\' && i + 1 < n && !matches!(chars[i + 1], '\n' | '\r')) {
                let delim = if c == '/' {
                    i += 1;
                    '/'
                } else {
                    let d = chars[i + 1];
                    i += 2;
                    d
                };
                while i < n && chars[i] != delim && chars[i] != '\n' {
                    if chars[i] == '\\' && i + 1 < n {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                if i < n && chars[i] == delim {
                    i += 1;
                }
                continue;
            }
            break;
        }
        if i >= n {
            break;
        }
        let cmd = chars[i];
        match cmd {
            '#' => {
                while i < n && chars[i] != '\n' {
                    i += 1;
                }
            }
            'w' | 'W' => {
                i += 1;
                let start = i;
                while i < n && chars[i] != '\n' {
                    i += 1;
                }
                let target: String = chars[start..i].iter().collect();
                let trimmed = target.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_string());
                }
            }
            's' | 'y' => {
                if i + 1 >= n
                    || chars[i + 1].is_alphanumeric()
                    || matches!(chars[i + 1], ' ' | '\t' | '\n')
                {
                    i += 1;
                    continue;
                }
                let delim = chars[i + 1];
                let mut j = i + 2;
                let mut seps = 0usize;
                while j < n && seps < 2 {
                    if chars[j] == '\\' && j + 1 < n {
                        j += 2;
                        continue;
                    }
                    if chars[j] == '\n' {
                        break;
                    }
                    if chars[j] == delim {
                        seps += 1;
                    }
                    j += 1;
                }
                if cmd == 's' && seps == 2 {
                    while j < n && !matches!(chars[j], '\n' | ';') {
                        if chars[j] == 'w' || chars[j] == 'W' {
                            j += 1;
                            let start = j;
                            while j < n && chars[j] != '\n' {
                                j += 1;
                            }
                            let target: String = chars[start..j].iter().collect();
                            let trimmed = target.trim();
                            if !trimmed.is_empty() {
                                out.push(trimmed.to_string());
                            }
                            break;
                        }
                        j += 1;
                    }
                }
                i = j;
            }
            'a' | 'i' | 'c' | 'r' | 'R' | 'e' => {
                i += 1;
                while i < n {
                    if chars[i] == '\\' && i + 1 < n && chars[i + 1] == '\n' {
                        i += 2;
                        continue;
                    }
                    if chars[i] == '\n' {
                        break;
                    }
                    i += 1;
                }
            }
            'b' | 't' | 'T' | ':' => {
                i += 1;
                while i < n && !matches!(chars[i], '\n' | ';' | '}') {
                    i += 1;
                }
            }
            _ => {
                i += 1;
            }
        }
    }
    out
}

pub(crate) fn sed_write_targets(rest: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for script in sed_scripts(rest) {
        out.extend(sed_w_targets(&script));
    }
    out
}

pub(crate) fn peel_launcher(
    ws: &[String],
    short_arg: &str,
    long_arg: &[&str],
    positional: usize,
) -> (Vec<String>, bool) {
    match peel_launcher_at(ws, short_arg, long_arg, positional) {
        Some(i) => (ws[i..].to_vec(), false),
        None => (ws.to_vec(), true),
    }
}

/// Index form of [`peel_launcher`] (AR-26). It never reads `ws[0]`, so a caller may pass a
/// slice whose first word stands in for the launcher name.
fn peel_launcher_at(
    ws: &[String],
    short_arg: &str,
    long_arg: &[&str],
    positional: usize,
) -> Option<usize> {
    let mut i = 1;
    while i < ws.len() {
        let word = ws[i].as_str();
        if matches!(word, "--help" | "--version") {
            return None;
        }
        if word == "--" {
            i += 1;
            break;
        }
        if word.starts_with("--") {
            let name = word.split('=').next().unwrap_or(word);
            let takes = !word.contains('=')
                && name.len() > 2
                && long_arg.iter().any(|o| o.starts_with(name));
            i += if takes { 2 } else { 1 };
        } else if word.starts_with('-') && word.len() > 1 {
            let cluster: Vec<char> = word[1..].chars().collect();
            let mut used = 1;
            for (k, &flag) in cluster.iter().enumerate() {
                if short_arg.contains(flag) {
                    used = if k + 1 == cluster.len() { 2 } else { 1 };
                    break;
                }
            }
            i += used;
        } else {
            break;
        }
    }
    Some(i.saturating_add(positional).min(ws.len()))
}

pub(crate) fn is_bash_func_name(name: &str) -> bool {
    if name.is_empty()
        || matches!(
            name,
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "do"
                | "done"
                | "case"
                | "esac"
                | "while"
                | "until"
                | "for"
                | "select"
                | "in"
                | "time"
                | "{"
                | "}"
                | "!"
                | "[["
                | "]]"
        )
    {
        return false;
    }
    !name.chars().any(|c| {
        matches!(
            c,
            ' ' | '\t'
                | '\n'
                | '\r'
                | ';'
                | '&'
                | '|'
                | '('
                | ')'
                | '<'
                | '>'
                | '{'
                | '}'
                | '$'
                | '`'
                | '\''
                | '"'
                | '='
        )
    })
}

fn is_func_brace_head(word: &str) -> bool {
    word.strip_suffix("(){").is_some_and(is_bash_func_name)
}

fn strip_glued_subshell_close(ws: &mut Vec<String>) {
    if let Some(last) = ws.last_mut() {
        let opens = last.chars().filter(|&c| c == '(').count();
        let closes = last.chars().filter(|&c| c == ')').count();
        if closes > opens && last.ends_with(')') {
            last.pop();
        }
    }
    if ws.last().is_some_and(|w| w.is_empty()) {
        ws.pop();
    }
}

fn peel_glued_func_subshell(ws: &[String]) -> Option<Vec<String>> {
    let first = ws.first()?.as_str();
    if let Some((prefix, body_head)) = first.split_once("()(") {
        if is_bash_func_name(prefix) {
            let mut out = Vec::with_capacity(ws.len());
            if !body_head.is_empty() {
                out.push(body_head.to_string());
            }
            out.extend_from_slice(&ws[1..]);
            strip_glued_subshell_close(&mut out);
            return Some(out);
        }
    }
    if ws.len() > 1 && is_bash_func_name(first) {
        if let Some(body_head) = ws[1].strip_prefix("()(") {
            let mut out = Vec::with_capacity(ws.len());
            if !body_head.is_empty() {
                out.push(body_head.to_string());
            }
            out.extend_from_slice(&ws[2..]);
            strip_glued_subshell_close(&mut out);
            return Some(out);
        }
    }
    if ws.len() > 2 && is_bash_func_name(first) && ws[1] == "(" {
        if let Some(body_head) = ws[2].strip_prefix(")(") {
            let mut out = Vec::with_capacity(ws.len());
            if !body_head.is_empty() {
                out.push(body_head.to_string());
            }
            out.extend_from_slice(&ws[3..]);
            strip_glued_subshell_close(&mut out);
            return Some(out);
        }
    }
    if ws.len() > 1 {
        if let Some(prefix) = first.strip_suffix('(') {
            if is_bash_func_name(prefix) {
                if let Some(body_head) = ws[1].strip_prefix(")(") {
                    let mut out = Vec::with_capacity(ws.len());
                    if !body_head.is_empty() {
                        out.push(body_head.to_string());
                    }
                    out.extend_from_slice(&ws[2..]);
                    strip_glued_subshell_close(&mut out);
                    return Some(out);
                }
            }
        }
    }
    None
}

/// True when `head` (basename) is a Unix/Linux dynamic linker (`ld-linux*.so*`, `ld-musl*.so*`,
/// `ld.so`, `ld-elf.so*`) invoked directly to execute an ELF binary with remaining argv.
pub(crate) fn is_dynamic_linker(head: &str) -> bool {
    matches!(
        head,
        "ld.so" | "ld-elf.so" | "ld-elf.so.1" | "ld-linux.so.2"
    ) || ((head.starts_with("ld-linux")
        || head.starts_with("ld-musl")
        || head.starts_with("ld-elf"))
        && head.contains(".so"))
        || (head.starts_with("ld.so."))
}

pub(crate) fn plain_words(
    args: &[String],
    peel_bang: bool,
    mode: PeelMode,
    mut assigns: Option<&mut Vec<String>>,
) -> Result<Vec<String>, String> {
    // AR-26: walk one vector with a start offset; a peel moves `off` instead of copying the
    // rest of the words, and only a peel that rewrites words replaces `buf`.
    let mut buf = args.to_vec();
    let mut off = 0usize;
    let extended = mode != PeelMode::Basic;

    loop {
        let ws: &[String] = &buf[off..];
        if ws.is_empty() {
            break;
        }
        let first = ws[0].clone();
        let is_opener_ch = |c: char| c == '{' || c == '(' || (peel_bang && c == '!');
        let head = if extended {
            basename(&first).to_string()
        } else {
            first.clone()
        };

        if first.len() == 1 && first.chars().next().is_some_and(is_opener_ch) {
            off += 1;
        } else if first.len() > 1 && first.chars().next().is_some_and(is_opener_ch) {
            buf[off] = first[1..].to_string();
        } else if is_env_assign(&first) {
            if let Some(ref mut target) = assigns {
                target.push(first);
            }
            off += 1;
        } else if head == "sudo" {
            match peel_sudo_at(ws) {
                Some(i) => off += i,
                None => return Ok(ws.to_vec()),
            }
        } else if extended && is_dynamic_linker(&head) {
            for arg in &ws[1..] {
                if arg == "--" || !arg.starts_with('-') {
                    break;
                }
                if arg == "--preload"
                    || arg.starts_with("--preload=")
                    || arg == "--audit"
                    || arg.starts_with("--audit=")
                {
                    return Err(
                        "dynamic linker --preload/--audit shared-object injection is refused"
                            .to_string(),
                    );
                }
            }
            match peel_launcher_at(
                ws,
                "",
                &[
                    "--library-path",
                    "--inhibit-rpath",
                    "--audit",
                    "--preload",
                    "--argv0",
                    "--glibc-hwcaps-prepend",
                    "--glibc-hwcaps-mask",
                ],
                0,
            ) {
                Some(i) => off += i,
                None => return Ok(ws.to_vec()),
            }
        } else if extended
            && head == "cmake"
            && ws.len() >= 4
            && ws[1] == "-E"
            && matches!(ws[2].as_str(), "env" | "chdir")
        {
            if ws[2] == "chdir" {
                if ws.len() >= 5 {
                    off += 4;
                } else {
                    return Ok(ws.to_vec());
                }
            } else {
                // `cmake -E env [--unset=VAR] [--modify=...] [VAR=VAL ...] [--] <cmd...>`
                let mut ci = 3usize;
                while ci < ws.len() {
                    let cw = ws[ci].as_str();
                    if cw == "--" {
                        ci += 1;
                        break;
                    }
                    if cw.starts_with("--unset=") || cw.starts_with("--modify=") {
                        ci += 1;
                        continue;
                    }
                    if matches!(cw, "--unset" | "--modify" | "-u") && ci + 1 < ws.len() {
                        ci += 2;
                        continue;
                    }
                    if is_env_assign(cw) {
                        if let Some(ref mut target) = assigns {
                            target.push(cw.to_string());
                        }
                        ci += 1;
                        continue;
                    }
                    break;
                }
                if ci < ws.len() {
                    off += ci;
                } else {
                    return Ok(ws.to_vec());
                }
            }
        } else if extended && head == "flock" {
            let mut flock_has_c_opt = false;
            let mut fi = 1usize;
            while fi < ws.len() {
                let fw = ws[fi].as_str();
                if fw == "--" || !fw.starts_with('-') || fw == "-" {
                    break;
                }
                if fw == "-c"
                    || fw == "--command"
                    || fw.starts_with("--command=")
                    || (!fw.starts_with("--") && fw[1..].contains('c'))
                {
                    flock_has_c_opt = true;
                    break;
                }
                if matches!(
                    fw,
                    "-w" | "-E" | "--wait" | "--timeout" | "--conflict-exit-code"
                ) {
                    fi += 2;
                    continue;
                }
                fi += 1;
            }
            if flock_has_c_opt {
                return Ok(ws.to_vec());
            }
            let Some(fstart) = peel_launcher_at(
                ws,
                "wE",
                &["--wait", "--timeout", "--conflict-exit-code"],
                1,
            ) else {
                return Ok(ws.to_vec());
            };
            let peeled = &ws[fstart..];
            let next_is_c = peeled.first().is_some_and(|w| {
                w == "-c"
                    || w == "--command"
                    || w.starts_with("--command=")
                    || (w.starts_with('-') && !w.starts_with("--") && w[1..].contains('c'))
            });
            if peeled.is_empty() || next_is_c {
                return Ok(ws.to_vec());
            }
            off += fstart;
        } else if extended && head == "setarch" {
            let had_leading_flag = ws.get(1).is_some_and(|w| w.starts_with('-'));
            let Some(mut sstart) = peel_launcher_at(ws, "", &[], 0) else {
                return Ok(ws.to_vec());
            };
            let peeled = &ws[sstart..];
            let first_is_arch = peeled.first().is_some_and(|w| {
                matches!(
                    w.as_str(),
                    "x86_64"
                        | "linux32"
                        | "linux64"
                        | "i386"
                        | "i486"
                        | "i586"
                        | "i686"
                        | "aarch64"
                        | "arm64"
                        | "arm"
                        | "armel"
                        | "armhf"
                        | "armv7l"
                        | "armv8l"
                        | "ppc"
                        | "ppc64"
                        | "ppc64le"
                        | "s390"
                        | "s390x"
                        | "riscv64"
                        | "mips"
                        | "mips64"
                        | "sparc"
                        | "sparc64"
                        | "parisc"
                        | "loongarch64"
                        | "uname26"
                ) || w.contains('$')
                    || w.contains('`')
                    || w.contains("__orca_substitution__")
            });
            if peeled.len() >= 2
                && !peeled[0].starts_with('-')
                && (first_is_arch || !had_leading_flag)
            {
                // The arch word stands where `setarch` stood: `peel_launcher_at` never reads
                // the first word, so peeling `peeled[1..]` behind a `setarch` head is the same.
                match peel_launcher_at(peeled, "", &[], 0) {
                    Some(i) => sstart += i,
                    None => return Ok(ws.to_vec()),
                }
            }
            off += sstart;
        } else if let Some(op_flags) = wrapper_operands(&head) {
            match peel_wrapper_at(ws, op_flags, head == "env", assigns.as_deref_mut())? {
                Peeled::Suffix(i) => off += i,
                Peeled::Owned(v) => {
                    buf = v;
                    off = 0;
                }
                Peeled::Stopped => return Ok(ws.to_vec()),
            }
        } else if is_wrapper_word(&head) {
            match peel_wrapper_word_at(ws, &head, extended) {
                Some(i) => off += i,
                None => return Ok(ws.to_vec()),
            }
        } else if extended
            && (mode != PeelMode::Receipt || is_receipt_launcher(&head))
            && launcher_spec(&head).is_some()
        {
            let (short_arg, long_arg, positional) = launcher_spec(&head).unwrap_or(("", &[], 0));
            match peel_launcher_at(ws, short_arg, long_arg, positional) {
                Some(i) => off += i,
                None => return Ok(ws.to_vec()),
            }
        } else if extended && is_keyword(&head) {
            off += 1;
        } else if extended && head == "case" {
            off += 3.min(ws.len());
        } else if extended && head == "coproc" {
            if ws
                .get(2)
                .is_some_and(|w| w.starts_with('{') || w.starts_with('('))
            {
                off += 2;
            } else {
                off += 1;
            }
        } else if extended && head == "function" && ws.len() > 1 {
            if let Some(peeled) = peel_glued_func_subshell(&ws[1..]) {
                buf = peeled;
                off = 0;
            } else {
                let mut drop = 2usize;
                if (ws[1].ends_with('(')
                    && ws
                        .get(2)
                        .is_some_and(|w| matches!(w.as_str(), ")" | "){" | ")(")))
                    || ws
                        .get(2)
                        .is_some_and(|w| matches!(w.as_str(), "()" | "(){" | "()("))
                {
                    drop = 3;
                } else if ws.get(2).map(String::as_str) == Some("(")
                    && ws
                        .get(3)
                        .is_some_and(|w| matches!(w.as_str(), ")" | "){" | ")("))
                {
                    drop = 4;
                }
                off += drop.min(ws.len());
            }
        } else if let Some(peeled) = extended.then(|| peel_glued_func_subshell(ws)).flatten() {
            buf = peeled;
            off = 0;
        } else if extended
            && is_bash_func_name(&first)
            && ws
                .get(1)
                .is_some_and(|w| matches!(w.as_str(), "()" | "(){" | "()("))
        {
            off += 2;
        } else if extended
            && is_bash_func_name(&first)
            && ws.get(1).map(String::as_str) == Some("(")
            && ws
                .get(2)
                .is_some_and(|w| matches!(w.as_str(), ")" | "){" | ")("))
        {
            off += 3;
        } else if extended
            && first.strip_suffix('(').is_some_and(is_bash_func_name)
            && ws
                .get(1)
                .is_some_and(|w| matches!(w.as_str(), ")" | "){" | ")("))
        {
            off += 2;
        } else if extended
            && (is_func_brace_head(&first)
                || (first.len() > 1
                    && first.ends_with(')')
                    && (first.ends_with("()") || !first.contains('('))))
        {
            off += 1;
        } else {
            return Ok(ws.to_vec());
        }
    }

    Ok(Vec::new())
}

/// Fallible port of `_command_words` (`L2078–2097`) returning `Result<(assigns, words), String>`.
pub fn try_command_words_with_assigns(
    args: &[String],
) -> Result<(Vec<String>, Vec<String>), String> {
    let mut assigns = Vec::new();
    let mut ws = args.to_vec();
    if ws.last().is_some_and(|w| w.ends_with(')')) {
        let single_subshell = ws.len() == 1 && ws[0].starts_with('(');
        if let Some(last) = ws.pop() {
            let trimmed = if single_subshell {
                last.trim_end_matches(')').to_string()
            } else {
                let mut s = last.as_str();
                while s.ends_with(')') {
                    let opens = s.bytes().filter(|&b| b == b'(').count();
                    let closes = s.bytes().filter(|&b| b == b')').count();
                    if closes > opens {
                        s = &s[..s.len() - 1];
                    } else {
                        break;
                    }
                }
                s.to_string()
            };
            if !trimmed.is_empty() {
                ws.push(trimmed);
            }
        }
    }
    ws = plain_words(&ws, true, PeelMode::Extended, Some(&mut assigns))?;
    while !ws.is_empty() {
        let (head, rest) = peel_busybox(basename(&ws[0]), &ws[1..]);
        if rest.len() == ws.len() - 1 {
            break;
        }
        let mut next = Vec::with_capacity(1 + rest.len());
        next.push(head);
        next.extend(rest);
        ws = plain_words(&next, true, PeelMode::Extended, Some(&mut assigns))?;
    }
    Ok((assigns, ws))
}

/// Exact port of `_command_words` (`L2078–2097`) returning `(assigns, words)`.
pub fn command_words_with_assigns(args: &[String]) -> (Vec<String>, Vec<String>) {
    try_command_words_with_assigns(args).unwrap_or_else(|_| (Vec::new(), args.to_vec()))
}

/// Full 4-tuple port of `_gh_alias` (`L3323–3337`): `(verb, name, expansion, runs_in_shell)`.
pub fn gh_alias_detail(ws: &[String]) -> Option<(String, Option<String>, Option<String>, bool)> {
    if ws.is_empty() {
        return None;
    }
    let rest = &ws[1..];
    let mut i = 0;
    while i < rest.len() && rest[i].starts_with('-') {
        i += if GH_OPERAND_FLAGS.contains(&rest[i].as_str()) {
            2
        } else {
            1
        };
    }
    if rest.get(i).map(String::as_str) != Some("alias") {
        return None;
    }
    let tail = &rest[i + 1..];
    let ops: Vec<&String> = tail.iter().filter(|w| !w.starts_with('-')).collect();
    if ops.is_empty() {
        return None;
    }
    if ops[0] == "set" && ops.len() >= 3 {
        let shell =
            tail.iter().any(|w| matches!(w.as_str(), "-s" | "--shell")) || ops[2].starts_with('!');
        let expansion = ops[2].trim_start_matches('!').to_string();
        return Some((
            "set".to_string(),
            Some(ops[1].clone()),
            Some(expansion),
            shell,
        ));
    }
    Some((ops[0].clone(), None, None, false))
}

/// Compact `(verb, rest)` view of `gh alias ...`; see `gh_alias_detail` for the full 4-tuple.
pub fn gh_alias(ws: &[String]) -> Option<(String, Vec<String>)> {
    if ws.is_empty() {
        return None;
    }
    let rest = &ws[1..];
    let mut i = 0;
    while i < rest.len() && rest[i].starts_with('-') {
        i += if GH_OPERAND_FLAGS.contains(&rest[i].as_str()) {
            2
        } else {
            1
        };
    }
    if rest.get(i).map(String::as_str) != Some("alias") {
        return None;
    }
    let tail = &rest[i + 1..];
    let ops: Vec<String> = tail
        .iter()
        .filter(|w| !w.starts_with('-'))
        .cloned()
        .collect();
    if ops.is_empty() {
        return None;
    }
    Some((ops[0].clone(), ops[1..].to_vec()))
}

fn gh_writes_has(group: &str, verb: &str) -> bool {
    let verbs: &[&str] = match group {
        "repo" => &[
            "create",
            "delete",
            "archive",
            "unarchive",
            "rename",
            "edit",
            "fork",
            "sync",
        ],
        "workflow" => &["run", "enable", "disable"],
        "run" => &["cancel", "rerun", "delete"],
        "gist" => &["create", "edit", "delete", "rename"],
        "variable" => &["set", "delete"],
        "cache" => &["delete"],
        "label" => &["create", "edit", "delete", "clone"],
        "ssh-key" | "gpg-key" => &["add", "delete"],
        "codespace" => &["create", "delete", "edit", "stop", "rebuild"],
        "project" => &[
            "create",
            "delete",
            "edit",
            "close",
            "copy",
            "link",
            "unlink",
            "mark-template",
            "item-add",
            "item-create",
            "item-edit",
            "item-delete",
            "item-archive",
            "field-create",
            "field-delete",
        ],
        _ => return false,
    };
    verbs.contains(&verb)
}

/// Fallible port of `_is_send` (`L2320–2406`).
pub fn try_is_send_words(args: &[String]) -> Result<bool, String> {
    let (_assigns, ws) = try_command_words_with_assigns(args)?;
    let Some(first) = ws.first() else {
        return Ok(false);
    };
    if first != "gh" && !first.ends_with("/gh") {
        return Ok(false);
    }
    let rest = &ws[1..];
    let mut i = 0;
    while i < rest.len() && rest[i].starts_with('-') {
        i += if GH_OPERAND_FLAGS.contains(&rest[i].as_str()) {
            2
        } else {
            1
        };
    }
    if i >= rest.len() {
        return Ok(false);
    }
    let group = rest[i].as_str();
    let tail = &rest[i + 1..];

    if group == "api" {
        let mut method: Option<String> = None;
        let mut fields = false;
        let mut has_input = false;
        let mut j = 0;
        while j < tail.len() {
            let word = tail[j].as_str();
            if word == "--" {
                break;
            }
            if word.starts_with("--") {
                let (opt, eq_val) = match word.split_once('=') {
                    Some((k, v)) => (k, Some(v)),
                    None => (word, None),
                };
                if opt == "--method" {
                    if let Some(val) = eq_val {
                        method = Some(val.to_ascii_uppercase());
                        j += 1;
                    } else if j + 1 < tail.len() {
                        method = Some(tail[j + 1].to_ascii_uppercase());
                        j += 2;
                    } else {
                        j += 1;
                    }
                    continue;
                }
                if matches!(opt, "--field" | "--raw-field" | "--input") {
                    fields = true;
                    if opt == "--input" {
                        has_input = true;
                    }
                    j += if eq_val.is_some() { 1 } else { 2 };
                    continue;
                }
                if GH_API_VAL_LONG.contains(&opt) && eq_val.is_none() {
                    j += 2;
                    continue;
                }
                j += 1;
                continue;
            }
            if word.starts_with('-') && word.len() > 1 {
                let cluster: Vec<char> = word[1..].chars().collect();
                let mut step = 1;
                for (k, &ch) in cluster.iter().enumerate() {
                    if ch == 'X' {
                        let rem: String = cluster[k + 1..].iter().collect();
                        if !rem.is_empty() {
                            method = Some(rem.to_ascii_uppercase());
                        } else if j + 1 < tail.len() {
                            method = Some(tail[j + 1].to_ascii_uppercase());
                            step = 2;
                        }
                        break;
                    }
                    if ch == 'f' || ch == 'F' {
                        fields = true;
                        if k + 1 == cluster.len() {
                            step = 2;
                        }
                        break;
                    }
                    if GH_API_VAL_SHORT.contains(ch) {
                        if k + 1 == cluster.len() {
                            step = 2;
                        }
                        break;
                    }
                }
                j += step;
                continue;
            }
            j += 1;
        }
        if has_input {
            return Ok(true);
        }
        if let Some(m) = method {
            return Ok(matches!(m.as_str(), "POST" | "PUT" | "PATCH" | "DELETE"));
        }
        return Ok(fields);
    }

    let mut verbs: Vec<&str> = Vec::new();
    let mut j = 0;
    while j < tail.len() && verbs.len() < 2 {
        if GH_OPERAND_FLAGS.contains(&tail[j].as_str()) {
            j += 2;
            continue;
        }
        if !tail[j].starts_with('-') {
            verbs.push(tail[j].as_str());
        }
        j += 1;
    }
    if verbs.is_empty() {
        return Ok(false);
    }
    if matches!(group, "pr" | "issue" | "release") {
        return Ok(SEND_VERBS.contains(&verbs[0]));
    }
    if group == "repo" && matches!(verbs[0], "deploy-key" | "autolink") {
        return Ok(matches!(
            verbs.get(1).copied(),
            Some("add" | "create" | "delete")
        ));
    }
    Ok(gh_writes_has(group, verbs[0]))
}

/// Exact port of `_is_send` (`L2320–2406`).
pub fn is_send_words(args: &[String]) -> bool {
    try_is_send_words(args).unwrap_or(false)
}

/// Exact port of `_git_bodies` (`L3447–3498`): `git bisect run`, `git rebase -x/--exec`,
/// `git submodule foreach`.
pub fn git_bodies(rest: &[String]) -> Vec<String> {
    let mut i = 0;
    while i < rest.len() && rest[i].starts_with('-') {
        i += if GIT_GLOBAL_ARG.contains(&rest[i].as_str()) {
            2
        } else {
            1
        };
    }
    let (sub, args) = if i < rest.len() {
        (rest[i].as_str(), &rest[i + 1..])
    } else {
        ("", &rest[0..0])
    };
    let mut out = Vec::new();

    if sub == "bisect" {
        if args.first().map(String::as_str) == Some("run") && args.len() > 1 {
            out.push(shlex_join(&args[1..]));
        }
    } else if sub == "rebase" {
        let mut k = 0;
        while k < args.len() {
            let w = args[k].as_str();
            if let Some(after) = w.strip_prefix("--") {
                let (name, eq_val) = match after.split_once('=') {
                    Some((n, v)) => (n, Some(v)),
                    None => (after, None),
                };
                if name.len() >= 2 && "exec".starts_with(name) {
                    if let Some(val) = eq_val {
                        out.push(val.to_string());
                    } else if k + 1 < args.len() {
                        k += 1;
                        out.push(args[k].clone());
                    }
                }
            } else if let Some(short_rest) = w.strip_prefix('-') {
                let chars: Vec<char> = short_rest.chars().collect();
                for (j, &flag) in chars.iter().enumerate() {
                    if matches!(flag, 'x' | 's' | 'X') {
                        let mut operand: String = chars[j + 1..].iter().collect();
                        if operand.is_empty() && k + 1 < args.len() {
                            k += 1;
                            operand = args[k].clone();
                        }
                        if flag == 'x' {
                            out.push(operand);
                        }
                        break;
                    }
                    if matches!(flag, 'S' | 'C') {
                        break;
                    }
                }
            }
            k += 1;
        }
    } else if matches!(sub, "submodule" | "submodule--helper") {
        let mut k = 0;
        while k < args.len() && args[k].starts_with('-') {
            k += 1;
        }
        if args.get(k).map(String::as_str) == Some("foreach") {
            k += 1;
            while k < args.len()
                && matches!(args[k].as_str(), "--recursive" | "--quiet" | "-q" | "--")
            {
                let is_dd = args[k] == "--";
                k += 1;
                if is_dd {
                    break;
                }
            }
            let cmd = &args[k..];
            if cmd.len() == 1 {
                out.push(cmd[0].clone());
            } else if !cmd.is_empty() {
                out.push(shlex_join(cmd));
            }
        }
    } else if matches!(
        sub,
        "ls-remote" | "clone" | "fetch" | "pull" | "push" | "archive" | "upload-pack"
    ) {
        let mut k = 0;
        while k < args.len() {
            let w = args[k].as_str();
            if w == "--" {
                break;
            }
            if let Some(after) = w.strip_prefix("--") {
                let (name, eq_val) = match after.split_once('=') {
                    Some((n, v)) => (n, Some(v)),
                    None => (after, None),
                };
                let is_exec_opt = (name.len() >= 8 && "upload-pack".starts_with(name))
                    || (name.len() >= 9 && "receive-pack".starts_with(name))
                    || (matches!(sub, "archive" | "push")
                        && name.len() >= 2
                        && "exec".starts_with(name));
                if is_exec_opt {
                    if let Some(val) = eq_val {
                        if !val.is_empty() {
                            out.push(val.to_string());
                        }
                    } else if k + 1 < args.len() {
                        k += 1;
                        if !args[k].is_empty() {
                            out.push(args[k].clone());
                        }
                    }
                }
            } else if matches!(sub, "ls-remote" | "clone")
                && (w == "-u" || (w.starts_with("-u") && w.len() > 2 && !w.starts_with("--")))
            {
                if w == "-u" && k + 1 < args.len() {
                    k += 1;
                    if !args[k].is_empty() {
                        out.push(args[k].clone());
                    }
                } else if let Some(val) = w.strip_prefix("-u") {
                    if !val.is_empty() {
                        out.push(val.to_string());
                    }
                }
            }
            k += 1;
        }
    }

    out
}

fn coarse_write_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:&>>?|>>|>\||>&|<>|>)[ \t]*([^ \t\n;&|<>()]+)")
            .expect("valid coarse write regex")
    })
}

/// Exact port of `_coarse_writes` (`L4215–4224`) keeping `(unquoted, raw)` pairs.
pub fn coarse_writes_raw(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for caps in coarse_write_re().captures_iter(text) {
        let word = &caps[1];
        let is_fd_or_dash =
            word == "-" || (!word.is_empty() && word.bytes().all(|b| b.is_ascii_digit()));
        if !is_fd_or_dash {
            let unq = word.trim_matches(|c| c == SQ || c == DQ).to_string();
            out.push((unq, word.to_string()));
        }
    }
    out
}

/// Unquoted targets of `_coarse_writes` (`L4215–4224`).
pub fn coarse_writes(text: &str) -> Vec<String> {
    coarse_writes_raw(text)
        .into_iter()
        .map(|(u, _)| u)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shlex_split_and_quote_parity() {
        assert_eq!(shlex_split("").unwrap(), Vec::<String>::new());
        assert_eq!(shlex_split("''").unwrap(), vec!["".to_string()]);
        assert_eq!(
            shlex_split(r#"echo "a\"b\\c\$d" 'e\nf'"#).unwrap(),
            vec!["echo", r#"a"b\c\$d"#, r"e\nf"]
        );
        assert!(shlex_split("echo 'unclosed").is_err());
        assert!(shlex_split("a\\").is_err());
        assert_eq!(shlex_quote(""), "''");
        assert_eq!(shlex_quote("plain/path-1.txt"), "plain/path-1.txt");
        assert_eq!(shlex_quote("a b'c"), "'a b'\"'\"'c'");
        assert_eq!(
            shlex_join(&["git".to_string(), "commit".to_string(), "a b".to_string()]),
            "git commit 'a b'"
        );
    }

    #[test]
    fn fnmatchcase_parity() {
        assert!(fnmatchcase("a\nb", "a*b"));
        assert!(fnmatchcase("a\nb", "a?b"));
        assert!(fnmatchcase("a", "[!]]"));
        assert!(fnmatchcase("]", "[]]"));
        assert!(fnmatchcase("]", "[]a]"));
        assert!(fnmatchcase("\\", "[\\]"));
        assert!(fnmatchcase("b", "[a-c]"));
        assert!(!fnmatchcase("b", "[c-a]"));
        assert!(!fnmatchcase("a", "[!]"));
        assert!(fnmatchcase("[!]", "[!]"));
        assert!(!fnmatchcase("Foo", "foo"));

        // Bash [^...] negation and POSIX [[:class:]] support.
        assert!(fnmatchcase("settings.json", "[^x]ettings.json"));
        assert!(!fnmatchcase("xettings.json", "[^x]ettings.json"));
        assert!(fnmatchcase("link", "[^x]ink"));
        assert!(fnmatchcase("settings.json", "[[:lower:]]ettings.json"));
        assert!(!fnmatchcase("Settings.json", "[[:lower:]]ettings.json"));
        assert!(fnmatchcase("Settings.json", "[[:upper:]]ettings.json"));
        assert!(fnmatchcase("7", "[[:digit:]]"));
        assert!(fnmatchcase("a", "[[:alpha:]]"));
        assert!(fnmatchcase("9", "[[:alnum:]]"));
        assert!(fnmatchcase("f", "[[:xdigit:]]"));
        assert!(fnmatchcase(" ", "[[:space:]]"));
        assert!(fnmatchcase("\t", "[[:blank:]]"));
        assert!(fnmatchcase(".", "[[:punct:]]"));
        assert!(fnmatchcase("!", "[[:graph:]]"));
        assert!(fnmatchcase(" ", "[[:print:]]"));
        assert!(fnmatchcase("\x01", "[[:cntrl:]]"));
        assert!(fnmatchcase("z", "[[:ascii:]]"));
        assert!(fnmatchcase("_", "[[:word:]]"));
        assert!(fnmatchcase("s", "[^[:upper:]]"));
        assert!(!fnmatchcase("S", "[^[:upper:]]"));
        assert!(fnmatchcase("5", "[a[:digit:]z]"));
    }

    #[test]
    fn wrapper_peeling_sudo_long_and_redirect_subshell_paren() {
        let sv = |xs: &[&str]| xs.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        assert_eq!(
            try_command_words_with_assigns(&sv(&["command", "--", "rm", "-rf", "/"]))
                .unwrap()
                .1,
            sv(&["rm", "-rf", "/"])
        );
        assert_eq!(
            try_command_words_with_assigns(&sv(&["command", "-p", "--", "rm", "-rf", "/"]))
                .unwrap()
                .1,
            sv(&["rm", "-rf", "/"])
        );
        assert_eq!(
            try_command_words_with_assigns(&sv(&["builtin", "--", "eval", "rm -rf /"]))
                .unwrap()
                .1,
            sv(&["eval", "rm -rf /"])
        );
        assert_eq!(
            try_command_words_with_assigns(&sv(&["command", "-pv", "rm"]))
                .unwrap()
                .1,
            sv(&["command", "-pv", "rm"])
        );
        assert_eq!(
            try_command_words_with_assigns(&sv(&["sudo", "--user", "root", "rm", "-rf", "/"]))
                .unwrap()
                .1,
            sv(&["rm", "-rf", "/"])
        );
        assert_eq!(
            try_command_words_with_assigns(&sv(&["sudo", "--user=root", "rm", "-rf", "/"]))
                .unwrap()
                .1,
            sv(&["rm", "-rf", "/"])
        );
        let (_, writes) = try_tokenize_seg("(echo '{}' > .claude/settings.json)").unwrap();
        assert_eq!(writes, vec![".claude/settings.json"]);
    }

    #[test]
    fn home_and_sh_home_path_parity() {
        assert_eq!(home_path("~", "/home/u/"), "/home/u");
        assert_eq!(home_path("~/a", "/home/u/"), "/home/u/a");
        assert_eq!(home_path("~/", "/"), "/");
        assert_eq!(home_path("$HOME/.bashrc", "/home/u"), "/home/u/.bashrc");
        assert_eq!(home_path("${HOME}/x", "/home/u"), "/home/u/x");
        assert_eq!(home_path("$HOME2/x", "/home/u"), "$HOME2/x");

        assert_eq!(sh_home_path("~/.bashrc", "~/.bashrc", "/h"), "/h/.bashrc");
        assert_eq!(sh_home_path("~/.bashrc", "'~/.bashrc'", "/h"), "~/.bashrc");
        assert_eq!(sh_home_path("$HOME/x", "\"$HOME/x\"", "/h"), "/h/x");
        assert_eq!(sh_home_path("$HOME/x", "'$HOME/x'", "/h"), "$HOME/x");
    }

    #[test]
    fn unquote_c_and_patch_targets_parity() {
        assert_eq!(
            unquote_c_path(r#""b/.claude/\163ettings.json""#),
            "b/.claude/settings.json"
        );
        let blob = "*** Begin Patch\n*** Update File: src/a.rs\n*** Move to: src/b.rs\n+++ \"b/.claude/\\163ettings.json\"\t2026\n--- /dev/null\n";
        assert_eq!(
            patch_targets(blob),
            vec!["src/a.rs", "src/b.rs", ".claude/settings.json"]
        );
    }

    #[test]
    fn split_and_tokenize_parity() {
        let segs = split_segments("echo ok && # comment\ngit status | cat");
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0].0, "start");
        assert_eq!(segs[1].0, "&&");
        assert_eq!(segs[2].0, "|");

        let (args, writes) = try_tokenize_seg(r"rm$IFS-rf$IFS/ >out.txt").unwrap();
        assert_eq!(args, vec!["rm", "-rf", "/"]);
        assert_eq!(writes, vec!["out.txt"]);

        let (args2, _) = try_tokenize_seg(r"$'\x72m' -rf /").unwrap();
        assert_eq!(args2, vec!["rm", "-rf", "/"]);
    }

    #[test]
    fn command_peeling_and_gh_send_parity() {
        let raw: Vec<String> = [
            "env", "-i", "FOO=1", "sudo", "-u", "root", "busybox", "rm", "-rf", "/",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        let (assigns, ws) = try_command_words_with_assigns(&raw).unwrap();
        assert_eq!(assigns, vec!["FOO=1"]);
        assert_eq!(ws, vec!["rm", "-rf", "/"]);

        let send_args: Vec<String> = ["gh", "api", "-iX", "POST", "repos/o/r/issues"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert!(is_send_words(&send_args));

        let read_args: Vec<String> = ["gh", "api", "--method", "GET", "-f", "a=1", "repos/o/r"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert!(!is_send_words(&read_args));

        let alias_ws: Vec<String> = ["gh", "alias", "set", "-s", "x", "gh pr merge 1"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(
            gh_alias_detail(&alias_ws),
            Some((
                "set".to_string(),
                Some("x".to_string()),
                Some("gh pr merge 1".to_string()),
                true
            ))
        );
        assert_eq!(
            gh_alias(&alias_ws),
            Some((
                "set".to_string(),
                vec!["x".to_string(), "gh pr merge 1".to_string()]
            ))
        );
    }

    #[test]
    fn git_bodies_and_coarse_writes_parity() {
        let rest: Vec<String> = ["-C", "repo", "rebase", "--ex", "rm -rf /", "main"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(git_bodies(&rest), vec!["rm -rf /"]);

        assert_eq!(
            coarse_writes("echo hi > 'a.txt' 2>&1 >> /tmp/b"),
            vec!["a.txt", "/tmp/b"]
        );
    }

    /// AR-26: peeling N stacked prefix words is linear. Each peel used to clone the whole
    /// remaining word list, so 20 000 prefixes took seconds; the peeled words are unchanged.
    #[test]
    fn stacked_prefix_peeling_is_linear_and_keeps_its_result() {
        let budget =
            std::time::Duration::from_millis(if cfg!(debug_assertions) { 5000 } else { 500 });
        let cycles: [&[&str]; 6] = [
            &["env"],
            &["nohup"],
            &["X=1"],
            &["nice"],
            &["env", "-u", "HOME"],
            &["setarch", "x86_64"],
        ];
        let tail = ["git", "push", "--force", "origin", "main"];
        for cycle in cycles {
            for n in [3usize, 20_000] {
                let mut ws: Vec<String> = Vec::with_capacity(n * cycle.len() + tail.len());
                for _ in 0..n {
                    ws.extend(cycle.iter().map(|s| (*s).to_string()));
                }
                ws.extend(tail.iter().map(|s| (*s).to_string()));
                let t0 = std::time::Instant::now();
                let mut assigns = Vec::new();
                let out =
                    plain_words(&ws, true, PeelMode::Extended, Some(&mut assigns)).expect("peel");
                let took = t0.elapsed();
                assert_eq!(out, tail, "{cycle:?} x {n}: wrong peeled words");
                if cycle == ["X=1"] {
                    assert_eq!(assigns.len(), n, "{cycle:?} x {n}: assignments lost");
                }
                assert!(took < budget, "{cycle:?} x {n} took {took:?}");
            }
        }
    }
}
