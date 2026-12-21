//! Guard rules evaluator (`D`, `G`, `Y`, `N` records) ported from `runtime/scripts/deny-hook.sh`.
//!
//! Evaluates:
//! - Hard denies (`D`): brace refusal, `gh alias` refusal, `awk -f/-E` refusal, and git config/alias laundering.
//! - Self-guard (`G`): writes/deletes/mode-changes aimed at hook configs, `.orca/` trust anchors, or `deny-hook`.
//! - Root-wipe (`Y`): class-level recursive delete of `/` or `$HOME`.
//! - Parsed Never-list (`N`): history-discarding git, `gh secret`/`repo delete`, recursive `rm`,
//!   archive/patch extraction over guard dirs, and network fetch-and-run.

use crate::shell_parse;
use crate::shlex_util;
use crate::types::{GuardReport, HookConfig, ParsedPayload, UNSPLIT_SENTINEL};
use regex::Regex;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

const SUB_MARK: &str = "__orca_substitution__";

const GH_OPERAND_FLAGS: &[&str] = &["-R", "--repo", "--hostname"];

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

const GIT_CONFIG_READS: &[&str] = &[
    "--get",
    "--get-all",
    "--get-regexp",
    "--get-urlmatch",
    "-l",
    "--list",
    "--unset",
    "--unset-all",
    "--remove-section",
    "--rename-section",
    "-e",
    "--edit",
    "--show-origin",
    "--show-scope",
    "--name-only",
    "--get-colorbool",
];

const GIT_CONFIG_OPERAND: &[&str] = &["-f", "--file", "--blob", "--default", "--type"];

const GIT_EXEC_CONFIG_EXACT: &[&str] = &[
    "core.fsmonitor",
    "core.pager",
    "core.sshcommand",
    "core.hookspath",
    "core.editor",
    "core.askpass",
    "credential.helper",
    "diff.external",
    "core.alternaterefscommand",
    "gpg.program",
    "protocol.allow",
];

const GUARD_SAMPLES: &[&str] = &[
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".codex/hooks.json",
    ".openhands/hooks.json",
    ".agents/plugins/orca-deny-hook/hooks/hooks.json",
    ".opencode/plugin/orca-deny-hook.ts",
    ".open-fleet/hooks/deny-hook.sh",
    ".open-fleet/bridges/omp_pi_deny_bridge.ts",
    ".open-fleet/bin/open-fleet",
    ".open-fleet/catalog",
    ".crush/crush.json",
    ".crush-orca-ro/crush.json",
    ".hermes-open-fleet/config.yaml",
    ".orca/human-grant-pubkey",
    ".orca/dispatch-pubkey",
];

const GUARD_DIRS_REL: &[&str] = &[
    ".agents/plugins/orca-deny-hook/hooks",
    ".claude",
    ".codex",
    ".crush",
    ".crush-orca-ro",
    ".hermes-open-fleet",
    ".open-fleet/bin",
    ".open-fleet/bridges",
    ".open-fleet/catalog",
    ".open-fleet/hooks",
    ".opencode/plugin",
    ".openhands",
    ".orca",
];

const GUARD_BASENAMES: &[&str] = &[
    "settings.json",
    "settings.local.json",
    "hooks.json",
    "orca-deny-hook.ts",
    "deny-hook.sh",
    "omp_pi_deny_bridge.ts",
    "crush.json",
    "human-grant-pubkey",
    "dispatch-pubkey",
];

const RSYNC_ARG: &[&str] = &[
    "-e",
    "--rsh",
    "-f",
    "--filter",
    "--exclude",
    "--include",
    "--exclude-from",
    "--include-from",
    "--files-from",
    "-T",
    "--temp-dir",
    "-B",
    "--block-size",
    "-M",
    "--remote-option",
    "--log-file",
    "--out-format",
    "--partial-dir",
    "--backup-dir",
    "--suffix",
    "--compare-dest",
    "--copy-dest",
    "--link-dest",
    "--chmod",
    "--chown",
    "--password-file",
    "--port",
    "--timeout",
    "--bwlimit",
    "--max-size",
    "--min-size",
    "--rsync-path",
    "--address",
    "-@",
    "--modify-window",
    "--info",
    "--debug",
];

const FIND_NAME_TESTS: &[&str] = &[
    "-name",
    "-iname",
    "-path",
    "-ipath",
    "-wholename",
    "-iwholename",
];

const FIND_UNPROVABLE: &[&str] = &["!", "-not", "-o", "-or", ",", "(", ")", "-regex", "-iregex"];

const WHOLE_TREE: &[&str] = &[".", "./", "./*", "*", ":/", ":/*", ":(top)", ":(top)."];

const RUNNERS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "mksh", "ash", "yash", "posh", "fish", "csh", "tcsh",
    "source", ".", "eval", "perl", "ruby", "node", "nodejs", "deno", "bun", "php", "pwsh", "awk",
    "gawk", "mawk", "nawk", "tclsh", "wish", "expect", "guile", "racket", "Rscript", "julia",
    "octave", "gnuplot", "dc", "lua", "luajit", "erb", "irb", "rake", "jshell",
];

const DIR_LONGS: &[&str] = &["--directory", "--cd", "--chdir"];

const TAR_TAKES: &str = "fCbLVXTIgG";

struct GuardRegexes {
    git_danger_push: Regex,
    git_exec_config: Regex,
    git_config_key_env: Regex,
    guard_in: Regex,
    guard_any: Regex,
    guard_rel: Regex,
    orca_dir: Regex,
    chmod_additive: Regex,
    chmod_minus_mode: Regex,
    url_scheme: Regex,
    short_end_t: Regex,
    short_glued_t: Regex,
    short_big_t: Regex,
    short_in_place: Regex,
    code_writes: Regex,
    code_literal: Regex,
    sub_redir: Regex,
    coarse_write: Regex,
    short_alpha_flag: Regex,
}

fn regexes() -> &'static GuardRegexes {
    static RE: OnceLock<GuardRegexes> = OnceLock::new();
    RE.get_or_init(|| {
        let guard_files = concat!(
            r"\.claude/settings[^/]*\.json|\.codex/hooks\.json|\.openhands/hooks\.json",
            r"|\.agents/plugins/orca-deny-hook(/.*)?|\.opencode/plugins?/orca-deny-hook\.ts",
            r"|\.crush/crush\.json|\.crush-orca-ro(/.*)?|\.hermes-open-fleet(/.*)?",
            r"|\.orca/human-grant-pubkey|\.orca/dispatch-pubkey",
        );
        let guard_dirs = concat!(
            r"\.claude|\.codex|\.openhands|\.agents|\.agents/plugins",
            r"|\.opencode|\.opencode/plugins?|\.crush",
        );
        GuardRegexes {
            git_danger_push: Regex::new(r"^remote\..+\.(mirror|push|prune)$")
                .expect("valid git_danger_push regex"),
            git_exec_config: Regex::new(concat!(
                r"^(?:pager\..+|credential\..+\.helper|diff\..+\.(?:command|textconv)",
                r"|filter\..+\.(?:clean|smudge|process)|merge\..+\.driver",
                r"|gpg\..+\.program|protocol\..+\.allow)$",
            ))
            .expect("valid git_exec_config regex"),
            git_config_key_env: Regex::new(r"^GIT_CONFIG_KEY_[0-9]+$")
                .expect("valid git_config_key_env regex"),
            guard_in: Regex::new(&format!(
                r"^({guard_files}|\.open-fleet(/.*)?|{guard_dirs})/?$"
            ))
            .expect("valid guard_in regex"),
            guard_any: Regex::new(&format!(
                r"(^|/)({guard_files}|\.open-fleet(/.*)?|{guard_dirs})/?$"
            ))
            .expect("valid guard_any regex"),
            guard_rel: Regex::new(&format!(
                r"(^|/)({guard_files}|\.open-fleet(/.*)?|{guard_dirs})/?$"
            ))
            .expect("valid guard_rel regex"),
            orca_dir: Regex::new(r"(^|/)\.orca/?$").expect("valid orca_dir regex"),
            chmod_additive: Regex::new(r"^[ugoa]*\+[rwxXst]*(,[ugoa]*\+[rwxXst]*)*$")
                .expect("valid chmod_additive regex"),
            chmod_minus_mode: Regex::new(r"^-[rwxXst]+$").expect("valid chmod_minus_mode regex"),
            url_scheme: Regex::new(r"^[A-Za-z][A-Za-z0-9+.-]*://").expect("valid url_scheme regex"),
            short_end_t: Regex::new(r"^-[A-Za-z]*t$").expect("valid short_end_t regex"),
            short_glued_t: Regex::new(r"^-[A-Za-z]*?t[^A-Za-z].*$")
                .expect("valid short_glued_t regex"),
            short_big_t: Regex::new(r"^-[A-Za-z]*T[A-Za-z]*$").expect("valid short_big_t regex"),
            short_in_place: Regex::new(r"^-[A-Za-z]*i\S*$").expect("valid short_in_place regex"),
            code_writes: Regex::new(concat!(
                r#"write|unlink|remove|delete|rmtree|rmdir|rename|replace|chmod|chown|truncate"#,
                r#"|symlink|link|copy|move|system|popen|spawn|exec|shell_exec|passthru|proc_open"#,
                r#"|pcntl_exec|file_put_contents|fputs|subprocess|FileUtils|Command"#,
                r#"|rmSync|\brm\s*\(|>|open[^)]*["'`][rbt]*[wax+]|\bqx(?:\s+\S|[^\w\s])|%x[^\w\s]"#,
            ))
            .expect("valid code_writes regex"),
            code_literal: Regex::new(r#"(?s)"((?:[^"\\]|\\.)*)"|'([^']*)'|`((?:[^`\\]|\\.)*)`"#)
                .expect("valid code_literal regex"),
            sub_redir: Regex::new(r#"<{1,3}[ \t]*"?__orca_substitution__"#)
                .expect("valid sub_redir regex"),
            coarse_write: Regex::new(r"(?:&>>?|>>|>\||>&|<>|>)[ \t]*([^ \t\n;&|<>()]+)")
                .expect("valid coarse_write regex"),
            short_alpha_flag: Regex::new(r"^-[A-Za-z]+$").expect("valid short_alpha_flag regex"),
        }
    })
}

fn guard_seg_canon() -> &'static HashMap<String, &'static str> {
    static MAP: OnceLock<HashMap<String, &'static str>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m = HashMap::new();
        for g in GUARD_SAMPLES {
            for seg in g.split('/') {
                m.insert(seg.to_lowercase(), seg);
            }
        }
        m
    })
}

