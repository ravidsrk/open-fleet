//! Worktree boundary, lexical normalization, symlink-chain resolution, and glob expansion
//! for `of-hook` — native Rust port of `runtime/scripts/deny-hook.sh` `L5735-5829` & `L6690-6770`.

use crate::guard_rules::{extglob_can_match_leading_dot, segment_glob_matches};
use std::fs;
use std::path::{Path, PathBuf};

const MAX_SYMLINK_HOPS: usize = 32;
const MAX_GLOB_MATCHES: usize = 64;
const MAX_GLOB_VISITS: usize = 2048;
const MAX_GLOB_META_SEGS: usize = 8;

const SYMLINK_CYCLE_ERR: &str =
    "deny-hook: the write target is a symlink chain over 32 links deep, or a cycle. Fail-closed.";
const UNRESOLVABLE_ERR: &str =
    "deny-hook: the write target could not be resolved to an absolute path. Fail-closed.";
const EDIT_OUTSIDE_ERR: &str = "deny-hook: this worker may only write inside its own worktree. The target resolves outside the unit boundary.";
const BASH_OUTSIDE_ERR: &str = "deny-hook: this worker may only write inside its own worktree. A shell redirect or tee destination names an absolute path outside the unit boundary.";
const GLOB_CAP_ERR: &str =
    "deny-hook: glob write target expands to more than 64 paths; fail-closed.";

/// Normalize host-OS path syntax into forward-slash form (stripping Windows `\\?\` verbatim
/// prefixes on Windows while leaving Unix filenames untouched).
pub(crate) fn normalize_host_path(s: &str) -> String {
    #[cfg(windows)]
    {
        let slash = s.replace('\\', "/");
        if let Some(unc) = slash.strip_prefix("//?/UNC/") {
            return format!("//{unc}");
        }
        if let Some(rest) = slash.strip_prefix("//?/") {
            return rest.to_string();
        }
        slash
    }
    #[cfg(not(windows))]
    {
        s.to_string()
    }
}

fn is_win_drive_abs(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

pub(crate) fn is_abs_path(s: &str) -> bool {
    #[cfg(windows)]
    {
        s.starts_with('/') || s.starts_with('\\') || is_win_drive_abs(s)
    }
    #[cfg(not(windows))]
    {
        s.starts_with('/')
    }
}

fn trim_trailing_slashes(s: &str) -> &str {
    let trimmed = s.trim_end_matches('/');
    if trimmed.is_empty() && s.starts_with('/') {
        "/"
    } else if is_win_drive_abs(s) && trimmed.len() == 2 && s.len() > 2 && s.as_bytes()[2] == b'/' {
        &s[..3]
    } else {
        trimmed
    }
}

/// POSIX `dirname` on raw string segments (preserving `.` and `..` verbatim).
pub(crate) fn posix_dirname(s: &str) -> String {
    if s.is_empty() {
        return ".".to_string();
    }
    let norm = normalize_host_path(s);
    let t = trim_trailing_slashes(&norm);
    if t == "/" || (is_win_drive_abs(t) && (t.len() == 2 || t.len() == 3)) {
        return t.to_string();
    }
    match t.rfind('/') {
        None => ".".to_string(),
        Some(0) => "/".to_string(),
        Some(pos) => {
            if pos == 2 && is_win_drive_abs(t) {
                t[..3].to_string()
            } else {
                trim_trailing_slashes(&t[..pos]).to_string()
            }
        }
    }
}

/// POSIX `basename` on raw string segments (preserving `.` and `..` verbatim).
pub(crate) fn posix_basename(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let norm = normalize_host_path(s);
    let t = trim_trailing_slashes(&norm);
    if t == "/" || (is_win_drive_abs(t) && (t.len() == 2 || t.len() == 3)) {
        return t.to_string();
    }
    match t.rfind('/') {
        None => t.to_string(),
        Some(pos) => t[pos + 1..].to_string(),
    }
}

/// Collapses `.` and `..` lexically into an absolute path without touching the filesystem
/// or performing any glob expansion on path segments.
pub fn lexical_abs(path: &str, cwd: &Path) -> PathBuf {
    let p_norm = normalize_host_path(path);
    let c_norm = normalize_host_path(&cwd.to_string_lossy());
    let full = if is_abs_path(&p_norm) {
        p_norm
    } else if cwd.is_absolute() || is_abs_path(&c_norm) {
        format!("{c_norm}/{p_norm}")
    } else {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        let b_norm = normalize_host_path(&base.to_string_lossy());
        format!("{b_norm}/{c_norm}/{p_norm}")
    };

    #[cfg(windows)]
    let (prefix, rest) = if is_win_drive_abs(&full) {
        let drive = full.as_bytes()[0].to_ascii_uppercase() as char;
        let tail = full[2..].trim_start_matches('/');
        (format!("{drive}:/"), tail)
    } else if let Some(unc) = full.strip_prefix("//") {
        ("//".to_string(), unc)
    } else {
        ("/".to_string(), full.as_str())
    };
    #[cfg(not(windows))]
    let (prefix, rest) = ("/".to_string(), full.as_str());

    let mut segs: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segs.pop();
            }
            other => segs.push(other),
        }
    }

    if segs.is_empty() {
        PathBuf::from(prefix)
    } else {
        PathBuf::from(format!("{prefix}{}", segs.join("/")))
    }
}