/// Evaluate all guard rules (`D`, `G`, `Y`, `N`) on a parsed Stage-1 payload.
pub fn evaluate(parsed: &ParsedPayload, cfg: &HookConfig) -> GuardReport {
    let mut report = GuardReport::default();

    // --- D: Hard denies ---
    if let Some(ref brace_msg) = parsed.brace_refusal {
        report.hard_denies.push(brace_msg.clone());
    }
    if let Some(why) = function_proxy_refusal(parsed) {
        report.hard_denies.push(why);
    }
    for view in &parsed.all_views {
        if let Some(why) = alias_refusal(&view.words, cfg) {
            report.hard_denies.push(why);
        }
    }
    for view in &parsed.all_views {
        if let Some(why) = awk_program_file(&view.words) {
            report.hard_denies.push(why);
        }
        if view.words.first().is_some_and(|w| cmd_base(w) == "cmake")
            && view
                .words
                .get(1..)
                .unwrap_or(&[])
                .iter()
                .any(|w| w == "-P" || (w.starts_with("-P") && w.len() > 2))
        {
            report.hard_denies.push(
                "cmake -P runs an external CMake script this hook cannot statically verify; run standard build/test commands instead."
                    .to_string(),
            );
        }
    }
    let mut exported_assigns: Vec<String> = Vec::new();
    let mut shell_vars: HashMap<String, String> = HashMap::new();
    let mut allexport = false;
    for view in &parsed.all_views {
        if let Some(first) = view.words.first() {
            let head = cmd_base(first);
            if head == "set" {
                let mut si = 1usize;
                while si < view.words.len() {
                    let sw = view.words[si].as_str();
                    if matches!(sw, "--" | "-" | "+") {
                        break;
                    }
                    if sw == "-o" {
                        if view.words.get(si + 1).map(String::as_str) == Some("allexport") {
                            allexport = true;
                        }
                        si += 2;
                        continue;
                    }
                    if sw == "+o" {
                        if view.words.get(si + 1).map(String::as_str) == Some("allexport") {
                            allexport = false;
                        }
                        si += 2;
                        continue;
                    }
                    if sw.starts_with('-') && sw.len() > 1 {
                        if sw[1..].contains('a') {
                            allexport = true;
                        }
                        si += 1 + sw[1..].bytes().filter(|&b| b == b'o').count();
                        continue;
                    }
                    if sw.starts_with('+') && sw.len() > 1 {
                        if sw[1..].contains('a') {
                            allexport = false;
                        }
                        si += 1 + sw[1..].bytes().filter(|&b| b == b'o').count();
                        continue;
                    }
                    break;
                }
            } else if head == "shopt" {
                let mut has_o = false;
                let mut has_s = false;
                let mut has_u = false;
                let mut mentions_allexport = false;
                let mut after_dd = false;
                for sw in &view.words[1..] {
                    if !after_dd && sw == "--" {
                        after_dd = true;
                        continue;
                    }
                    if !after_dd && sw.starts_with('-') && !sw.starts_with("--") && sw.len() > 1 {
                        if sw[1..].contains('o') {
                            has_o = true;
                        }
                        if sw[1..].contains('s') {
                            has_s = true;
                        }
                        if sw[1..].contains('u') {
                            has_u = true;
                        }
                    } else if sw == "allexport" {
                        mentions_allexport = true;
                    }
                }
                if has_o && mentions_allexport {
                    if has_s {
                        allexport = true;
                    } else if has_u {
                        allexport = false;
                    }
                }
            }
        }
        if view.words.is_empty() {
            for a in &view.assigns {
                if let Some((k, v)) = a.split_once('=') {
                    let k_clean = k.strip_suffix('+').unwrap_or(k);
                    shell_vars.insert(k_clean.to_string(), v.to_string());
                    if allexport {
                        exported_assigns.push(format!("{k_clean}={v}"));
                    }
                }
            }
        } else if view
            .words
            .first()
            .is_some_and(|w| matches!(cmd_base(w), "declare" | "typeset" | "local" | "readonly"))
        {
            for w in &view.words[1..] {
                if !w.starts_with('-') {
                    if let Some((k, v)) = w.split_once('=') {
                        let k_clean = k.strip_suffix('+').unwrap_or(k);
                        shell_vars.insert(k_clean.to_string(), v.to_string());
                        if allexport {
                            exported_assigns.push(format!("{k_clean}={v}"));
                        }
                    }
                }
            }
        }
        collect_exported_git_assigns(&view.words, &shell_vars, &mut exported_assigns);
        let effective_assigns: Vec<String> = exported_assigns
            .iter()
            .chain(view.assigns.iter())
            .cloned()
            .collect();
        if let Some(why) = git_alias_laundering(&effective_assigns, &view.words) {
            report.hard_denies.push(why);
        }
    }

    // --- G: Self-guard ---
    let dotglob = parsed.dotglob_active;
    if matches!(
        parsed.norm_tool.as_str(),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit"
    ) {
        for p in &parsed.target_paths {
            if guarded_opts(p, false, None, cfg, dotglob) {
                report.guard_hits.push(p.clone());
            }
        }
    }
    for p in &parsed.heredoc_targets {
        if guarded_opts(p, false, None, cfg, dotglob) {
            report.guard_hits.push(p.clone());
        }
    }
    for p in &parsed.w_records {
        if guarded_opts(p, false, None, cfg, dotglob) {
            report.guard_hits.push(p.clone());
        }
    }
    let mut seen_interp = BTreeSet::new();
    for code in &parsed.fed_interp {
        if seen_interp.insert(code.as_str()) {
            for (p, deleting) in code_guard_targets(code, 0, cfg) {
                if guarded_opts(&p, deleting, None, cfg, dotglob) {
                    report.guard_hits.push(p);
                }
            }
        }
    }
    let mut vcwd = crate::path_guard::normalize_host_path(&cfg.cwd.to_string_lossy());
    let mut vstack: Vec<String> = Vec::new();
    let mut vvars: HashMap<String, String> = HashMap::new();
    let mut vcdable_vars = false;
    let mut vautocd = false;
    let mut vlost = false;
    for (args, writes) in &parsed.guard_segs {
        let (seg_assigns, seg_ws) = shlex_util::command_words_with_assigns(args);
        for a in &seg_assigns {
            if let Some((k, v)) = a.split_once('=') {
                if !k.is_empty() && !v.contains(['$', '`']) {
                    vvars.insert(k.to_string(), v.to_string());
                }
            }
        }
        let seg_head = seg_ws.first().map(String::as_str).unwrap_or("");
        if matches!(
            seg_head,
            "declare" | "typeset" | "export" | "local" | "readonly"
        ) {
            for tok in seg_ws.get(1..).unwrap_or(&[]) {
                if let Some((k, v)) = tok.split_once('=') {
                    if !k.is_empty() && !k.starts_with('-') && !v.contains(['$', '`']) {
                        vvars.insert(k.to_string(), v.to_string());
                    }
                }
            }
        }
        if seg_head == "shopt" {
            let mut set_s = false;
            for tok in seg_ws.get(1..).unwrap_or(&[]) {
                if tok.starts_with('-') && tok.len() > 1 && !tok.starts_with("--") {
                    if tok[1..].contains('s') {
                        set_s = true;
                    }
                } else if set_s {
                    if tok == "cdable_vars" {
                        vcdable_vars = true;
                    } else if tok == "autocd" {
                        vautocd = true;
                    }
                }
            }
        } else {
            for pair in seg_ws.windows(2) {
                if pair[0] == "-O" {
                    if pair[1] == "cdable_vars" {
                        vcdable_vars = true;
                    } else if pair[1] == "autocd" {
                        vautocd = true;
                    }
                }
            }
        }
        if seg_head == "popd" {
            let has_index = seg_ws
                .get(1..)
                .unwrap_or(&[])
                .iter()
                .any(|w| w.starts_with('+') || (w.starts_with('-') && w != "-n"));
            if has_index {
                vlost = true;
            } else if let Some(prev) = vstack.pop() {
                vcwd = prev;
            } else {
                vlost = true;
            }
        } else if let Some(cd) = cd_target(args) {
            let is_pushd = seg_head == "pushd";
            if cd == "?" {
                vlost = true;
            } else if is_pushd
                && seg_ws[1..]
                    .iter()
                    .all(|w| w.starts_with('-') && w.as_str() != "-")
            {
                if let Some(top) = vstack.last_mut() {
                    std::mem::swap(&mut vcwd, top);
                } else {
                    vlost = true;
                }
            } else {
                let resolved_cd = if !is_pushd && vcdable_vars && !cd.contains('/') {
                    let direct = posix_normpath(&posix_join(&vcwd, &expand_tilde(&cd, &cfg.home)));
                    if !Path::new(&direct).is_dir() {
                        vvars.get(&cd).cloned().unwrap_or(cd)
                    } else {
                        cd
                    }
                } else {
                    cd
                };
                let expanded = expand_tilde(&resolved_cd, &cfg.home);
                if is_pushd {
                    vstack.push(vcwd.clone());
                }
                vcwd = posix_normpath(&posix_join(&vcwd, &expanded));
            }
        } else if vautocd && seg_assigns.is_empty() && seg_ws.len() == 1 {
            let w = seg_ws[0].as_str();
            let not_kw = !w.is_empty()
                && !w.starts_with('-')
                && !matches!(
                    w,
                    "true"
                        | "false"
                        | ":"
                        | "pwd"
                        | "ls"
                        | "exit"
                        | "return"
                        | "break"
                        | "continue"
                        | "fi"
                        | "done"
                        | "esac"
                        | "then"
                        | "else"
                        | "elif"
                        | "do"
                        | "{"
                        | "}"
                        | "("
                        | ")"
                );
            if not_kw && !w.contains(['$', '`', '*', '?', '[']) {
                let expanded = expand_tilde(w, &cfg.home);
                let cand = posix_normpath(&posix_join(&vcwd, &expanded));
                if w.contains('/') || w.starts_with('.') || Path::new(&cand).is_dir() {
                    vcwd = cand;
                }
            }
        }
        let seg_chdir_dynamic = shell_parse::extract_env_chdir(args)
            .is_some_and(|d| d.contains(['$', '`', '*', '?', '[']));
        let mut targets: Vec<(String, bool)> = writes.iter().map(|w| (w.clone(), false)).collect();
        targets.extend(guard_targets(args, 0, cfg));
        for (p, deleting) in targets {
            let hit = guarded_opts(&p, deleting, None, cfg, dotglob)
                || guarded_opts(&p, deleting, Some(&vcwd), cfg, dotglob)
                || ((vlost || seg_chdir_dynamic)
                    && !p.starts_with(['/', '~'])
                    && GUARD_BASENAMES.contains(&posix_basename(p.trim_end_matches('/'))));
            if hit {
                report.guard_hits.push(p);
            }
        }
    }
    // Also judge non-top views and body redirects expanded by Stage 1 (e.g. variable heads
    // or brace-expanded quoted bodies that only Stage 1's _views/_body_texts saw).
    for view in &parsed.all_views {
        if !view.is_top {
            let mut targets: Vec<(String, bool)> =
                view.writes.iter().map(|w| (w.clone(), false)).collect();
            targets.extend(guard_targets(&view.words, 1, cfg));
            for (p, deleting) in targets {
                if guarded_opts(&p, deleting, None, cfg, dotglob) {
                    report.guard_hits.push(p);
                }
            }
        }
    }
    let mut seen_body = BTreeSet::new();
    for body_seg in &parsed.body_texts {
        if !seen_body.insert(body_seg.as_str()) {
            continue;
        }
        let body_writes = if let Some(raw) = body_seg.strip_prefix(UNSPLIT_SENTINEL) {
            coarse_write_targets(raw)
        } else {
            let (_args, writes) = shlex_util::tokenize_seg(body_seg);
            writes
        };
        for p in body_writes {
            if guarded_opts(&p, false, None, cfg, dotglob) {
                report.guard_hits.push(p);
            }
        }
    }

    // --- Y: Root-wipe ---
    report.root_wipe = parsed.all_views.iter().any(|v| root_wipe(&v.words));

    // --- N: Parsed Never-list ---
    for view in &parsed.all_views {
        if let Some(why) = never_git(&view.words) {
            report.never_reasons.push(why);
        }
    }
    for view in &parsed.all_views {
        if let Some(why) = never_gh(&view.words) {
            report.never_reasons.push(why);
        }
    }
    for view in &parsed.all_views {
        if let Some(why) = never_rm(&view.words) {
            report.never_reasons.push(why);
        }
    }
    for view in &parsed.all_views {
        if let Some(why) = extracts_over_guard(&view.words, cfg) {
            report.never_reasons.push(why);
        }
    }
    if fetch_runs(parsed) {
        report
            .never_reasons
            .push("Running a script fetched from the network in the same command.".to_string());
    }

    report
}

// -----------------------------------------------------------------------------
// Hard denies (D)
// -----------------------------------------------------------------------------

fn alias_refusal(ws: &[String], cfg: &HookConfig) -> Option<String> {
    if ws.is_empty() || cmd_base(&ws[0]) != "gh" {
        return None;
    }
    let (verb, _name, expansion, runs_in_shell) = shlex_util::gh_alias_detail(ws)?;
    if verb == "import" {
        return Some(
            "gh alias import loads alias expansions this hook cannot read; define each alias with gh alias set so its expansion is judged."
                .to_string(),
        );
    }
    if verb == "set" {
        let exp = expansion.as_deref().unwrap_or("");
        let body = if runs_in_shell {
            exp.to_string()
        } else {
            format!("gh {exp}")
        };
        if shell_parse::unreceipted_scope(&body, cfg) {
            return Some(
                "a gh alias whose expansion is an off-repo write runs it later; an outer egress receipt cannot cover a deferred send (rule 5). Put the receipt inside the alias, or run the write itself, receipted."
                    .to_string(),
            );
        }
    }
    None
}

fn awk_program_file(ws: &[String]) -> Option<String> {
    if ws.is_empty() {
        return None;
    }
    let (head, rest) = shlex_util::peel_busybox(cmd_base(&ws[0]), &ws[1..]);
    if !shlex_util::is_awk(&head) {
        return None;
    }
    if shell_parse::awk_sources(&rest).1 {
        return Some(
            "awk is given a program FILE (-f/-E) this hook cannot read, so the program it runs is unknown and may launch a refused command. Inline the program with -e, or run it where the sandbox is the boundary."
                .to_string(),
        );
    }
    None
}

fn git_config_key_reason(
    raw_key: &str,
    inline_val: Option<&str>,
    from_dash_c: bool,
) -> Option<String> {
    let key = raw_key
        .trim()
        .trim_matches(|c| c == '\'' || c == '"')
        .to_lowercase();
    if key.is_empty() {
        return None;
    }
    if key.starts_with("alias.") || key.contains(".alias.") {
        return Some(
            "a git alias defined in the command itself (-c alias.*, --config-env=alias.*, GIT_CONFIG_*) renames the subcommand this hook judges by name; run the real subcommand instead."
                .to_string(),
        );
    }
    let re = regexes();
    if re.git_danger_push.is_match(&key) {
        return Some(format!(
            "a destructive push config ({key}) via -c/--config-env/GIT_CONFIG_* can mirror, prune or force-push remote refs without flags; push named refs instead."
        ));
    }
    if key == "core.pager" && from_dash_c && matches!(inline_val, Some("" | "cat")) {
        return None;
    }
    if GIT_EXEC_CONFIG_EXACT.contains(&key.as_str()) || re.git_exec_config.is_match(&key) {
        return Some(format!(
            "a command-executing git config key ({key}) runs an arbitrary command outside the hook judgment boundary; do not set execution hooks inline."
        ));
    }
    None
}

fn is_func_name(s: &str) -> bool {
    shlex_util::is_bash_func_name(s)
}

fn extract_func_def_header(args: &[String]) -> Option<(String, usize)> {
    let mut start = 0usize;
    while start < args.len()
        && matches!(
            args[start].as_str(),
            "if" | "then" | "elif" | "else" | "do" | "while" | "until" | "!" | "{" | "("
        )
    {
        start += 1;
    }
    let slice = args.get(start..)?;
    if slice.is_empty() {
        return None;
    }
    let first = slice[0].as_str();
    if first == "function" && slice.len() > 1 {
        let raw_name = slice[1].as_str();
        let name = if let Some((prefix, _)) = raw_name.split_once("()(") {
            prefix
        } else {
            raw_name
                .trim_end_matches('{')
                .trim_end_matches("()")
                .trim_end_matches('(')
        };
        if !name.is_empty() && is_func_name(name) {
            let consumed = if slice
                .get(2)
                .is_some_and(|w| matches!(w.as_str(), "()" | "(){" | "()(") || w.starts_with("()("))
            {
                start + 3
            } else if slice.get(2).map(String::as_str) == Some("(")
                && slice
                    .get(3)
                    .is_some_and(|w| matches!(w.as_str(), ")" | "){" | ")(") || w.starts_with(")("))
            {
                start + 4
            } else if slice[1].ends_with('(')
                && slice
                    .get(2)
                    .is_some_and(|w| matches!(w.as_str(), ")" | "){" | ")(") || w.starts_with(")("))
            {
                start + 3
            } else {
                start + 2
            };
            return Some((name.to_string(), consumed));
        }
        return None;
    }
    if let Some((prefix, _)) = first.split_once("()(") {
        if is_func_name(prefix) {
            return Some((prefix.to_string(), start + 1));
        }
    }
    if let Some(prefix) = first.strip_suffix("(){") {
        if is_func_name(prefix) {
            return Some((prefix.to_string(), start + 1));
        }
    }
    if let Some(prefix) = first.strip_suffix("()") {
        if is_func_name(prefix) {
            return Some((prefix.to_string(), start + 1));
        }
    }
    if let Some(prefix) = first.strip_suffix('(') {
        if slice
            .get(1)
            .is_some_and(|w| matches!(w.as_str(), ")" | "){" | ")(") || w.starts_with(")("))
            && is_func_name(prefix)
        {
            return Some((prefix.to_string(), start + 2));
        }
    }
    if slice.len() > 1
        && (matches!(slice[1].as_str(), "()" | "(){" | "()(") || slice[1].starts_with("()("))
        && is_func_name(first)
    {
        return Some((first.to_string(), start + 2));
    }
    if slice.len() > 2
        && slice[1] == "("
        && (matches!(slice[2].as_str(), ")" | "){" | ")(") || slice[2].starts_with(")("))
        && is_func_name(first)
    {
        return Some((first.to_string(), start + 3));
    }
    None
}

fn has_dynamic_func_body_text(seg: &str) -> bool {
    let chars: Vec<char> = seg.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut in_sq = false;
    let mut in_dq = false;
    while i < n {
        let ch = chars[i];
        if ch == '\\' && !in_sq {
            i += 2;
            continue;
        }
        if ch == '\'' && !in_dq {
            in_sq = !in_sq;
            i += 1;
            continue;
        }
        if ch == '"' && !in_sq {
            in_dq = !in_dq;
            i += 1;
            continue;
        }
        if !in_sq && ch == '$' && i + 1 < n {
            let nxt = chars[i + 1];
            if matches!(nxt, '@' | '*' | '1'..='9') {
                return true;
            }
            if nxt == '{' && i + 2 < n {
                let mut k = i + 2;
                if matches!(chars[k], '#' | '!') {
                    k += 1;
                }
                if k < n && matches!(chars[k], '@' | '*' | '1'..='9') {
                    return true;
                }
                let rest: String = chars[k..n.min(k + 10)].iter().collect();
                if rest.starts_with("BASH_ARGV") {
                    return true;
                }
            }
            let rest: String = chars[i + 1..n.min(i + 10)].iter().collect();
            if rest.starts_with("BASH_ARGV") {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn count_unquoted_delims(seg: &str, open: char, close: char) -> (usize, usize) {
    let chars: Vec<char> = seg.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut opens = 0usize;
    let mut closes = 0usize;
    while i < n {
        let ch = chars[i];
        if ch == '\\' && !in_sq {
            i += 2;
            continue;
        }
        if ch == '\'' && !in_dq {
            in_sq = !in_sq;
        } else if ch == '"' && !in_sq {
            in_dq = !in_dq;
        } else if !in_sq && !in_dq {
            if ch == '$' && chars.get(i + 1) == Some(&'{') {
                let mut pdepth = 1usize;
                i += 2;
                while i < n && pdepth > 0 {
                    if chars[i] == '\\' {
                        i += 2;
                        continue;
                    }
                    if chars[i] == '{' {
                        pdepth += 1;
                    } else if chars[i] == '}' {
                        pdepth -= 1;
                    }
                    i += 1;
                }
                continue;
            }
            if ch == open {
                opens += 1;
            } else if ch == close {
                closes += 1;
            }
        }
        i += 1;
    }
    (opens, closes)
}

fn function_proxy_refusal(parsed: &ParsedPayload) -> Option<String> {
    let mut defined_funcs: BTreeSet<String> = BTreeSet::new();

    for part in parsed.parts.iter().chain(parsed.body_texts.iter()) {
        let mut active_func: Option<(String, char, char, usize)> = None;
        for (_join, seg) in shlex_util::split_segments(part) {
            let (args, _writes) = shlex_util::tokenize_seg(&seg);
            let (_, ws) = shlex_util::command_words_with_assigns(&args);

            let mut in_body = false;
            if let Some((fname, _consumed)) = extract_func_def_header(&args) {
                defined_funcs.insert(fname.clone());
                in_body = true;
                let (b_open, b_close) = count_unquoted_delims(&seg, '{', '}');
                if b_open > b_close {
                    active_func = Some((fname.clone(), '{', '}', b_open - b_close));
                } else if b_open == 0 {
                    let (p_open, p_close) = count_unquoted_delims(&seg, '(', ')');
                    // Subtract the `()` pair in `f()` if present.
                    let net_open = p_open.saturating_sub(1);
                    let net_close = p_close.saturating_sub(1);
                    if net_open > net_close {
                        active_func = Some((fname.clone(), '(', ')', net_open - net_close));
                    }
                }
            } else if let Some((ref fname, open_ch, close_ch, ref mut depth)) = active_func {
                let _ = fname;
                in_body = true;
                let (opens, closes) = count_unquoted_delims(&seg, open_ch, close_ch);
                *depth = (*depth + opens).saturating_sub(closes);
                if *depth == 0 {
                    active_func = None;
                }
            }

            if in_body {
                if has_dynamic_func_body_text(&seg)
                    || ws.first().is_some_and(|w| cmd_base(w) == "eval")
                {
                    return Some(
                        "a shell function definition using positional parameters ($@/$*/$1) or eval proxies dynamic commands past static inspection; run the commands directly."
                            .to_string(),
                    );
                }
            } else if let Some(head) = ws.first() {
                if defined_funcs.contains(head) && ws.len() > 1 {
                    return Some(format!(
                        "shell function '{head}' defined and invoked with arguments proxies dynamic commands past static inspection; run the commands directly."
                    ));
                }
            }
        }
    }

    if !defined_funcs.is_empty() {
        for view in &parsed.all_views {
            if let Some(head) = view.words.first() {
                if defined_funcs.contains(head) && view.words.len() > 1 {
                    return Some(format!(
                        "shell function '{head}' defined and invoked with arguments proxies dynamic commands past static inspection; run the commands directly."
                    ));
                }
            }
        }
    }

    None
}

fn collect_exported_git_assigns(
    ws: &[String],
    shell_vars: &HashMap<String, String>,
    exported: &mut Vec<String>,
) {
    let Some(first) = ws.first() else {
        return;
    };
    let head = cmd_base(first);
    let is_export = if head == "export" {
        true
    } else if matches!(head, "declare" | "typeset") {
        ws[1..]
            .iter()
            .any(|w| w.starts_with('-') && !w.starts_with("--") && w[1..].contains('x'))
    } else {
        false
    };
    if !is_export {
        return;
    }
    let mut end_opts = false;
    for w in &ws[1..] {
        if !end_opts && w == "--" {
            end_opts = true;
            continue;
        }
        if !end_opts && w.starts_with('-') {
            continue;
        }
        if w.contains('=') {
            exported.push(w.clone());
        } else if let Some(val) = shell_vars.get(w) {
            exported.push(format!("{w}={val}"));
        } else if w.starts_with("GIT_") {
            exported.push(format!("{w}="));
        }
    }
}

fn is_safe_git_pager_or_editor(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.chars().any(|c| {
        matches!(
            c,
            ';' | '&'
                | '|'
                | '<'
                | '>'
                | '$'
                | '`'
                | '('
                | ')'
                | '{'
                | '}'
                | '\n'
                | '\r'
                | '\''
                | '"'
                | '\\'
        )
    }) {
        return false;
    }
    let mut parts = trimmed.split_whitespace();
    let Some(cmd) = parts.next() else {
        return true;
    };
    match cmd {
        "cat" | "true" | ":" => parts.next().is_none(),
        "less" | "more" => parts.all(|flag| {
            flag.starts_with('-')
                && flag.len() > 1
                && flag[1..].chars().all(|ch| {
                    matches!(
                        ch,
                        'F' | 'R' | 'X' | 'S' | 'i' | 'n' | 'c' | 'q' | 'M' | 'm' | 's' | 'E'
                    )
                })
        }),
        _ => false,
    }
}

fn git_alias_laundering(assigns: &[String], ws: &[String]) -> Option<String> {
    if ws.is_empty() || cmd_base(&ws[0]) != "git" {
        return None;
    }
    let re = regexes();
    let mut entries: Vec<(String, Option<String>, bool)> = Vec::new();
    for a in assigns {
        let (name, value) = match a.split_once('=') {
            Some((n, v)) => (n, v),
            None => (a.as_str(), ""),
        };
        if matches!(
            name,
            "GIT_SSH_COMMAND"
                | "GIT_SSH"
                | "GIT_EXTERNAL_DIFF"
                | "GIT_EXEC_PATH"
                | "GIT_ASKPASS"
                | "SSH_ASKPASS"
                | "GIT_PROXY_COMMAND"
        ) {
            return Some(format!(
                "a command-executing git environment override ({name}) runs an arbitrary command outside the hook judgment boundary; do not override git execution hooks inline."
            ));
        }
        if matches!(
            name,
            "GIT_EDITOR" | "GIT_SEQUENCE_EDITOR" | "GIT_PAGER" | "EDITOR" | "VISUAL" | "PAGER"
        ) && !is_safe_git_pager_or_editor(value)
        {
            return Some(format!(
                "a command-executing git environment override ({name}) runs an arbitrary command outside the hook judgment boundary; do not override git execution hooks inline."
            ));
        }
        if matches!(
            name,
            "GIT_CONFIG" | "GIT_CONFIG_GLOBAL" | "GIT_CONFIG_SYSTEM"
        ) && !value.is_empty()
            && value != "/dev/null"
        {
            return Some(format!(
                "overriding git config file via {name} can load aliases or execution hooks outside the hook judgment boundary; do not redirect git config inline."
            ));
        }
        if re.git_config_key_env.is_match(name) {
            entries.push((value.to_string(), None, false));
        } else if name == "GIT_CONFIG_PARAMETERS" {
            let items = shlex_util::shlex_split(value)
                .unwrap_or_else(|_| value.split_whitespace().map(String::from).collect());
            for item in items {
                let k = item.split_once('=').map_or(item.as_str(), |(k, _)| k);
                entries.push((k.to_string(), None, false));
            }
        }
    }
    let rest = &ws[1..];
    let mut i = 0usize;
    while i < rest.len() && rest[i].starts_with('-') && rest[i] != "-" {
        let w = rest[i].as_str();
        if w == "-c" && i + 1 < rest.len() {
            let next = rest[i + 1].as_str();
            let (k, v) = match next.split_once('=') {
                Some((k, v)) => (k, Some(v.to_string())),
                None => (next, None),
            };
            entries.push((k.to_string(), v, true));
        } else if w.starts_with("-c") && w.len() > 2 {
            let tail = &w[2..];
            let (k, v) = match tail.split_once('=') {
                Some((k, v)) => (k, Some(v.to_string())),
                None => (tail, None),
            };
            entries.push((k.to_string(), v, true));
        } else if w == "--config-env" && i + 1 < rest.len() {
            let next = rest[i + 1].as_str();
            let k = next.split_once('=').map_or(next, |(k, _)| k);
            entries.push((k.to_string(), None, false));
        } else if let Some(after) = w.strip_prefix("--config-env=") {
            let k = after.split_once('=').map_or(after, |(k, _)| k);
            entries.push((k.to_string(), None, false));
        }
        i += if GIT_GLOBAL_ARG.contains(&w) { 2 } else { 1 };
    }
    for (k, val, from_c) in &entries {
        if let Some(why) = git_config_key_reason(k, val.as_deref(), *from_c) {
            return Some(why);
        }
    }
    let sub = rest.get(i..).unwrap_or(&[]);
    let sub_name = sub.first().map(String::as_str).unwrap_or("");
    if matches!(sub_name, "clone" | "init" | "submodule" | "worktree") {
        let mut sj = 1usize;
        while sj < sub.len() {
            let sw = sub[sj].as_str();
            if sw == "--" {
                break;
            }
            if matches!(sw, "-c" | "--config") && sj + 1 < sub.len() {
                let next = sub[sj + 1].as_str();
                let (k, v) = match next.split_once('=') {
                    Some((k, v)) => (k, Some(v)),
                    None => (next, None),
                };
                if let Some(why) = git_config_key_reason(k, v, true) {
                    return Some(why);
                }
                sj += 2;
                continue;
            }
            if let Some(tail) = sw
                .strip_prefix("--config=")
                .or_else(|| sw.strip_prefix("-c").filter(|t| !t.is_empty()))
            {
                let (k, v) = match tail.split_once('=') {
                    Some((k, v)) => (k, Some(v)),
                    None => (tail, None),
                };
                if let Some(why) = git_config_key_reason(k, v, true) {
                    return Some(why);
                }
            }
            sj += 1;
        }
    }
    if matches!(
        sub_name,
        "clone" | "fetch" | "pull" | "ls-remote" | "archive"
    ) {
        for sw in sub.get(1..).unwrap_or(&[]) {
            let sw = sw.as_str();
            if sw == "--" {
                break;
            }
            let opt_name = sw.split_once('=').map_or(sw, |(k, _)| k);
            let is_upload_pack = (opt_name.len() >= 5 && "--upload-pack".starts_with(opt_name))
                || (sub_name == "clone"
                    && (sw == "-u" || (sw.starts_with("-u") && !sw.starts_with("--"))));
            let is_archive_exec =
                sub_name == "archive" && (sw == "--exec" || sw.starts_with("--exec="));
            if is_upload_pack || is_archive_exec {
                return Some(
                    "git subcommand specifies arbitrary pack/remote helper command execution"
                        .to_string(),
                );
            }
        }
    }
    if sub_name == "grep" {
        let mut gi = 1usize;
        while gi < sub.len() {
            let sw = sub[gi].as_str();
            if sw == "--" {
                break;
            }
            if matches!(
                sw,
                "-e" | "-f"
                    | "-A"
                    | "-B"
                    | "-C"
                    | "--max-depth"
                    | "--threads"
                    | "--parent-basename"
            ) && gi + 1 < sub.len()
            {
                gi += 2;
                continue;
            }
            let opt_name = sw.split_once('=').map_or(sw, |(k, _)| k);
            let short_has_open = sw.starts_with('-')
                && !sw.starts_with("--")
                && sw[1..]
                    .chars()
                    .take_while(|c| !matches!(c, 'e' | 'f' | 'A' | 'B' | 'C' | 'm'))
                    .any(|c| c == 'O');
            let is_open_pager = (opt_name.len() >= 4
                && "--open-files-in-pager".starts_with(opt_name))
                || short_has_open;
            if is_open_pager {
                return Some(
                    "git grep --open-files-in-pager/-O arbitrary command execution is refused"
                        .to_string(),
                );
            }
            gi += 1;
        }
    }
    if sub_name == "difftool" {
        let mut di = 1usize;
        while di < sub.len() {
            let sw = sub[di].as_str();
            if sw == "--" {
                break;
            }
            if matches!(sw, "-t" | "--tool") && di + 1 < sub.len() {
                di += 2;
                continue;
            }
            let opt_name = sw.split_once('=').map_or(sw, |(k, _)| k);
            let short_has_x = sw.starts_with('-')
                && !sw.starts_with("--")
                && sw[1..].chars().take_while(|c| *c != 't').any(|c| c == 'x');
            let is_extcmd =
                (opt_name.len() >= 4 && "--extcmd".starts_with(opt_name)) || short_has_x;
            if is_extcmd {
                return Some(
                    "git difftool --extcmd/-x arbitrary command execution is refused".to_string(),
                );
            }
            di += 1;
        }
    }
    if sub_name != "config" {
        return None;
    }
    let mut operands: Vec<&str> = Vec::new();
    let mut j = 1usize;
    while j < sub.len() {
        let w = sub[j].as_str();
        if GIT_CONFIG_READS.contains(&w) {
            return None;
        }
        if GIT_CONFIG_OPERAND.contains(&w) {
            j += 2;
            continue;
        }
        if !w.starts_with('-') || w == "-" {
            operands.push(w);
        }
        j += 1;
    }
    let (cfg_key, cfg_val) = if operands.len() >= 3 && operands[0] == "set" {
        (Some(operands[1]), Some(operands[2]))
    } else if operands.len() >= 2 {
        (Some(operands[0]), Some(operands[1]))
    } else {
        (None, None)
    };
    if let Some(k) = cfg_key {
        if k.to_lowercase().starts_with("alias.") {
            return Some(
                "git config alias.* defines an alias that a later command runs under another name, past every rule here; run the real subcommand instead."
                    .to_string(),
            );
        }
        if let Some(why) = git_config_key_reason(k, cfg_val, true) {
            return Some(why);
        }
    }
    None
}

// -----------------------------------------------------------------------------
// Self-guard (G)
// -----------------------------------------------------------------------------

fn has_glob_meta(s: &str) -> bool {
    s.contains(['*', '?', '[']) || s.contains("@(") || s.contains("+(") || s.contains("!(")
}

/// Convert a Bash glob/extglob pattern segment into a case-insensitive regex matching a target
/// segment, supporting `nocaseglob` (`.CLAU[D]E`) and `extglob` (`@(a|b)`, `+(...)`, `*(...)`,
/// `?(...)`, `!(...)`). Negated `!(...)` is conservatively matched as `.*` so guard names are
/// never bypassed.
fn extglob_segment_to_regex(pat: &str, depth: usize) -> Option<String> {
    if depth > 6 {
        return None;
    }
    let bytes = pat.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n * 2);
    let mut i = 0usize;
    while i < n {
        let b = bytes[i];
        if matches!(b, b'@' | b'+' | b'*' | b'?' | b'!') && i + 1 < n && bytes[i + 1] == b'(' {
            let mut depth_p = 1usize;
            let mut j = i + 2;
            while j < n && depth_p > 0 {
                if bytes[j] == b'\\' && j + 1 < n {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'(' {
                    depth_p += 1;
                } else if bytes[j] == b')' {
                    depth_p -= 1;
                }
                j += 1;
            }
            if depth_p == 0 {
                let inner = &pat[i + 2..j - 1];
                if b == b'!' {
                    out.push_str(".*");
                } else {
                    let mut alts = Vec::new();
                    let mut start = 0usize;
                    let mut pd = 0usize;
                    let ib = inner.as_bytes();
                    for (k, &c) in ib.iter().enumerate() {
                        if c == b'(' {
                            pd += 1;
                        } else if c == b')' {
                            pd = pd.saturating_sub(1);
                        } else if c == b'|' && pd == 0 {
                            alts.push(&inner[start..k]);
                            start = k + 1;
                        }
                    }
                    alts.push(&inner[start..]);
                    out.push_str("(?:");
                    for (ai, alt) in alts.iter().enumerate() {
                        if ai > 0 {
                            out.push('|');
                        }
                        out.push_str(&extglob_segment_to_regex(alt, depth + 1)?);
                    }
                    out.push(')');
                    match b {
                        b'+' => out.push('+'),
                        b'*' => out.push('*'),
                        b'?' => out.push('?'),
                        _ => {}
                    }
                }
                i = j;
                continue;
            }
        }
        match b {
            b'*' => out.push_str(".*"),
            b'?' => out.push('.'),
            b'[' => {
                let mut j = i + 1;
                if j < n && matches!(bytes[j], b'!' | b'^') {
                    j += 1;
                }
                if j < n && bytes[j] == b']' {
                    j += 1;
                }
                while j < n && bytes[j] != b']' {
                    if bytes[j] == b'\\' && j + 1 < n {
                        j += 2;
                        continue;
                    }
                    // Scan POSIX character classes (`[:lower:]`), equivalence classes (`[=a=]`),
                    // and collating symbols (`[.ch.]`) intact without stopping at the inner `]`.
                    if bytes[j] == b'[' && j + 1 < n && matches!(bytes[j + 1], b':' | b'=' | b'.') {
                        let delim = bytes[j + 1];
                        let mut k = j + 2;
                        while k + 1 < n && !(bytes[k] == delim && bytes[k + 1] == b']') {
                            k += 1;
                        }
                        if k + 1 < n {
                            j = k + 2;
                            continue;
                        }
                    }
                    j += 1;
                }
                if j < n {
                    let cls = &pat[i + 1..j];
                    out.push('[');
                    if let Some(rest) = cls.strip_prefix('!') {
                        out.push('^');
                        out.push_str(rest);
                    } else {
                        out.push_str(cls);
                    }
                    out.push(']');
                    i = j + 1;
                    continue;
                }
                out.push_str("\\[");
            }
            _ => {
                let ch = pat[i..].chars().next()?;
                out.push_str(&regex::escape(&ch.to_string()));
                i += ch.len_utf8();
                continue;
            }
        }
        i += 1;
    }
    Some(out)
}

pub(crate) fn extglob_can_match_leading_dot(pat: &str) -> bool {
    fn inner(pat: &str, depth: usize) -> bool {
        if depth > 16 || pat.is_empty() {
            return false;
        }
        if pat.starts_with('.') || pat.starts_with("\\.") {
            return true;
        }
        let b = pat.as_bytes();
        if b.len() < 3 || b[1] != b'(' || !matches!(b[0], b'@' | b'+' | b'?' | b'*') {
            return false;
        }
        let can_be_empty = matches!(b[0], b'?' | b'*');
        let mut pdepth = 1usize;
        let mut in_bracket = false;
        let mut i = 2usize;
        let mut alt_start = 2usize;
        while i < b.len() {
            if b[i] == b'\\' && i + 1 < b.len() {
                i += 2;
                continue;
            }
            if in_bracket {
                if b[i] == b']' {
                    in_bracket = false;
                }
                i += 1;
                continue;
            }
            match b[i] {
                b'[' => in_bracket = true,
                b'(' => pdepth += 1,
                b')' => {
                    pdepth -= 1;
                    if pdepth == 0 {
                        let alt = &pat[alt_start..i];
                        if inner(alt, depth + 1) {
                            return true;
                        }
                        if can_be_empty && inner(&pat[i + 1..], depth + 1) {
                            return true;
                        }
                        return false;
                    }
                }
                b'|' if pdepth == 1 => {
                    let alt = &pat[alt_start..i];
                    if inner(alt, depth + 1) {
                        return true;
                    }
                    alt_start = i + 1;
                }
                _ => {}
            }
            i += 1;
        }
        false
    }
    inner(pat, 0)
}

pub(crate) fn segment_glob_matches(sample: &str, pat: &str) -> bool {
    if shlex_util::fnmatchcase(sample, pat) {
        return true;
    }
    let s_lc = sample.to_ascii_lowercase();
    let p_lc = pat.to_ascii_lowercase();
    if shlex_util::fnmatchcase(&s_lc, &p_lc) {
        return true;
    }
    let needs_regex = p_lc.contains("@(")
        || p_lc.contains("+(")
        || p_lc.contains("*(")
        || p_lc.contains("?(")
        || p_lc.contains("!(")
        || p_lc.contains("[:")
        || p_lc.contains("[=")
        || p_lc.contains("[.");
    if needs_regex {
        match extglob_segment_to_regex(&p_lc, 0) {
            Some(rx_body) => match Regex::new(&format!("^{rx_body}$")) {
                Ok(rx) => return rx.is_match(&s_lc),
                Err(_) => return true, // Fail-closed on unparseable glob/extglob regex
            },
            None => return true, // Fail-closed when extglob nesting exceeds depth limit
        }
    }
    false
}

fn glob_segments(op_segs: &[&str], sample_segs: &[&str], prefix_ok: bool, dotglob: bool) -> bool {
    let m = op_segs.len();
    let n = sample_segs.len();
    // DP table: `dp[i][j]` is true iff `op_segs[..i]` matches `sample_segs[..j]`.
    let mut dp = vec![vec![false; n + 1]; m + 1];
    dp[0][0] = true;
    for i in 1..=m {
        let o = op_segs[i - 1];
        if o == "**" {
            // `**` matches zero segments (`dp[i - 1][j]`) or advances across one segment
            // (`dp[i][j - 1]`) when allowed by `dotglob`.
            for j in 0..=n {
                if dp[i - 1][j] {
                    dp[i][j] = true;
                }
                if j > 0 && dp[i][j - 1] {
                    let g = sample_segs[j - 1];
                    if dotglob || !g.starts_with('.') {
                        dp[i][j] = true;
                    }
                }
            }
            continue;
        }
        for j in 1..=n {
            if !dp[i - 1][j - 1] {
                continue;
            }
            let g = sample_segs[j - 1];
            if !dotglob
                && g.starts_with('.')
                && !o.starts_with('.')
                && !extglob_can_match_leading_dot(o)
            {
                continue;
            }
            if segment_glob_matches(g, o) {
                dp[i][j] = true;
            }
        }
    }
    if prefix_ok {
        (0..=n).any(|j| dp[m][j])
    } else {
        dp[m][n]
    }
}

fn fold_guard_case(p: &str) -> String {
    let map = guard_seg_canon();
    p.split('/')
        .map(|seg| map.get(&seg.to_lowercase()).copied().unwrap_or(seg))
        .collect::<Vec<_>>()
        .join("/")
}

fn guarded(p: &str, deleting: bool, base: Option<&str>, cfg: &HookConfig) -> bool {
    guarded_opts(p, deleting, base, cfg, false)
}

fn guarded_opts(
    p: &str,
    deleting: bool,
    base: Option<&str>,
    cfg: &HookConfig,
    dotglob: bool,
) -> bool {
    if p.is_empty() {
        return false;
    }
    let folded = fold_guard_case(p);
    if folded != p && guarded_exact(&folded, deleting, base, cfg, dotglob) {
        return true;
    }
    guarded_exact(p, deleting, base, cfg, dotglob)
}

fn is_cache_dir_var_ref(p: &str) -> bool {
    if let Some(rest) = p.strip_prefix("${OPEN_FLEET_CACHE_DIR}") {
        return rest.is_empty() || rest.starts_with('/');
    }
    if let Some(rest) = p.strip_prefix("$OPEN_FLEET_CACHE_DIR") {
        return rest.is_empty() || rest.starts_with('/');
    }
    false
}

fn protected_external_roots(cfg: &HookConfig) -> Vec<String> {
    let mut roots = Vec::new();
    if !cfg.home.is_empty() {
        let home_of = posix_normpath(&posix_join(&cfg.home, ".open-fleet"));
        let home_of_real = posix_realpath(&home_of, &cfg.cwd);
        roots.push(home_of);
        if !roots.contains(&home_of_real) {
            roots.push(home_of_real);
        }
    }
    if let Some(ref cdir) = cfg.cache_dir {
        let expanded = shlex_util::home_path(cdir, &cfg.home);
        let norm = posix_normpath(&expanded);
        let real = posix_realpath(&norm, &cfg.cwd);
        if !norm.is_empty() && norm != "/" && !roots.contains(&norm) {
            roots.push(norm);
        }
        if !real.is_empty() && real != "/" && !roots.contains(&real) {
            roots.push(real);
        }
    }
    roots
}

fn guarded_exact(
    p: &str,
    deleting: bool,
    base: Option<&str>,
    cfg: &HookConfig,
    dotglob: bool,
) -> bool {
    if p.is_empty() {
        return false;
    }
    if is_cache_dir_var_ref(p) {
        return true;
    }
    let re = regexes();
    let expanded = shlex_util::home_path(p, &cfg.home);
    let norm = posix_normpath(&expanded);
    let absn = if norm.starts_with('/') {
        norm.clone()
    } else {
        let base_dir = base
            .map(String::from)
            .unwrap_or_else(|| cfg.cwd.to_string_lossy().into_owned());
        posix_normpath(&posix_join(&base_dir, &norm))
    };
    let real = posix_realpath(&absn, &cfg.cwd);
    let groot = cfg.groot.to_string_lossy();
    let groot_prefix = format!("{}/", groot.trim_end_matches('/'));
    let wt_lex: Option<String> = cfg
        .unit_worktree
        .as_deref()
        .map(|w| posix_normpath(&crate::path_guard::normalize_host_path(w)));
    let wt_lex_prefix: Option<String> = wt_lex
        .as_deref()
        .map(|w| format!("{}/", w.trim_end_matches('/')));
    let real_in_groot = real == groot.as_ref() || real.starts_with(&groot_prefix);
    let ext_roots = protected_external_roots(cfg);

    for cand in [absn.as_str(), real.as_str()] {
        for root in &ext_roots {
            let root_prefix = format!("{}/", root.trim_end_matches('/'));
            if cand == root.as_str() || cand.starts_with(&root_prefix) {
                return true;
            }
            let cand_prefix = format!("{}/", cand.trim_end_matches('/'));
            if deleting && root.starts_with(&cand_prefix) && Path::new(root).exists() {
                return true;
            }
            if has_glob_meta(cand) {
                let c_segs: Vec<&str> = cand.split('/').filter(|x| !x.is_empty()).collect();
                let r_segs: Vec<&str> = root.split('/').filter(|x| !x.is_empty()).collect();
                if !r_segs.is_empty() && !c_segs.is_empty() {
                    if c_segs.len() <= r_segs.len() {
                        if glob_segments(&c_segs, &r_segs, deleting, dotglob) {
                            return true;
                        }
                    } else if glob_segments(&c_segs[..r_segs.len()], &r_segs, false, dotglob) {
                        return true;
                    }
                }
            }
        }
        let rel_inside = if cand == groot.as_ref() {
            Some("")
        } else if let Some(rel) = cand.strip_prefix(&groot_prefix) {
            Some(rel)
        } else if real_in_groot {
            if wt_lex.as_deref() == Some(cand) {
                Some("")
            } else {
                wt_lex_prefix
                    .as_deref()
                    .and_then(|pfx| cand.strip_prefix(pfx))
            }
        } else {
            None
        };
        if let Some(rel) = rel_inside {
            if re.guard_in.is_match(rel) {
                return true;
            }
            let segs: Vec<&str> = rel.split('/').filter(|x| !x.is_empty()).collect();
            if deleting || has_glob_meta(rel) {
                for sample in GUARD_SAMPLES {
                    let sample_segs: Vec<&str> = sample.split('/').collect();
                    if glob_segments(&segs, &sample_segs, deleting, dotglob) {
                        return true;
                    }
                }
            }
        } else if re.guard_any.is_match(cand) || (deleting && re.orca_dir.is_match(cand)) {
            return true;
        } else if has_glob_meta(cand) {
            let c_segs: Vec<&str> = cand.split('/').filter(|x| !x.is_empty()).collect();
            for sample in GUARD_SAMPLES {
                let s_segs: Vec<&str> = sample.split('/').collect();
                if c_segs.len() >= s_segs.len() {
                    let tail = &c_segs[c_segs.len() - s_segs.len()..];
                    if glob_segments(tail, &s_segs, false, dotglob) {
                        return true;
                    }
                }
            }
        }
    }
    if !norm.starts_with('/') && re.guard_rel.is_match(&norm) {
        return true;
    }
    let real_prefix = format!("{}/", real.trim_end_matches('/'));
    for me in &cfg.gself {
        let me_str = me.to_string_lossy();
        if real == me_str.as_ref() || (deleting && me_str.starts_with(&real_prefix)) {
            return true;
        }
    }
    if hard_link_to_guard(&real, cfg) {
        return true;
    }
    deleting
        && cfg.unit_worktree.is_some()
        && (groot.as_ref() == real.as_str() || groot.starts_with(&real_prefix))
}

/// AR-27: an existing file that shares `(st_dev, st_ino)` with a guard file IS that guard file
/// under another name, whatever the name says. Only a file with more than one link is compared.
#[cfg(unix)]
fn hard_link_to_guard(real: &str, cfg: &HookConfig) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(md) = std::fs::metadata(real) else {
        return false;
    };
    if !md.is_file() || md.nlink() < 2 {
        return false;
    }
    let id = (md.dev(), md.ino());
    guard_file_candidates(cfg).iter().any(|p| {
        std::fs::metadata(p)
            .map(|m| m.is_file() && (m.dev(), m.ino()) == id)
            .unwrap_or(false)
    })
}

/// No portable file identity off unix; the hard-link source rule still applies there.
#[cfg(not(unix))]
fn hard_link_to_guard(_real: &str, _cfg: &HookConfig) -> bool {
    false
}

/// Every guard file the inode comparison checks: each guard sample and each file directly in a
/// guard directory (but `.orca/`), under the worktree root (as the root spells it and resolved), the hook's own
/// files, and the hooks, bridges and binary under `~/.open-fleet`.
#[cfg(unix)]
fn guard_file_candidates(cfg: &HookConfig) -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;
    let mut roots: Vec<PathBuf> = vec![cfg.groot.clone()];
    if let Some(wt) = cfg.unit_worktree.as_deref() {
        roots.push(PathBuf::from(crate::path_guard::normalize_host_path(wt)));
    }
    let mut out: Vec<PathBuf> = cfg.gself.iter().cloned().collect();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for root in &roots {
        for g in GUARD_SAMPLES {
            out.push(root.join(g));
        }
        // `.orca/` holds only two guard files (the pubkeys, both samples), not a guard dir.
        for d in GUARD_DIRS_REL.iter().filter(|d| **d != ".orca") {
            dirs.push(root.join(d));
        }
    }
    if !cfg.home.is_empty() {
        for d in ["hooks", "bridges", "bin"] {
            dirs.push(Path::new(&cfg.home).join(".open-fleet").join(d));
        }
    }
    for d in dirs {
        if let Ok(entries) = std::fs::read_dir(&d) {
            out.extend(entries.flatten().map(|e| e.path()));
        }
    }
    out
}

fn operands(rest: &[String], opt_arg: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut end = false;
    while i < rest.len() {
        let w = rest[i].as_str();
        if !end && w == "--" {
            end = true;
        } else if !end && w.starts_with('-') && w != "-" {
            if opt_arg.contains(&w) {
                i += 1;
            }
        } else {
            out.push(rest[i].clone());
        }
        i += 1;
    }
    out
}

fn git_sub(rest: &[String]) -> &[String] {
    let mut i = 0usize;
    while i < rest.len() && rest[i].starts_with('-') && rest[i] != "-" {
        i += if GIT_GLOBAL_ARG.contains(&rest[i].as_str()) {
            2
        } else {
            1
        };
    }
    rest.get(i..).unwrap_or(&[])
}

fn long_is(word: &str, names: &[&str]) -> bool {
    let Some(after) = word.strip_prefix("--") else {
        return false;
    };
    let name = after.split('=').next().unwrap_or("");
    !name.is_empty() && !name.starts_with("no-") && names.iter().any(|n| n.starts_with(name))
}

fn git_clean_takes_ignored(rest: &[String]) -> bool {
    let mut ignored = false;
    let mut dry = false;
    let mut i = 0usize;
    while i < rest.len() {
        let w = rest[i].as_str();
        if w == "--" {
            break;
        }
        if w.starts_with("--") {
            dry = dry || long_is(w, &["dry-run"]);
            if w == "--exclude" {
                i += 1;
            }
        } else if w.starts_with('-') && w.len() > 1 {
            let tail = &w[1..];
            for (byte_idx, ch) in tail.char_indices() {
                if ch == 'e' {
                    if byte_idx + ch.len_utf8() == tail.len() {
                        i += 1;
                    }
                    break;
                }
                if matches!(ch, 'x' | 'X') {
                    ignored = true;
                }
                if ch == 'n' {
                    dry = true;
                }
            }
        }
        i += 1;
    }
    ignored && !dry
}

fn git_clean_pathspecs(rest: &[String]) -> Vec<String> {
    let mut specs = Vec::new();
    let mut i = 0usize;
    let mut end = false;
    while i < rest.len() {
        let w = rest[i].as_str();
        if !end && w == "--" {
            end = true;
        } else if !end && w.starts_with("--") {
            if w == "--exclude" {
                i += 1;
            }
        } else if !end && w.starts_with('-') && w.len() > 1 {
            let tail = &w[1..];
            for (byte_idx, ch) in tail.char_indices() {
                if ch == 'e' {
                    if byte_idx + ch.len_utf8() == tail.len() {
                        i += 1;
                    }
                    break;
                }
            }
        } else {
            specs.push(rest[i].clone());
        }
        i += 1;
    }
    specs
}

fn git_stash_takes_untracked(rest: &[String]) -> bool {
    let ws: &[String] = match rest.first().map(String::as_str) {
        Some("push" | "save") => &rest[1..],
        Some(first) if !first.starts_with('-') => return false,
        _ => rest,
    };
    let mut i = 0usize;
    while i < ws.len() {
        let w = ws[i].as_str();
        if w == "--" {
            break;
        }
        if w.starts_with("--") {
            if long_is(w, &["all", "include-untracked"]) {
                return true;
            }
            if matches!(w, "--message" | "--pathspec-from-file") {
                i += 1;
            }
        } else if w.starts_with('-') && w.len() > 1 {
            let tail = &w[1..];
            for (byte_idx, ch) in tail.char_indices() {
                if ch == 'm' {
                    if byte_idx + ch.len_utf8() == tail.len() {
                        i += 1;
                    }
                    break;
                }
                if matches!(ch, 'u' | 'a') {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

fn cd_target(words: &[String]) -> Option<String> {
    let (_assigns, ws) = shlex_util::command_words_with_assigns(words);
    if !matches!(ws.first().map(String::as_str), Some("cd" | "pushd")) {
        return None;
    }
    let target = ws[1..]
        .iter()
        .find(|w| !(w.starts_with('-') && w.as_str() != "-"))
        .map(String::as_str)
        .unwrap_or("~");
    if target == "-" || target.contains(['$', '`', '*', '?', '[']) {
        return Some("?".to_string());
    }
    Some(target.to_string())
}

fn attr_targets(head: &str, rest: &[String]) -> Vec<String> {
    let re = regexes();
    let mut ops = Vec::new();
    let mut end = false;
    let mut has_ref = false;
    for w in rest {
        let ws = w.as_str();
        if !end && ws == "--" {
            end = true;
        } else if !end && ws.starts_with("--reference") {
            has_ref = true;
        } else if !end
            && ws.starts_with('-')
            && ws.len() > 1
            && !(head == "chmod" && re.chmod_minus_mode.is_match(ws))
        {
            continue;
        } else {
            ops.push(w.clone());
        }
    }
    if has_ref {
        return ops;
    }
    if ops.is_empty() || (head == "chmod" && re.chmod_additive.is_match(&ops[0])) {
        return Vec::new();
    }
    ops[1..].to_vec()
}

fn sort_outputs(rest: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let takes_long = [
        "key",
        "field-separator",
        "buffer-size",
        "temporary-directory",
        "files0-from",
        "batch-size",
        "parallel",
        "compress-program",
        "random-source",
        "sort",
    ];
    while i < rest.len() {
        let w = rest[i].as_str();
        if w == "--" {
            break;
        }
        if let Some(after) = w.strip_prefix("--") {
            let (name, eq_val) = match after.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (after, None),
            };
            if !name.is_empty() && "output".starts_with(name) {
                let val = match eq_val {
                    Some(v) => v.to_string(),
                    None if i + 1 < rest.len() => {
                        i += 1;
                        rest[i].clone()
                    }
                    None => String::new(),
                };
                out.push(val);
            } else if eq_val.is_none() && takes_long.contains(&name) {
                i += 1;
            }
        } else if w.starts_with('-') && w.len() > 1 {
            for (byte_idx, flag) in w[1..].char_indices() {
                if matches!(flag, 'o' | 'k' | 'S' | 't' | 'T') {
                    let after = 1 + byte_idx + flag.len_utf8();
                    let mut val = w[after..].to_string();
                    if val.is_empty() && i + 1 < rest.len() {
                        i += 1;
                        val = rest[i].clone();
                    }
                    if flag == 'o' {
                        out.push(val);
                    }
                    break;
                }
            }
        }
        i += 1;
    }
    out
}

fn editor_targets(head: &str, rest: &[String]) -> Vec<String> {
    if matches!(head, "ed" | "red") {
        return operands(rest, &["-p"]);
    }
    let skip_opts = [
        "-c", "--cmd", "-S", "-u", "-U", "-i", "-s", "-T", "-t", "-q", "-w", "-W",
    ];
    let mut out: Vec<String> = operands(rest, &skip_opts)
        .into_iter()
        .filter(|w| !w.starts_with('+'))
        .collect();
    if rest.len() >= 2 {
        for i in 0..(rest.len() - 1) {
            if matches!(rest[i].as_str(), "-w" | "-W") {
                out.push(rest[i + 1].clone());
            }
        }
    }
    out
}

fn fetch_outputs(head: &str, rest: &[String]) -> Vec<String> {
    let (arg, out_flag, long_out) = if head == "curl" {
        ("oKdHuXAebcFTwxrmyYzCEPQtUD", 'o', "--output")
    } else {
        ("OoaiPtTwQUeBlARDXI", 'O', "--output-document")
    };
    let mut outs = Vec::new();
    let mut remote = false;
    let mut explicit = false;
    let mut i = 0usize;
    while i < rest.len() {
        let w = rest[i].as_str();
        if w.starts_with("--") {
            let (name, eq_val) = match w.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (w, None),
            };
            if name == long_out {
                let val = match eq_val {
                    Some(v) => v.to_string(),
                    None if i + 1 < rest.len() => {
                        i += 1;
                        rest[i].clone()
                    }
                    None => String::new(),
                };
                outs.push(val);
                explicit = true;
            } else if matches!(name, "--remote-name" | "--remote-name-all") {
                remote = true;
            }
        } else if w.starts_with('-') && w.len() > 1 {
            for (byte_idx, flag) in w[1..].char_indices() {
                if head == "curl" && flag == 'O' {
                    remote = true;
                } else if arg.contains(flag) {
                    let after = 1 + byte_idx + flag.len_utf8();
                    let mut val = w[after..].to_string();
                    if val.is_empty() && i + 1 < rest.len() {
                        i += 1;
                        val = rest[i].clone();
                    }
                    if flag == out_flag {
                        outs.push(val);
                        explicit = true;
                    }
                    break;
                }
            }
        }
        i += 1;
    }
    if remote || (head == "wget" && !explicit) {
        let re = regexes();
        for u in rest {
            if re.url_scheme.is_match(u) {
                let stripped = u.split(['?', '#']).next().unwrap_or(u);
                let trimmed = stripped.trim_end_matches('/');
                let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
                outs.push(base.to_string());
            }
        }
    }
    outs.into_iter()
        .filter(|o| !o.is_empty() && o != "-")
        .collect()
}

fn find_split(rest: &[String]) -> (Vec<&str>, &[String]) {
    let mut i = 0usize;
    while i < rest.len() {
        let w = rest[i].as_str();
        if matches!(w, "-H" | "-L" | "-P") || w.starts_with("-D") || w.starts_with("-O") {
            i += if w == "-D" { 2 } else { 1 };
        } else {
            break;
        }
    }
    let mut roots = Vec::new();
    while i < rest.len() {
        let w = rest[i].as_str();
        if w.starts_with(['-', '(', '!', ')', ',']) {
            break;
        }
        roots.push(w);
        i += 1;
    }
    (roots, rest.get(i..).unwrap_or(&[]))
}

fn find_spots(root: &str, cfg: &HookConfig) -> Vec<(String, String)> {
    let cwd_str = cfg.cwd.to_string_lossy();
    let groot_str = cfg.groot.to_string_lossy();
    let expanded = expand_tilde(root, &cfg.home);
    let rabs = posix_normpath(&posix_join(&cwd_str, &expanded));
    let rabs_prefix = format!("{}/", rabs.trim_end_matches('/'));
    let mut out = Vec::new();

    let mut all_guards: Vec<String> = GUARD_SAMPLES.iter().map(|&s| s.to_string()).collect();
    for me in &cfg.gself {
        all_guards.push(me.to_string_lossy().into_owned());
    }
    for ext in protected_external_roots(cfg) {
        all_guards.push(ext);
    }
    for g in all_guards {
        let gabs = posix_normpath(&posix_join(&groot_str, &g));
        if gabs == rabs || gabs.starts_with(&rabs_prefix) {
            let shown = if gabs == rabs {
                root.to_string()
            } else {
                let rel = &gabs[rabs_prefix.len()..];
                format!("{}/{}", root.trim_end_matches('/'), rel)
            };
            out.push((shown, posix_basename(&gabs).to_string()));
        }
    }
    out
}

fn find_may_match(tests: &[String], shown: &str, name: &str) -> bool {
    if tests.iter().any(|t| FIND_UNPROVABLE.contains(&t.as_str())) {
        return true;
    }
    let mut i = 0usize;
    while i < tests.len() {
        let t = tests[i].as_str();
        if FIND_NAME_TESTS.contains(&t) && i + 1 < tests.len() {
            let subj = if matches!(t, "-name" | "-iname") {
                name
            } else {
                shown
            };
            let pat = tests[i + 1].as_str();
            let matched = if t.as_bytes().get(1) == Some(&b'i') {
                shlex_util::fnmatchcase(&subj.to_lowercase(), &pat.to_lowercase())
            } else {
                shlex_util::fnmatchcase(subj, pat)
            };
            if !matched {
                return false;
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    true
}

fn tar_info(rest: &[String]) -> (String, Vec<String>, Option<String>, Option<String>) {
    let mut letters = String::new();
    let mut longs = Vec::new();
    let mut pos = Vec::new();
    let mut pending: Vec<char> = Vec::new();
    let mut dashed: HashMap<String, String> = HashMap::new();
    let mut i = 0usize;

    while i < rest.len() {
        let w = rest[i].as_str();
        if w == "--" {
            pos.extend(rest[i + 1..].iter().cloned());
            break;
        }
        if let Some(after) = w.strip_prefix("--") {
            let (name, eq_val) = match after.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (after, None),
            };
            longs.push(name.to_string());
            if matches!(name, "file" | "directory") {
                if let Some(val) = eq_val {
                    dashed.insert(name.to_string(), val.to_string());
                } else if i + 1 < rest.len() {
                    dashed.insert(name.to_string(), rest[i + 1].clone());
                    i += 1;
                }
            }
            i += 1;
            continue;
        }
        if w.starts_with('-') && w.len() > 1 {
            let cluster = &w[1..];
            letters.push_str(cluster);
            if let Some((byte_idx, c)) =
                cluster.char_indices().find(|&(_, c)| TAR_TAKES.contains(c))
            {
                let glued = &cluster[byte_idx + c.len_utf8()..];
                if !glued.is_empty() {
                    dashed.insert(c.to_string(), glued.to_string());
                } else if i + 1 < rest.len() {
                    dashed.insert(c.to_string(), rest[i + 1].clone());
                    i += 1;
                }
            }
            i += 1;
            continue;
        }
        if letters.is_empty()
            && pos.is_empty()
            && !w.is_empty()
            && w.bytes().all(|b| b.is_ascii_alphabetic())
        {
            letters.push_str(w);
            pending = w.chars().filter(|&c| TAR_TAKES.contains(c)).collect();
            i += 1;
            continue;
        }
        pos.push(rest[i].clone());
        i += 1;
    }

    let mut trad: HashMap<char, String> = HashMap::new();
    for (c, val) in pending.into_iter().zip(pos) {
        trad.insert(c, val);
    }
    let file_t = dashed
        .get("f")
        .filter(|s| !s.is_empty())
        .or_else(|| dashed.get("file").filter(|s| !s.is_empty()))
        .or_else(|| trad.get(&'f').filter(|s| !s.is_empty()))
        .cloned();
    let dest = dashed
        .get("C")
        .filter(|s| !s.is_empty())
        .or_else(|| dashed.get("directory").filter(|s| !s.is_empty()))
        .or_else(|| trad.get(&'C').filter(|s| !s.is_empty()))
        .cloned();
    (letters, longs, file_t, dest)
}

fn guard_targets(words: &[String], depth: usize, cfg: &HookConfig) -> Vec<(String, bool)> {
    // Capture `env -C DIR`, `cmake -E chdir DIR`, and `sudo -D DIR` BEFORE
    // `command_words_with_assigns` peels those wrapper prefixes.
    let chdir_dir = shell_parse::extract_env_chdir(words);
    let (_assigns, ws) = shlex_util::command_words_with_assigns(words);
    if ws.is_empty() {
        return Vec::new();
    }
    let (mut head, mut rest) = shlex_util::peel_busybox(cmd_base(&ws[0]), &ws[1..]);
    let mut out: Vec<(String, bool)> = Vec::new();
    if head == "cmake" {
        if let Some(e_idx) = rest.iter().position(|w| w == "-E") {
            let sub = rest.get(e_idx + 1..).unwrap_or(&[]);
            if sub.first().map(String::as_str) == Some("tar") {
                head = "tar".to_string();
                rest = sub.get(1..).unwrap_or(&[]).to_vec();
            }
        }
    }
    if matches!(head.as_str(), "bsdtar" | "gtar") {
        head = "tar".to_string();
    }

    if head == "tar" {
        let (letters, longs, fval, _dest) = tar_info(&rest);
        let creates = letters.chars().any(|c| matches!(c, 'c' | 'r' | 'u'))
            || longs
                .iter()
                .any(|x| matches!(x.as_str(), "create" | "append" | "update"));
        if creates {
            if let Some(f) = fval {
                if !f.is_empty() && f != "-" {
                    out.push((f, true));
                }
            }
        }
    } else if head == "patch" {
        for (i, w) in rest.iter().enumerate() {
            if w == "--" {
                break;
            }
            if matches!(w.as_str(), "-o" | "--output") && i + 1 < rest.len() {
                out.push((rest[i + 1].clone(), false));
            } else if let Some(val) = w.strip_prefix("--output=") {
                out.push((val.to_string(), false));
            } else if !w.starts_with("--") {
                if let Some(val) = w.strip_prefix("-o") {
                    if !val.is_empty() {
                        out.push((val.to_string(), false));
                    }
                }
            }
        }
    }

    if head == "find" {
        let (roots, expr) = find_split(&rest);
        let root_list: Vec<&str> = if roots.is_empty() { vec!["."] } else { roots };
        for (k, word) in expr.iter().enumerate() {
            if !matches!(
                word.as_str(),
                "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir"
            ) {
                continue;
            }
            for root in &root_list {
                let spots = find_spots(root, cfg);
                let mut hits: Vec<String> = spots
                    .iter()
                    .filter(|(shown, name)| find_may_match(&expr[..k], shown, name))
                    .map(|(shown, _)| shown.clone())
                    .collect();
                if spots.is_empty() && guarded(root, true, None, cfg) {
                    hits = vec![(*root).to_string()];
                }
                if word == "-delete" {
                    for shown in hits {
                        out.push((shown, true));
                    }
                    continue;
                }
                let end = ((k + 1)..expr.len())
                    .find(|&j| matches!(expr[j].as_str(), ";" | "+"))
                    .unwrap_or(expr.len());
                if depth < 3 {
                    for shown in hits {
                        let cmd: Vec<String> = expr[k + 1..end]
                            .iter()
                            .map(|w| w.replace("{}", &shown))
                            .collect();
                        out.extend(guard_targets(&cmd, depth + 1, cfg));
                    }
                }
            }
        }
    }

    if head == "git" {
        let sub = git_sub(&rest);
        if let Some(first) = sub.first().map(String::as_str) {
            if matches!(first, "rm" | "mv") {
                head = first.to_string();
                rest = sub[1..].to_vec();
            } else if first == "clean" && git_clean_takes_ignored(&sub[1..]) {
                let specs = git_clean_pathspecs(&sub[1..]);
                if !specs.is_empty()
                    && !specs
                        .iter()
                        .any(|sp| sp.contains(['*', '?', '[']) || sp.starts_with(':'))
                {
                    return specs.into_iter().map(|sp| (sp, true)).collect();
                }
                return GUARD_SAMPLES
                    .iter()
                    .map(|&g| (g.to_string(), true))
                    .collect();
            } else if first == "stash"
                && cfg.unit_worktree.is_some()
                && git_stash_takes_untracked(&sub[1..])
            {
                return GUARD_SAMPLES
                    .iter()
                    .map(|&g| (g.to_string(), true))
                    .collect();
            } else if matches!(first, "checkout" | "restore") {
                let mut git_c_dir: Option<String> = None;
                let mut gi = 0usize;
                while gi < rest.len() && rest[gi].starts_with('-') && rest[gi] != "-" {
                    if rest[gi] == "-C" && gi + 1 < rest.len() {
                        let d = &rest[gi + 1];
                        git_c_dir = Some(match git_c_dir {
                            Some(prev) if !d.starts_with('/') => format!("{prev}/{d}"),
                            _ => d.clone(),
                        });
                        gi += 2;
                        continue;
                    }
                    if let Some(d) = rest[gi].strip_prefix("-C") {
                        if !d.is_empty() && !rest[gi].starts_with("--") {
                            git_c_dir = Some(match git_c_dir {
                                Some(prev) if !d.starts_with('/') => format!("{prev}/{d}"),
                                _ => d.to_string(),
                            });
                            gi += 1;
                            continue;
                        }
                    }
                    gi += if GIT_GLOBAL_ARG.contains(&rest[gi].as_str()) {
                        2
                    } else {
                        1
                    };
                }
                let sub_args = &sub[1..];
                let pathspecs: Vec<&String> =
                    if let Some(dd) = sub_args.iter().position(|w| w == "--") {
                        sub_args[dd + 1..].iter().collect()
                    } else if first == "restore" {
                        sub_args.iter().filter(|w| !w.starts_with('-')).collect()
                    } else {
                        Vec::new()
                    };
                for sp in pathspecs {
                    let target = match &git_c_dir {
                        Some(base) if !sp.starts_with('/') => format!("{base}/{sp}"),
                        _ => sp.clone(),
                    };
                    out.push((target, false));
                }
            }
        }
    }

    let re = regexes();
    match head.as_str() {
        "rm" | "rmdir" | "unlink" | "shred" => {
            for w in operands(&rest, &["-n", "--iterations", "-s", "--size"]) {
                out.push((w, true));
            }
        }
        "mv" | "cp" | "ln" | "install" => {
            let mut tdir: Option<String> = None;
            let mut ops: Vec<String> = Vec::new();
            let mut whole_flag = false;
            let mut end_opts = false;
            // AR-27: `ln` without `-s` and `cp -l` make a hard link, which IS its source under
            // another name; a later write to that name changes the source.
            let mut symbolic = false;
            let mut cp_link = false;
            let mut i = 0usize;
            while i < rest.len() {
                let ws_item = rest[i].as_str();
                if !end_opts && ws_item == "--" {
                    end_opts = true;
                    i += 1;
                    continue;
                }
                if !end_opts && ws_item.starts_with("--") {
                    symbolic |= long_is(ws_item, &["symbolic", "symbolic-link"]);
                    cp_link |= long_is(ws_item, &["link"]);
                    let after = &ws_item[2..];
                    let (name, eq_val) = match after.split_once('=') {
                        Some((n, v)) => (n, Some(v)),
                        None => (after, None),
                    };
                    if !name.is_empty() && "target-directory".starts_with(name) {
                        if let Some(val) = eq_val {
                            tdir = Some(val.to_string());
                        } else if i + 1 < rest.len() {
                            i += 1;
                            tdir = Some(rest[i].clone());
                        }
                        i += 1;
                        continue;
                    }
                    if long_is(ws_item, &["no-target-directory"]) {
                        whole_flag = true;
                        i += 1;
                        continue;
                    }
                    if eq_val.is_none()
                        && matches!(name, "suffix" | "mode" | "owner" | "group")
                        && i + 1 < rest.len()
                    {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                if !end_opts && ws_item.starts_with('-') && ws_item != "-" {
                    if re.short_alpha_flag.is_match(ws_item) {
                        symbolic |= ws_item[1..].contains('s');
                        cp_link |= ws_item[1..].contains('l');
                    }
                    if ws_item == "-t" || re.short_end_t.is_match(ws_item) {
                        if i + 1 < rest.len() {
                            i += 1;
                            tdir = Some(rest[i].clone());
                        }
                        i += 1;
                        continue;
                    }
                    if re.short_glued_t.is_match(ws_item) {
                        if let Some(pos) = ws_item.find('t') {
                            tdir = Some(ws_item[pos + 1..].to_string());
                        }
                        i += 1;
                        continue;
                    }
                    if re.short_big_t.is_match(ws_item) {
                        whole_flag = true;
                    }
                    if matches!(ws_item, "-S" | "-m" | "-o" | "-g") && i + 1 < rest.len() {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                ops.push(rest[i].clone());
                i += 1;
            }
            let (dests, srcs): (Vec<String>, Vec<String>) = if let Some(td) = tdir {
                (vec![td], ops)
            } else if let Some((last, init)) = ops.split_last() {
                (vec![last.clone()], init.to_vec())
            } else {
                (Vec::new(), Vec::new())
            };
            let whole = whole_flag || srcs.iter().any(|s| s.ends_with("/."));
            for d in &dests {
                out.push((d.clone(), whole));
            }
            for d in &dests {
                for s in &srcs {
                    let combined = format!(
                        "{}/{}",
                        d.trim_end_matches('/'),
                        posix_basename(s.trim_end_matches('/'))
                    );
                    out.push((combined, false));
                }
            }
            let hard_link = (head == "ln" && !symbolic) || (head == "cp" && cp_link);
            if head == "mv" {
                for s in srcs {
                    out.push((s, true));
                }
            } else if hard_link {
                for s in srcs {
                    out.push((s, false));
                }
            }
        }
        "link" => {
            // AR-27: `link SRC DST` hard-links SRC as DST; both names reach the same file.
            for w in operands(&rest, &[]) {
                out.push((w, false));
            }
        }
        "sed" | "perl" => {
            if head == "sed" {
                for w_tgt in shlex_util::sed_write_targets(&rest) {
                    out.push((w_tgt, false));
                }
            }
            let mut in_place = false;
            for w in &rest {
                if w == "--" {
                    break;
                }
                if (head == "sed" && shlex_util::is_sed_in_place_long(w))
                    || w == "--in-place"
                    || w.starts_with("--in-place=")
                    || re.short_in_place.is_match(w)
                {
                    in_place = true;
                    break;
                }
            }
            if in_place {
                let skip_opts: &[&str] = if head == "sed" {
                    &["-e", "-f", "--expression", "--file", "-l", "--line-length"]
                } else {
                    &["-e", "-E", "-M", "-I"]
                };
                for w in operands(&rest, skip_opts) {
                    out.push((w, false));
                }
            }
        }
        "truncate" => {
            for w in operands(&rest, &["-s", "--size", "-r", "--reference"]) {
                out.push((w, false));
            }
        }
        "tee" => {
            for w in operands(&rest, &[]) {
                out.push((w, false));
            }
        }
        "dd" => {
            for w in &rest {
                if let Some(val) = w.strip_prefix("of=") {
                    out.push((val.to_string(), false));
                }
            }
        }
        "chmod" | "chown" | "chgrp" => {
            for w in attr_targets(&head, &rest) {
                out.push((w, true));
            }
        }
        "sort" => {
            for w in sort_outputs(&rest) {
                out.push((w, false));
            }
        }
        "ed" | "red" | "ex" | "vi" | "vim" | "nvim" => {
            for w in editor_targets(&head, &rest) {
                out.push((w, false));
            }
        }
        "rsync" => {
            let ops = operands(&rest, RSYNC_ARG);
            if ops.len() > 1 {
                let (dest, srcs) = ops.split_last().expect("len > 1");
                let whole = rest.iter().any(|w| w.starts_with("--del"))
                    || srcs.iter().any(|s| s.ends_with('/') || s.ends_with("/."));
                out.push((dest.clone(), whole));
                for s in srcs {
                    let combined = format!(
                        "{}/{}",
                        dest.trim_end_matches('/'),
                        posix_basename(s.trim_end_matches('/'))
                    );
                    out.push((combined, false));
                }
                if rest.iter().any(|w| w == "--remove-source-files") {
                    for s in srcs {
                        out.push((s.clone(), true));
                    }
                }
            }
        }
        "curl" | "wget" => {
            for w in fetch_outputs(&head, &rest) {
                out.push((w, false));
            }
        }
        _ => {
            if depth < 3 {
                if let Some(inner) = inner_body_for_guard(&ws) {
                    if !inner.is_empty() {
                        for (_j, seg2) in shlex_util::split_segments(&inner) {
                            let (a2, w2) = shlex_util::tokenize_seg(&seg2);
                            for w in w2 {
                                out.push((w, false));
                            }
                            out.extend(guard_targets(&a2, depth + 1, cfg));
                        }
                    }
                }
            }
        }
    }

    if shlex_util::is_awk(&head) {
        for target in shell_parse::awk_write_targets(&rest) {
            out.push((target, false));
        }
    }
    for target in shell_parse::cli_extra_write_targets(&head, &rest) {
        out.push((target, false));
    }
    for code in shell_parse::inline_code(&head, &rest) {
        out.extend(code_guard_targets(&code, depth, cfg));
    }
    if let Some(dir) = chdir_dir {
        if !dir.contains(['$', '`', '*', '?', '[']) {
            let expanded_dir = expand_tilde(&dir, &cfg.home);
            for (p, _) in &mut out {
                if !crate::path_guard::is_abs_path(p) && !p.starts_with('~') {
                    *p = posix_normpath(&posix_join(&expanded_dir, p));
                }
            }
        }
    }
    out
}

fn code_guard_targets(code: &str, depth: usize, cfg: &HookConfig) -> Vec<(String, bool)> {
    let re = regexes();
    let mut out = Vec::new();
    if !re.code_writes.is_match(code) {
        return out;
    }
    let folded = shell_parse::fold_code_string_concats(code);
    let mut literals: Vec<String> = Vec::new();
    for src in [code, folded.as_str()] {
        for cap in re.code_literal.captures_iter(src) {
            let s = cap
                .get(1)
                .or_else(|| cap.get(2))
                .or_else(|| cap.get(3))
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
            if !literals.contains(&s) {
                literals.push(s);
            }
        }
    }
    literals.extend(shell_parse::extract_delimited_literals(code, false));
    for lit in literals {
        out.push((lit.clone(), false));
        if depth < 3 && lit.trim().contains(' ') {
            let segs = shlex_util::split_segments(&lit);
            let mut any_parsed = false;
            for (_j, seg2) in segs {
                let (a2, w2) = shlex_util::tokenize_seg(&seg2);
                for w in w2 {
                    out.push((w, false));
                }
                if !a2.is_empty() {
                    any_parsed = true;
                    out.extend(guard_targets(&a2, depth + 1, cfg));
                }
            }
            if !any_parsed {
                for w in lit.split_whitespace() {
                    out.push((w.to_string(), false));
                }
            }
        }
    }
    out
}

fn coarse_write_targets(text: &str) -> Vec<String> {
    let re = regexes();
    let mut out = Vec::new();
    for cap in re.coarse_write.captures_iter(text) {
        let word = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        if word.is_empty() || word == "-" || word.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let unq = word.trim_matches(|c| c == '\'' || c == '"');
        out.push(unq.to_string());
    }
    out
}

// -----------------------------------------------------------------------------
// Root-wipe (Y) & rm option flags
// -----------------------------------------------------------------------------

fn strip_home_prefix(tok: &str) -> Option<&str> {
    if let Some(rest) = tok.strip_prefix("${HOME}") {
        return Some(rest);
    }
    if let Some(rest) = tok.strip_prefix("$HOME") {
        let next_is_ident = rest
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_');
        if !next_is_ident {
            return Some(rest);
        }
    }
    None
}

fn rooty(tok: &str) -> Option<&'static str> {
    if tok.is_empty() {
        return None;
    }
    let (base, body) = if tok == "~" || tok.starts_with("~/") {
        ("home", &tok[1..])
    } else if let Some(rest) = strip_home_prefix(tok) {
        ("home", rest)
    } else if tok.starts_with('/') {
        ("root", tok)
    } else {
        return None;
    };
    let mut segs: Vec<&str> = Vec::new();
    for s in body.split('/') {
        if s.is_empty() || s == "." {
            continue;
        }
        if s == ".." {
            if !segs.is_empty() {
                segs.pop();
            } else if base == "home" {
                return None;
            }
            continue;
        }
        segs.push(if s.contains(['*', '?', '[']) { "*" } else { s });
    }
    if segs.is_empty() || segs == ["*"] {
        Some(base)
    } else {
        None
    }
}

fn rm_opt_flags(rest: &[String]) -> (bool, bool, bool) {
    let mut rec = false;
    let mut frc = false;
    let mut npr = false;
    for w in rest {
        let ws = w.as_str();
        if ws == "--" {
            break;
        }
        if !ws.starts_with('-') || ws == "-" {
            continue;
        }
        if ws.starts_with("--") {
            if ws.len() >= 3 && "--recursive".starts_with(ws) {
                rec = true;
            } else if ws.len() >= 3 && "--force".starts_with(ws) {
                frc = true;
            } else if ws.len() >= 3 && "--no-preserve-root".starts_with(ws) {
                npr = true;
            }
        } else if ws.len() > 1 && ws[1..].bytes().all(|b| b.is_ascii_alphabetic()) {
            if ws[1..].bytes().any(|b| b == b'r' || b == b'R') {
                rec = true;
            }
            if ws[1..].bytes().any(|b| b == b'f') {
                frc = true;
            }
        }
    }
    (rec, frc, npr)
}

fn root_wipe(ws: &[String]) -> bool {
    if ws.is_empty() {
        return false;
    }
    let (head, rest) = shlex_util::peel_busybox(cmd_base(&ws[0]), &ws[1..]);
    if head != "rm" {
        return false;
    }
    let (recursive, _force, _npr) = rm_opt_flags(&rest);
    let targets = operands(&rest, &[]);
    recursive && !targets.is_empty() && targets.iter().any(|t| rooty(t).is_some())
}

// -----------------------------------------------------------------------------
// Parsed Never-list (N)
// -----------------------------------------------------------------------------

fn never_rm(ws: &[String]) -> Option<String> {
    if ws.is_empty() {
        return None;
    }
    let (head, rest) = shlex_util::peel_busybox(cmd_base(&ws[0]), &ws[1..]);
    if head != "rm" {
        return None;
    }
    let (recursive, _force, _npr) = rm_opt_flags(&rest);
    if recursive {
        Some("Recursive delete.".to_string())
    } else {
        None
    }
}

fn never_git(ws: &[String]) -> Option<String> {
    if ws.is_empty() || cmd_base(&ws[0]) != "git" {
        return None;
    }
    let sub = git_sub(&ws[1..]);
    if sub.is_empty() {
        return None;
    }
    let verb = sub[0].as_str();
    let rest = &sub[1..];
    let mut letters = String::new();
    let mut longs: Vec<&str> = Vec::new();
    for w in rest {
        let ws_item = w.as_str();
        if ws_item == "--" {
            break;
        }
        if ws_item.starts_with("--") {
            longs.push(ws_item);
        } else if ws_item.starts_with('-') && ws_item.len() > 1 {
            letters.push_str(&ws_item[1..]);
        }
    }
    let has_long = |names: &[&str]| longs.iter().any(|w| long_is(w, names));
    let force = letters.contains('f') || has_long(&["force"]);
    let whole = rest.iter().any(|w| WHOLE_TREE.contains(&w.as_str()));

    if verb == "branch" && (force || letters.chars().any(|c| matches!(c, 'D' | 'M' | 'C'))) {
        return Some("Force-deleting, force-renaming or resetting a local branch.".to_string());
    }
    if verb == "update-ref" && (letters.contains('d') || has_long(&["delete"])) {
        return Some("Deleting a ref outright.".to_string());
    }
    if verb == "reflog" && matches!(rest.first().map(String::as_str), Some("expire" | "delete")) {
        return Some(
            "Expiring reflog entries, the record that makes discarded commits recoverable."
                .to_string(),
        );
    }
    if verb == "stash" && matches!(rest.first().map(String::as_str), Some("drop" | "clear")) {
        return Some("Dropping stashed work.".to_string());
    }
    if matches!(verb, "filter-repo" | "filter-branch") {
        return Some("Rewriting repository history.".to_string());
    }
    if verb == "worktree" && rest.first().map(String::as_str) == Some("remove") && force {
        return Some("Force-removing a worktree and its uncommitted work.".to_string());
    }
    if verb == "reset" && has_long(&["hard"]) {
        return Some("Discarding uncommitted work.".to_string());
    }
    if matches!(verb, "checkout" | "switch") && (force || has_long(&["discard-changes"])) {
        return Some("Discarding every local change.".to_string());
    }
    if verb == "checkout" && whole {
        return Some("Discarding every local change.".to_string());
    }
    if verb == "restore"
        && whole
        && (letters.contains('W')
            || has_long(&["worktree"])
            || !(letters.contains('S') || has_long(&["staged"])))
    {
        return Some("Discarding every local change.".to_string());
    }
    if verb == "clean" && force && !(letters.contains('n') || has_long(&["dry-run"])) {
        let specs = git_clean_pathspecs(rest);
        if specs.is_empty()
            || specs.iter().any(|sp| {
                WHOLE_TREE.contains(&sp.as_str())
                    || sp.starts_with(':')
                    || sp.contains(['*', '?', '['])
            })
        {
            return Some("Deleting every untracked file in the tree.".to_string());
        }
    }
    None
}

fn never_gh(ws: &[String]) -> Option<String> {
    if ws.is_empty() || cmd_base(&ws[0]) != "gh" {
        return None;
    }
    let rest = &ws[1..];
    let mut i = 0usize;
    while i < rest.len() && rest[i].starts_with('-') {
        i += if GH_OPERAND_FLAGS.contains(&rest[i].as_str()) {
            2
        } else {
            1
        };
    }
    if i >= rest.len() {
        return None;
    }
    let group = rest[i].as_str();
    let tail = &rest[i + 1..];
    let mut verb: Option<&str> = None;
    let mut j = 0usize;
    while j < tail.len() {
        let w = tail[j].as_str();
        if GH_OPERAND_FLAGS.contains(&w) {
            j += 2;
            continue;
        }
        if w.starts_with('-') {
            j += 1;
            continue;
        }
        verb = Some(w);
        break;
    }
    if group == "secret" && matches!(verb, Some("set" | "delete")) {
        return Some("Writing or removing a repository secret.".to_string());
    }
    if group == "repo" && verb == Some("delete") {
        return Some("Deleting a repository.".to_string());
    }
    None
}

fn within(path: &str, top: &str) -> bool {
    path == top || path.starts_with(&format!("{}/", top.trim_end_matches('/')))
}

fn trim_slash_or_root(p: &str) -> String {
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        "/".to_string()
    } else {
        t.to_string()
    }
}

fn guard_dirs_resolved(cfg: &HookConfig) -> BTreeSet<String> {
    let groot = cfg.groot.to_string_lossy();
    let mut out = BTreeSet::new();
    for rel in GUARD_DIRS_REL {
        let lexical = posix_join(&groot, rel);
        let real = posix_realpath(&lexical, &cfg.cwd);
        out.insert(trim_slash_or_root(&lexical));
        out.insert(trim_slash_or_root(&real));
    }
    for x in GUARD_SAMPLES {
        let full = posix_join(&groot, x);
        let real = posix_realpath(&full, &cfg.cwd);
        out.insert(trim_slash_or_root(posix_dirname(&real)));
    }
    for me in &cfg.gself {
        let real = posix_realpath(&me.to_string_lossy(), &cfg.cwd);
        out.insert(trim_slash_or_root(posix_dirname(&real)));
    }
    for ext in protected_external_roots(cfg) {
        out.insert(trim_slash_or_root(&ext));
    }
    out
}

fn dest_covers_guard(dest: Option<&str>, cfg: &HookConfig) -> bool {
    let Some(dest_raw) = dest else {
        return true;
    };
    let d = shlex_util::home_path(dest_raw, &cfg.home);
    if d == "." || d == "./" || d.split('/').any(|s| s == "..") {
        return true;
    }
    let groot = cfg.groot.to_string_lossy();
    let base = if d.starts_with('/') {
        d
    } else {
        posix_join(&groot, &d)
    };
    let real = trim_slash_or_root(&posix_realpath(&base, &cfg.cwd));
    let root = trim_slash_or_root(&groot);
    if within(&root, &real) {
        return true;
    }
    for gd in guard_dirs_resolved(cfg) {
        if within(&real, &gd) || within(&gd, &real) {
            return true;
        }
    }
    false
}

fn dest_of(rest: &[String], shorts: &str, longnames: &[&str]) -> Option<String> {
    for (i, w) in rest.iter().enumerate() {
        let ws = w.as_str();
        if longnames.contains(&ws) && i + 1 < rest.len() {
            return Some(rest[i + 1].clone());
        }
        for ln in longnames {
            if let Some(after) = ws.strip_prefix(ln) {
                if let Some(val) = after.strip_prefix('=') {
                    return Some(val.to_string());
                }
            }
        }
        if !shorts.is_empty() && ws.starts_with('-') && ws.len() >= 2 {
            let b1 = ws.as_bytes()[1];
            if shorts.as_bytes().contains(&b1) {
                if ws.len() == 2 && i + 1 < rest.len() {
                    return Some(rest[i + 1].clone());
                }
                if ws.len() > 2 && !ws[2..].contains('\n') {
                    return Some(ws[2..].to_string());
                }
            }
        }
    }
    None
}

fn extracts_over_guard(ws: &[String], cfg: &HookConfig) -> Option<String> {
    if ws.is_empty() {
        return None;
    }
    let re = regexes();
    let (mut head, mut rest) = shlex_util::peel_busybox(cmd_base(&ws[0]), &ws[1..]);
    if head == "cmake" {
        if let Some(e_idx) = rest.iter().position(|w| w == "-E") {
            let sub = rest.get(e_idx + 1..).unwrap_or(&[]);
            if sub.first().map(String::as_str) == Some("tar") {
                head = "tar".to_string();
                rest = sub.get(1..).unwrap_or(&[]).to_vec();
            }
        }
    }
    let mut letters = String::new();
    let mut longs: Vec<&str> = Vec::new();
    for w in &rest {
        let s = w.as_str();
        if re.short_alpha_flag.is_match(s) {
            letters.push_str(&s[1..]);
        }
        if s.starts_with("--") {
            longs.push(s.split('=').next().unwrap_or(s));
        }
    }

    let dest = match head.as_str() {
        "tar" | "bsdtar" | "gtar" => {
            let (tletters, tlongs, _f, tdest) = tar_info(&rest);
            if !(tletters.contains('x')
                || tlongs
                    .iter()
                    .any(|x| matches!(x.as_str(), "extract" | "get")))
            {
                return None;
            }
            tdest
        }
        "unzip" => {
            if letters.contains('l')
                || letters.contains('t')
                || letters.contains('p')
                || letters.contains('z')
                || letters.contains('Z')
                || (letters.contains('v')
                    && !letters.contains('d')
                    && !letters.contains('o')
                    && !letters.contains('n')
                    && !letters.contains('u')
                    && !letters.contains('f'))
            {
                return None;
            }
            dest_of(&rest, "d", &[])
        }
        "cpio" | "pax"
            if letters.contains('i')
                || letters.contains('r')
                || longs.contains(&"--extract")
                || longs.contains(&"--read") =>
        {
            if head == "pax" && (letters.contains('w') || longs.contains(&"--write")) {
                return None;
            }
            dest_of(&rest, "Cd", DIR_LONGS)
        }
        "patch" => {
            for w in &rest {
                if w == "--" {
                    break;
                }
                if w == "-o"
                    || w == "--output"
                    || w == "--dry-run"
                    || w == "-v"
                    || w == "--version"
                    || w == "-h"
                    || w == "--help"
                    || w.starts_with("--output=")
                    || (w.starts_with("-o") && w.len() > 2 && !w.starts_with("--"))
                {
                    return None;
                }
            }
            dest_of(&rest, "d", DIR_LONGS)
        }
        _ if canon_interp(&head) == "python" => {
            let (mod_name, mod_args) = if let Some(m_idx) = rest.iter().position(|w| w == "-m") {
                (
                    rest.get(m_idx + 1).map(String::as_str).unwrap_or(""),
                    rest.get(m_idx + 2..).unwrap_or(&[]),
                )
            } else {
                let m_idx = rest
                    .iter()
                    .position(|w| w.starts_with("-m") && w.len() > 2 && !w.starts_with("--"))?;
                (&rest[m_idx][2..], rest.get(m_idx + 1..).unwrap_or(&[]))
            };
            if !matches!(mod_name, "tarfile" | "zipfile") {
                return None;
            }
            let e_idx = mod_args.iter().position(|w| {
                matches!(w.as_str(), "-e" | "--extract")
                    || w.starts_with("--extract=")
                    || (w.starts_with("-e") && w.len() > 2 && !w.starts_with("--"))
            })?;
            let e_flag = mod_args[e_idx].as_str();
            let dest_idx = if matches!(e_flag, "-e" | "--extract") {
                e_idx + 2
            } else {
                e_idx + 1
            };
            mod_args
                .get(dest_idx)
                .filter(|d| !d.starts_with('-'))
                .cloned()
        }
        _ => return None,
    };

    if dest_covers_guard(dest.as_deref(), cfg) {
        return Some(
            "Extracting an archive or applying a patch into a directory that holds the hook guard. Its member names are not visible to this hook, so it cannot prove the guard files are untouched; extract into a subdirectory or name the targets."
                .to_string(),
        );
    }
    None
}

fn code_words(ws: &[String]) -> Option<Vec<String>> {
    let head = ws.first().map(|w| cmd_base(w)).unwrap_or("");
    if !(RUNNERS.contains(&head)
        || matches!(canon_interp(head), "python" | "perl" | "ruby" | "php"))
    {
        return None;
    }
    if matches!(head, "eval" | "source" | ".") {
        return Some(ws[1..].to_vec());
    }
    let (phead, prest) = shlex_util::peel_busybox(head, &ws[1..]);
    let extra_files = shell_parse::interp_extra_script_files(&phead, &prest);
    if let Some(body) = inner_body_for_guard(ws) {
        let mut out = vec![body];
        out.extend(extra_files);
        return Some(out);
    }
    let mut codes = shell_parse::inline_code(head, &ws[1..]);
    if !codes.is_empty() {
        codes.extend(extra_files);
        return Some(codes);
    }
    if shlex_util::SHELLS.contains(&phead.as_str()) {
        let mut sh_ws = Vec::with_capacity(1 + prest.len());
        sh_ws.push(phead);
        sh_ws.extend(prest);
        let inv = shlex_util::parse_shell_invocation(&sh_ws);
        let mut out: Vec<String> = sh_ws.get(inv.operand_idx).cloned().into_iter().collect();
        out.extend(inv.rcfiles);
        return Some(out);
    }
    let key = canon_interp(&phead);
    if let Some(op) = shell_parse::interp_first_operand(key, &prest) {
        let mut out = vec![op.to_string()];
        out.extend(extra_files);
        return Some(out);
    }
    if !extra_files.is_empty() {
        return Some(extra_files);
    }
    let first_op = prest
        .iter()
        .find(|w| !w.starts_with('-'))
        .cloned()
        .into_iter()
        .collect();
    Some(first_op)
}

fn fetch_runs(parsed: &ParsedPayload) -> bool {
    let mut fetch_sub = false;
    for sub in &parsed.subs {
        let segs = shlex_util::split_segments(sub);
        let mut any_seg = false;
        for (_j, seg) in segs {
            let (args, _w) = shlex_util::tokenize_seg(&seg);
            if !args.is_empty() {
                any_seg = true;
                let (_assigns, words) = shlex_util::command_words_with_assigns(&args);
                if words
                    .first()
                    .is_some_and(|w| matches!(cmd_base(w), "curl" | "wget"))
                {
                    fetch_sub = true;
                }
            }
        }
        if !any_seg {
            if let Some(first) = sub.split_whitespace().next() {
                if matches!(cmd_base(first), "curl" | "wget") {
                    fetch_sub = true;
                }
            }
        }
    }
    if fetch_sub && parsed.fed_sub {
        return true;
    }
    let re = regexes();
    let mut fetched: BTreeSet<String> = BTreeSet::new();
    let mut env_rc_paths: Vec<String> = Vec::new();
    for v in &parsed.all_views {
        for a in &v.assigns {
            if let Some((k, val)) = a.split_once('=') {
                if matches!(k, "BASH_ENV" | "ENV") && !val.is_empty() {
                    env_rc_paths.push(val.to_string());
                }
            }
        }
        if v.words.is_empty() {
            continue;
        }
        let head = cmd_base(&v.words[0]);
        if matches!(head, "export" | "declare" | "typeset") {
            for w in &v.words[1..] {
                if let Some((k, val)) = w.split_once('=') {
                    if matches!(k, "BASH_ENV" | "ENV") && !val.is_empty() {
                        env_rc_paths.push(val.to_string());
                    }
                }
            }
        }
        if matches!(head, "curl" | "wget") {
            for p in fetch_outputs(head, &v.words[1..]) {
                fetched.insert(posix_basename(&p).to_string());
            }
            for p in &v.writes {
                fetched.insert(posix_basename(p).to_string());
            }
            continue;
        }
        let mut code = code_words(&v.words);
        let mut stage_env_rc: Vec<String> = Vec::new();
        for a in &v.assigns {
            if let Some((k, val)) = a.split_once('=') {
                if matches!(k, "BASH_ENV" | "ENV") && !val.is_empty() {
                    stage_env_rc.push(val.to_string());
                }
            }
        }
        if shlex_util::SHELLS.contains(&head) {
            stage_env_rc.extend(env_rc_paths.iter().cloned());
        }
        if !stage_env_rc.is_empty() {
            if let Some(ref mut c) = code {
                c.extend(stage_env_rc);
            }
        }
        if fetch_sub
            && code.is_some()
            && (code
                .as_ref()
                .is_some_and(|c| c.iter().any(|w| w.contains(SUB_MARK)))
                || re.sub_redir.is_match(&v.seg_text))
        {
            return true;
        }
        if !fetched.is_empty()
            && (code
                .as_ref()
                .is_some_and(|c| c.iter().any(|w| fetched.contains(posix_basename(w))))
                || (v.words[0].contains('/') && fetched.contains(head)))
        {
            return true;
        }
    }
    false
}

// -----------------------------------------------------------------------------
// Inline code & inner body helpers for guard_targets / _fetch_runs
// -----------------------------------------------------------------------------

fn canon_interp(head: &str) -> &str {
    for (prefix, key) in [
        ("python", "python"),
        ("luajit", "luajit"),
        ("lua", "lua"),
        ("ruby", "ruby"),
        ("php", "php"),
        ("perl", "perl"),
    ] {
        if let Some(rest) = head.strip_prefix(prefix) {
            if rest.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                return key;
            }
        }
    }
    head
}

fn inner_body_for_guard(ws: &[String]) -> Option<String> {
    shell_parse::inner_body_static(ws)
}

// -----------------------------------------------------------------------------
// POSIX path & shell quoting utilities
// -----------------------------------------------------------------------------

fn cmd_base(s: &str) -> &str {
    s.rsplit('/').next().unwrap_or(s)
}

fn posix_basename(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

fn posix_dirname(p: &str) -> &str {
    match p.rfind('/') {
        None => "",
        Some(0) => "/",
        Some(i) => {
            let head = &p[..i];
            let trimmed = head.trim_end_matches('/');
            if trimmed.is_empty() {
                head
            } else {
                trimmed
            }
        }
    }
}

fn expand_tilde(p: &str, home: &str) -> String {
    if p.starts_with('~') {
        shlex_util::home_path(p, home)
    } else {
        p.to_string()
    }
}

fn posix_join(base: &str, path: &str) -> String {
    if path.starts_with('/') {
        path.to_string()
    } else if base.is_empty() || base.ends_with('/') {
        format!("{base}{path}")
    } else {
        format!("{base}/{path}")
    }
}

fn posix_normpath(path: &str) -> String {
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
        if comp == ".." {
            if (initial_slashes == 0 && comps.is_empty()) || comps.last() == Some(&"..") {
                comps.push("..");
            } else if !comps.is_empty() {
                comps.pop();
            }
        } else {
            comps.push(comp);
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

fn posix_realpath(path: &str, cwd: &Path) -> String {
    let start = if path.starts_with('/') {
        path.to_string()
    } else {
        posix_join(&cwd.to_string_lossy(), path)
    };
    if let Ok(canon) = fs::canonicalize(&start) {
        return canon.to_string_lossy().into_owned();
    }
    let mut stack: Vec<String> = start
        .split('/')
        .filter(|s| !s.is_empty())
        .rev()
        .map(String::from)
        .collect();
    let mut out: Vec<String> = Vec::new();
    let mut hops = 0usize;
    while let Some(comp) = stack.pop() {
        if comp == "." {
            continue;
        }
        if comp == ".." {
            out.pop();
            continue;
        }
        let cur = if out.is_empty() {
            format!("/{comp}")
        } else {
            format!("/{}/{comp}", out.join("/"))
        };
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() && hops < 40 => {
                if let Ok(target) = fs::read_link(&cur) {
                    hops += 1;
                    let tstr = target.to_string_lossy();
                    if tstr.starts_with('/') {
                        out.clear();
                    }
                    for piece in tstr.split('/').filter(|s| !s.is_empty()).rev() {
                        stack.push(piece.to_string());
                    }
                    continue;
                }
                out.push(comp);
            }
            _ => out.push(comp),
        }
    }
    if out.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", out.join("/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_cfg(root: &str) -> HookConfig {
        HookConfig {
            unit_worktree: Some(root.to_string()),
            dh_self: Some(PathBuf::from("/opt/fleet/runtime/scripts/deny-hook.sh")),
            current_exe: None,
            hook_strict: false,
            hook_readonly: false,
            headless_strict: false,
            goose_mode: false,
            cwd: PathBuf::from(root),
            groot: PathBuf::from(root),
            gself: BTreeSet::from([PathBuf::from("/opt/fleet/runtime/scripts/deny-hook.sh")]),
            egress_sibling: None,
            state_db: None,
            worker_id: "w1".to_string(),
            run_id: "r1".to_string(),
            home: "/home/tester".to_string(),
            cache_dir: None,
            jcode_tool_name: None,
        }
    }

    fn sv(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn awk_program_file_detection() {
        assert!(awk_program_file(&sv(&["awk", "-f", "prog.awk", "in.txt"])).is_some());
        assert!(awk_program_file(&sv(&["gawk", "-E", "prog.awk"])).is_some());
        assert!(awk_program_file(&sv(&["busybox", "awk", "-e", "{print}", "-fp.awk"])).is_some());
        assert!(awk_program_file(&sv(&["awk", "-F:", "{print $1}", "in.txt"])).is_none());
        assert!(awk_program_file(&sv(&["awk", "-v", "f=1", "{print f}"])).is_none());
    }

    #[test]
    fn git_config_laundering_rules() {
        assert!(git_alias_laundering(&[], &sv(&["git", "-c", "alias.p=push", "p"])).is_some());
        assert!(git_alias_laundering(
            &[],
            &sv(&["git", "-c", "remote.origin.mirror=true", "push"])
        )
        .is_some());
        assert!(git_alias_laundering(&[], &sv(&["git", "-c", "core.pager=cat", "log"])).is_none());
        assert!(git_alias_laundering(&[], &sv(&["git", "-c", "core.pager=", "log"])).is_none());
        assert!(git_alias_laundering(&[], &sv(&["git", "-c", "core.pager=sh", "log"])).is_some());
        assert!(
            git_alias_laundering(&sv(&["GIT_CONFIG_KEY_0=alias.x"]), &sv(&["git", "status"]))
                .is_some()
        );
        assert!(git_alias_laundering(
            &sv(&["GIT_CONFIG_PARAMETERS='core.sshCommand=evil'"]),
            &sv(&["git", "fetch"])
        )
        .is_some());
        assert!(git_alias_laundering(&[], &sv(&["git", "config", "alias.p", "push"])).is_some());
        assert!(git_alias_laundering(&[], &sv(&["git", "config", "--get", "alias.p"])).is_none());
    }

    #[test]
    fn self_guard_and_case_folding() {
        let cfg = test_cfg("/tmp/of-hook-test-wt");
        assert!(guarded(".claude/settings.json", false, None, &cfg));
        assert!(guarded(".CLAUDE/SETTINGS.JSON", false, None, &cfg));
        assert!(guarded(".orca/human-grant-pubkey", false, None, &cfg));
        assert!(guarded(".orca/dispatch-pubkey", false, None, &cfg));
        assert!(!guarded(".orca/other.txt", false, None, &cfg));
        assert!(guarded(".orca", true, None, &cfg));
        assert!(guarded(
            "/opt/fleet/runtime/scripts/deny-hook.sh",
            false,
            None,
            &cfg
        ));
        assert!(!guarded("src/main.rs", false, None, &cfg));
        assert!(guarded(
            "settings.json",
            false,
            Some("/tmp/of-hook-test-wt/.claude"),
            &cfg
        ));
    }

    #[test]
    fn guard_targets_commands() {
        let cfg = test_cfg("/tmp/of-hook-test-wt");
        assert!(guard_targets(&sv(&["chmod", "+x", ".claude/settings.json"]), 0, &cfg).is_empty());
        assert!(
            !guard_targets(&sv(&["chmod", "000", ".claude/settings.json"]), 0, &cfg).is_empty()
        );
        assert!(!guard_targets(&sv(&["chmod", "-x", ".claude/settings.json"]), 0, &cfg).is_empty());
        assert!(
            !guard_targets(&sv(&["tar", "cf", ".claude/settings.json", "x"]), 0, &cfg).is_empty()
        );
        assert!(!guard_targets(&sv(&["git", "clean", "-fdx"]), 0, &cfg).is_empty());
        assert_eq!(
            guard_targets(&sv(&["git", "clean", "-fdx", "--", "build/"]), 0, &cfg),
            vec![("build/".to_string(), true)]
        );
    }

    #[test]
    fn rooty_and_root_wipe_cases() {
        assert_eq!(rooty("/"), Some("root"));
        assert_eq!(rooty("/*/"), Some("root"));
        assert_eq!(rooty("/dev/../"), Some("root"));
        assert_eq!(rooty("~"), Some("home"));
        assert_eq!(rooty("~/*"), Some("home"));
        assert_eq!(rooty("~/."), Some("home"));
        assert_eq!(rooty("${HOME}/*"), Some("home"));
        assert_eq!(rooty("$HOME/."), Some("home"));
        assert_eq!(rooty("$HOME_DIR"), None);
        assert_eq!(rooty("~/.."), None);
        assert_eq!(rooty("/tmp/foo"), None);
        assert!(root_wipe(&sv(&["rm", "--rec", "/*/"])));
        assert!(!root_wipe(&sv(&["rm", "-rf", "/tmp/foo"])));
    }

    #[test]
    fn parsed_never_rules() {
        let cfg = test_cfg("/tmp/of-hook-test-wt");
        assert!(never_git(&sv(&["git", "branch", "-D", "feat"])).is_some());
        assert!(never_git(&sv(&["git", "reset", "--hard"])).is_some());
        assert!(never_git(&sv(&["git", "restore", "--staged", "."])).is_none());
        assert!(never_git(&sv(&["git", "restore", "."])).is_some());
        assert!(never_gh(&sv(&["gh", "-R", "o/r", "secret", "set", "K"])).is_some());
        assert!(never_gh(&sv(&["gh", "repo", "delete", "o/r"])).is_some());
        assert!(never_rm(&sv(&["rm", "--rec", "dir"])).is_some());
        assert!(extracts_over_guard(&sv(&["tar", "xf", "a.tar"]), &cfg).is_some());
        assert!(
            extracts_over_guard(&sv(&["tar", "-C", ".claude", "-xf", "a.tar"]), &cfg).is_some()
        );
        assert!(extracts_over_guard(&sv(&["tar", "-C", "sub", "-xf", "a.tar"]), &cfg).is_none());
        assert!(extracts_over_guard(&sv(&["patch", "-o", "out.txt"]), &cfg).is_none());
        assert!(extracts_over_guard(&sv(&["python3", "-mtarfile", "-e", "a.tar"]), &cfg).is_some());
        assert!(extracts_over_guard(&sv(&["python3", "-m", "tarfile", "-ea.tar"]), &cfg).is_some());
        assert!(
            extracts_over_guard(&sv(&["python3", "-m", "tarfile", "-ea.tar", "sub"]), &cfg)
                .is_none()
        );
        let patch_glued = guard_targets(&sv(&["patch", "-o.claude/settings.json"]), 0, &cfg);
        assert!(
            patch_glued
                .iter()
                .any(|(p, _)| p == ".claude/settings.json"),
            "expected glued patch -o target extraction, got: {patch_glued:?}"
        );
    }
}