/// Walks up until an existing directory is found, canonicalizes it physically, then appends
/// the remaining non-existent tail and collapses `.` / `..` via `lexical_abs`.
pub fn resolve_dir(path: &str, cwd: &Path) -> PathBuf {
    if path.is_empty() {
        return PathBuf::new();
    }
    let p_norm = normalize_host_path(path);
    let c_norm = normalize_host_path(&cwd.to_string_lossy());
    let mut d = if is_abs_path(&p_norm) {
        p_norm
    } else {
        format!("{c_norm}/{p_norm}")
    };

    let mut tail: Vec<String> = Vec::new();
    while !Path::new(&d).is_dir() {
        let parent = posix_dirname(&d);
        if parent == d {
            break;
        }
        tail.push(posix_basename(&d));
        d = parent;
    }

    let real_base = fs::canonicalize(&d).unwrap_or_else(|_| PathBuf::from(&d));
    let real_norm = normalize_host_path(&real_base.to_string_lossy());
    if tail.is_empty() {
        lexical_abs(&real_norm, cwd)
    } else {
        tail.reverse();
        let joined = format!("{real_norm}/{}", tail.join("/"));
        lexical_abs(&joined, cwd)
    }
}

/// Resolves the physical directory holding the final target component of `path`, following
/// symlinks on the final component iteratively up to 32 hops (fail-closed on cycle/overflow).
pub fn resolve_target(path: &str, cwd: &Path) -> Result<PathBuf, String> {
    let mut base = posix_basename(path);
    let mut resolved = resolve_dir(&posix_dirname(path), cwd);
    let mut hops = 0usize;

    while !resolved.as_os_str().is_empty() {
        let res_str = normalize_host_path(&resolved.to_string_lossy());
        let candidate_str =
            if res_str == "/" || (is_win_drive_abs(&res_str) && res_str.ends_with('/')) {
                format!("{res_str}{base}")
            } else {
                format!("{res_str}/{base}")
            };
        let is_link = fs::symlink_metadata(&candidate_str)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        if !is_link {
            break;
        }
        hops += 1;
        if hops > MAX_SYMLINK_HOPS {
            return Err(SYMLINK_CYCLE_ERR.to_string());
        }
        let tgt = match fs::read_link(&candidate_str) {
            Ok(t) => normalize_host_path(&t.to_string_lossy()),
            Err(_) => break,
        };
        if tgt.is_empty() {
            break;
        }
        let tgt_dir = posix_dirname(&tgt);
        resolved = if is_abs_path(&tgt) {
            resolve_dir(&tgt_dir, cwd)
        } else {
            resolve_dir(&format!("{res_str}/{tgt_dir}"), cwd)
        };
        base = posix_basename(&tgt);
    }

    Ok(resolved)
}

fn path_within_bound(real: &Path, bound_norm: &Path) -> bool {
    #[cfg(windows)]
    {
        let r = normalize_host_path(&real.to_string_lossy())
            .trim_end_matches('/')
            .to_ascii_lowercase();
        let b = normalize_host_path(&bound_norm.to_string_lossy())
            .trim_end_matches('/')
            .to_ascii_lowercase();
        r == b || r.starts_with(&format!("{b}/"))
    }
    #[cfg(not(windows))]
    {
        real == bound_norm || real.starts_with(bound_norm)
    }
}

/// Verifies a file-tool write target resolves inside `bound` (exact path component prefix).
pub fn check_edit_target(target: &str, bound: Option<&Path>, cwd: &Path) -> Result<(), String> {
    let Some(bound) = bound else {
        return Ok(());
    };
    let bound_real = fs::canonicalize(bound).unwrap_or_else(|_| bound.to_path_buf());
    let bound_norm = lexical_abs(&normalize_host_path(&bound_real.to_string_lossy()), cwd);
    let real = resolve_target(target, cwd)?;
    if real.as_os_str().is_empty() {
        return Err(UNRESOLVABLE_ERR.to_string());
    }
    if path_within_bound(&real, &bound_norm) {
        Ok(())
    } else {
        Err(EDIT_OUTSIDE_ERR.to_string())
    }
}

fn is_allowed_dev_target(target: &str) -> bool {
    if matches!(
        target,
        "/dev/null"
            | "/dev/zero"
            | "/dev/full"
            | "/dev/tty"
            | "/dev/stdout"
            | "/dev/stderr"
            | "/dev/stdin"
    ) {
        return true;
    }
    if let Some(suf) = target.strip_prefix("/dev/fd/") {
        return !suf.is_empty() && suf.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn has_glob_meta(s: &str) -> bool {
    s.contains('*')
        || s.contains('?')
        || s.contains('[')
        || s.contains("@(")
        || s.contains("+(")
        || s.contains("*(")
        || s.contains("?(")
        || s.contains("!(")
}

fn expand_glob_dfs(
    dir: &Path,
    segs: &[&str],
    trailing_slash: bool,
    visits: &mut usize,
    out: &mut Vec<PathBuf>,
) -> Result<(), String> {
    *visits += 1;
    if *visits > MAX_GLOB_VISITS {
        return Err(GLOB_CAP_ERR.to_string());
    }
    if segs.is_empty() {
        if trailing_slash && !dir.is_dir() {
            return Ok(());
        }
        out.push(dir.to_path_buf());
        if out.len() > MAX_GLOB_MATCHES {
            return Err(GLOB_CAP_ERR.to_string());
        }
        return Ok(());
    }

    let seg = segs[0];
    let rest = &segs[1..];

    if !has_glob_meta(seg) {
        let next = dir.join(seg);
        if seg == "." || seg == ".." {
            if dir.is_dir() {
                expand_glob_dfs(&next, rest, trailing_slash, visits, out)?;
            }
        } else if fs::symlink_metadata(&next).is_ok() || (rest.is_empty() && dir.is_dir()) {
            expand_glob_dfs(&next, rest, trailing_slash, visits, out)?;
        }
        return Ok(());
    }

    let Ok(rd) = fs::read_dir(dir) else {
        return Ok(());
    };
    let mut names: Vec<String> = Vec::new();
    for entry in rd {
        *visits += 1;
        if *visits > MAX_GLOB_VISITS {
            return Err(GLOB_CAP_ERR.to_string());
        }
        if let Ok(e) = entry {
            names.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();

    for name in names {
        if name.starts_with('.') && !seg.starts_with('.') && !extglob_can_match_leading_dot(seg) {
            continue;
        }
        if segment_glob_matches(&name, seg) {
            let next = dir.join(&name);
            expand_glob_dfs(&next, rest, trailing_slash, visits, out)?;
        }
    }
    Ok(())
}

fn expand_glob_from(root: &Path, pattern: &str) -> Result<Vec<PathBuf>, String> {
    let norm = normalize_host_path(pattern);
    let trailing_slash = norm.len() > 1 && norm.ends_with('/');
    let segs: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    if segs.iter().filter(|s| has_glob_meta(s)).count() > MAX_GLOB_META_SEGS {
        return Err(GLOB_CAP_ERR.to_string());
    }
    let mut out = Vec::new();
    let mut visits = 0usize;
    expand_glob_dfs(root, &segs, trailing_slash, &mut visits, &mut out)?;
    Ok(out)
}

fn expand_glob_abs(pattern: &str) -> Result<Vec<PathBuf>, String> {
    let norm = normalize_host_path(pattern);
    #[cfg(windows)]
    if is_win_drive_abs(&norm) {
        let drive = norm.as_bytes()[0].to_ascii_uppercase() as char;
        let root = format!("{drive}:/");
        let tail = norm[2..].trim_start_matches('/');
        return expand_glob_from(Path::new(&root), tail);
    }
    expand_glob_from(Path::new("/"), &norm)
}

fn check_bash_single(target: &str, bound: &Path, cwd: &Path) -> Result<(), String> {
    if is_allowed_dev_target(target) {
        return Ok(());
    }
    match check_edit_target(target, Some(bound), cwd) {
        Ok(()) => Ok(()),
        Err(err) if err == EDIT_OUTSIDE_ERR => {
            // A command targeting the worktree root directory itself (e.g. `git restore -- .` or
            // `cd sub && ... ..` normalized to `bound`) has `dirname(target) == bound.parent()`.
            // Allow only when `target` is an existing non-symlink directory that canonicalizes to
            // `bound` itself.
            let target_norm = normalize_host_path(target);
            let cand = lexical_abs(&target_norm, cwd);
            let is_real_dir = fs::symlink_metadata(&cand)
                .map(|m| m.file_type().is_dir() && !m.file_type().is_symlink())
                .unwrap_or(false);
            if is_real_dir {
                let bound_real = fs::canonicalize(bound).unwrap_or_else(|_| bound.to_path_buf());
                let bound_norm =
                    lexical_abs(&normalize_host_path(&bound_real.to_string_lossy()), cwd);
                if let Ok(cand_real) = fs::canonicalize(&cand) {
                    let cand_norm =
                        lexical_abs(&normalize_host_path(&cand_real.to_string_lossy()), cwd);
                    if cand_norm == bound_norm {
                        return Ok(());
                    }
                }
            }
            Err(BASH_OUTSIDE_ERR.to_string())
        }
        Err(err) => Err(err),
    }
}

/// Verifies an absolute or relative Bash redirect or `tee` destination against `bound`,
/// allowlisting standard streams/bit-bucket devices, resolving pre-existing symlinks inside the
/// worktree, and expanding filesystem globs (capped at 64 matches and bounded DFS visits).
pub fn check_bash_write_target(
    target: &str,
    bound: Option<&Path>,
    cwd: &Path,
) -> Result<(), String> {
    let Some(bound) = bound else {
        return Ok(());
    };
    let target_norm = normalize_host_path(target);
    if !is_abs_path(&target_norm) {
        if target_norm.is_empty() || target_norm == "-" {
            return Ok(());
        }
        let bound_real = fs::canonicalize(bound).unwrap_or_else(|_| bound.to_path_buf());
        let bound_norm = lexical_abs(&normalize_host_path(&bound_real.to_string_lossy()), cwd);
        let cwd_real = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        let cwd_norm = lexical_abs(&normalize_host_path(&cwd_real.to_string_lossy()), cwd);
        let eff_cwd = if path_within_bound(&cwd_norm, &bound_norm) {
            cwd
        } else {
            bound
        };
        if has_glob_meta(&target_norm) {
            let matches = expand_glob_from(eff_cwd, &target_norm)?;
            for m in &matches {
                let ms = m.to_string_lossy();
                check_bash_single(&ms, bound, eff_cwd)?;
            }
        }
        return check_bash_single(&target_norm, bound, eff_cwd);
    }
    if has_glob_meta(&target_norm) {
        let matches = expand_glob_abs(&target_norm)?;
        for m in &matches {
            let ms = m.to_string_lossy();
            if ms.as_ref() == target_norm {
                continue;
            }
            check_bash_single(&ms, bound, cwd)?;
        }
    }
    check_bash_single(&target_norm, bound, cwd)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    #[cfg(unix)]
    struct TempDir(PathBuf);
    #[cfg(unix)]
    impl TempDir {
        fn new(tag: &str) -> Self {
            let mut rnd = [0u8; 6];
            getrandom::getrandom(&mut rnd).expect("rnd");
            let p = std::env::temp_dir().join(format!("of-pg-{tag}-{}", hex::encode(rnd)));
            fs::create_dir_all(&p).expect("mkdir");
            Self(fs::canonicalize(&p).unwrap_or(p))
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    #[cfg(unix)]
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn lexical_abs_collapses_dots_without_globbing() {
        let cwd = Path::new("/work/wt");
        assert_eq!(
            lexical_abs("src/../a.py", cwd),
            PathBuf::from("/work/wt/a.py")
        );
        assert_eq!(lexical_abs("/a/b/../../c", cwd), PathBuf::from("/c"));
        assert_eq!(lexical_abs("/../../../etc/x", cwd), PathBuf::from("/etc/x"));
        assert_eq!(
            lexical_abs("/work/wt/.?/.?/f", cwd),
            PathBuf::from("/work/wt/.?/.?/f")
        );
    }

    #[cfg(unix)]
    #[test]
    fn edit_target_enforces_component_prefix_and_symlink_chains() {
        let tmp = TempDir::new("edit");
        let wt = tmp.path().join("wt");
        let wt_other = tmp.path().join("wt-other");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(wt.join("src")).expect("wt");
        fs::create_dir_all(&wt_other).expect("wt-other");
        fs::create_dir_all(&outside).expect("outside");
        fs::write(wt.join("src/a.py"), "x").expect("a");
        fs::write(outside.join("secret.py"), "y").expect("secret");

        assert!(check_edit_target(&wt.join("src/a.py").to_string_lossy(), Some(&wt), &wt).is_ok());
        assert!(check_edit_target(
            &wt.join("src/new/deep/f.py").to_string_lossy(),
            Some(&wt),
            &wt
        )
        .is_ok());
        assert!(
            check_edit_target(&wt_other.join("x.py").to_string_lossy(), Some(&wt), &wt).is_err()
        );
        assert!(
            check_edit_target("src/nonexistent/../../../outside/secret.py", Some(&wt), &wt)
                .is_err()
        );

        let mid = wt.join("src/mid.py");
        symlink(outside.join("secret.py"), &mid).expect("symlink mid");
        let head = wt.join("src/head.py");
        symlink(&mid, &head).expect("symlink head");
        assert!(check_edit_target(&head.to_string_lossy(), Some(&wt), &wt).is_err());

        let cyc_a = wt.join("src/cyc-a");
        let cyc_b = wt.join("src/cyc-b");
        symlink(&cyc_b, &cyc_a).expect("cyc a");
        symlink(&cyc_a, &cyc_b).expect("cyc b");
        let err = check_edit_target(&cyc_a.to_string_lossy(), Some(&wt), &wt).unwrap_err();
        assert!(err.contains("over 32 links deep"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn bash_write_target_checks_dev_and_globs() {
        let tmp = TempDir::new("bash");
        let wt = tmp.path().join("wt");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&wt).expect("wt");
        fs::create_dir_all(&outside).expect("outside");
        fs::write(outside.join("secret"), "y").expect("secret");
        symlink(&outside, wt.join("link")).expect("symlink");

        assert!(check_bash_write_target("rel.txt", Some(&wt), &wt).is_ok());
        assert!(check_bash_write_target("/dev/null", Some(&wt), &wt).is_ok());
        assert!(check_bash_write_target("/dev/fd/2", Some(&wt), &wt).is_ok());
        assert!(check_bash_write_target("/dev/sda", Some(&wt), &wt).is_err());
        assert!(check_bash_write_target("/dev/fd/", Some(&wt), &wt).is_err());
        assert!(check_bash_write_target("/dev/fd/1/../../tmp/pwn", Some(&wt), &wt).is_err());

        let glob_escape = format!("{}/lin*/secret", wt.display());
        let err = check_bash_write_target(&glob_escape, Some(&wt), &wt).unwrap_err();
        assert!(err.contains("redirect"), "{err}");

        let caret_escape = format!("{}/[^x]ink/secret", wt.display());
        let err_caret = check_bash_write_target(&caret_escape, Some(&wt), &wt).unwrap_err();
        assert!(err_caret.contains("redirect"), "{err_caret}");

        let posix_escape = format!("{}/[[:lower:]]ink/secret", wt.display());
        let err_posix = check_bash_write_target(&posix_escape, Some(&wt), &wt).unwrap_err();
        assert!(err_posix.contains("redirect"), "{err_posix}");

        let many = wt.join("many");
        fs::create_dir_all(&many).expect("many");
        for i in 0..66 {
            fs::write(many.join(format!("f{i:02}")), "x").expect("f");
        }
        let glob_cap = format!("{}/f*", many.display());
        let cap_err = check_bash_write_target(&glob_cap, Some(&wt), &wt).unwrap_err();
        assert!(cap_err.contains("more than 64 paths"), "{cap_err}");

        // Worktree root itself (and through a symlinked ancestor like macOS `/var` -> `/private/var`)
        // is within the worktree boundary, while an outside dir or symlink to outside is still refused.
        let alias_parent = tmp.path().join("alias_parent");
        symlink(tmp.path(), &alias_parent).expect("alias_parent");
        let aliased_wt = alias_parent.join("wt");
        assert!(
            check_bash_write_target(&wt.to_string_lossy(), Some(&aliased_wt), &aliased_wt).is_ok()
        );
        assert!(check_bash_write_target(".", Some(&aliased_wt), &aliased_wt).is_ok());
        assert!(check_bash_write_target(
            &outside.to_string_lossy(),
            Some(&aliased_wt),
            &aliased_wt
        )
        .is_err());
        assert!(check_bash_write_target(
            &wt.join("link").to_string_lossy(),
            Some(&aliased_wt),
            &aliased_wt
        )
        .is_err());
    }
}
