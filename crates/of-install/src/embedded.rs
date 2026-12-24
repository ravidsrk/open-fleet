//! Embedded canonical Markdown catalog and atomic materializer.
//!
//! Allows the standalone `open-fleet` binary to run zero-clone outside any git
//! checkout by extracting the compile-time embedded catalog (`skills/`,
//! `playbooks/`, `runtime/*.md`, JSON metadata, retained run index, routing
//! benchmark, and UI HTML) once into `~/.open-fleet/catalog/<version>-<sha12>/`.

use std::env;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

include!(concat!(env!("OUT_DIR"), "/embedded_catalog.rs"));

const STAMP_FILE: &str = ".embedded-catalog-complete";
static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn embedded_file_count() -> usize {
    EMBEDDED_FILES.len()
}

pub fn embedded_file(rel: &str) -> Option<&'static [u8]> {
    EMBEDDED_FILES
        .binary_search_by_key(&rel, |(k, _)| *k)
        .ok()
        .map(|idx| EMBEDDED_FILES[idx].1)
}

#[cfg(unix)]
fn current_euid() -> u32 {
    extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: `geteuid()` is a standard POSIX libc call with no preconditions.
    unsafe { geteuid() }
}

fn current_user_tag() -> String {
    #[cfg(unix)]
    {
        format!("uid-{}", current_euid())
    }
    #[cfg(not(unix))]
    {
        let raw = env::var("USERNAME")
            .or_else(|_| env::var("USER"))
            .unwrap_or_default();
        let cleaned: String = raw
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if cleaned.is_empty() {
            "user".to_string()
        } else {
            cleaned
        }
    }
}

fn default_cache_base_inner() -> (PathBuf, bool) {
    if let Ok(explicit) = env::var("OPEN_FLEET_CACHE_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return (PathBuf::from(trimmed), false);
        }
    }
    if let Some(home) = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
    {
        return (PathBuf::from(home).join(".open-fleet"), false);
    }
    (
        env::temp_dir().join(format!("open-fleet-{}", current_user_tag())),
        true,
    )
}

pub fn default_cache_base() -> PathBuf {
    default_cache_base_inner().0
}

fn ensure_safe_dir(dir: &Path, enforce_private: bool) -> Result<(), String> {
    for _ in 0..8 {
        match fs::symlink_metadata(dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "refusing cache directory {}: path is a symlink",
                        dir.display()
                    ));
                }
                if !meta.is_dir() {
                    return Err(format!(
                        "refusing cache directory {}: not a directory",
                        dir.display()
                    ));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    let expected_uid = current_euid();
                    if meta.uid() != expected_uid {
                        return Err(format!(
                            "refusing cache directory {}: owned by uid {}, expected uid {}",
                            dir.display(),
                            meta.uid(),
                            expected_uid
                        ));
                    }
                    let mode = meta.mode() & 0o777;
                    if enforce_private && (mode & 0o077) != 0 {
                        return Err(format!(
                            "refusing cache directory {}: insecure permissions {:04o} (expected 0700)",
                            dir.display(),
                            mode
                        ));
                    }
                    if (mode & 0o002) != 0 {
                        return Err(format!(
                            "refusing cache directory {}: world-writable ({:04o})",
                            dir.display(),
                            mode
                        ));
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = enforce_private;
                }
                return Ok(());
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if let Some(parent) = dir.parent() {
                    if !parent.as_os_str().is_empty() && !parent.exists() {
                        fs::create_dir_all(parent)
                            .map_err(|err| format!("mkdir {}: {err}", parent.display()))?;
                    }
                }
                #[cfg_attr(not(unix), allow(unused_mut))]
                let mut builder = fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                match builder.create(dir) {
                    Ok(()) => {
                        // Loop once more to verify metadata (catches TOCTOU races).
                        continue;
                    }
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(err) => return Err(format!("mkdir {}: {err}", dir.display())),
                }
            }
            Err(e) => return Err(format!("stat {}: {e}", dir.display())),
        }
    }
    Err(format!(
        "failed to securely create or verify cache directory {}",
        dir.display()
    ))
}

fn validate_rel_path(rel: &str) -> Result<PathBuf, String> {
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(format!("embedded path must be relative: {rel}"));
    }
    let mut clean = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            _ => return Err(format!("unsafe embedded catalog path: {rel}")),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("empty embedded catalog path".to_string());
    }
    Ok(clean)
}

fn expected_stamp(engine_version: &str) -> String {
    format!("{engine_version}:{EMBEDDED_CATALOG_SHA256}\n")
}

fn is_materialized(target: &Path, stamp: &str) -> bool {
    let Ok(meta) = fs::symlink_metadata(target) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    if !target.join("skills").is_dir()
        || !target.join("playbooks").is_dir()
        || !target.join("runtime").is_dir()
    {
        return false;
    }
    fs::read_to_string(target.join(STAMP_FILE))
        .map(|s| s == stamp)
        .unwrap_or(false)
}

/// Put back the files a materialized catalog lost: one that is missing, or empty where the embedded
/// one is not. The stamp says only that the tree was complete once (AR-94, #811). A file with
/// content is left alone, also when it differs, because the skill links in a user's harness point
/// into this tree and an edit made through one is theirs; nothing is deleted, and nothing is
/// written through a link.
fn restore_lost_files(target: &Path) -> Result<(), String> {
    for (rel, bytes) in EMBEDDED_FILES {
        let clean = validate_rel_path(rel)?;
        let dst = target.join(&clean);
        let lost = match fs::symlink_metadata(&dst) {
            Ok(meta) => meta.is_file() && meta.len() == 0 && !bytes.is_empty(),
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        };
        let parents = clean.parent().map(Path::ancestors);
        let through_a_link = parents.into_iter().flatten().any(|dir| {
            !dir.as_os_str().is_empty()
                && fs::symlink_metadata(target.join(dir))
                    .is_ok_and(|meta| meta.file_type().is_symlink())
        });
        if !lost || through_a_link {
            continue;
        }
        let parent = dst.parent().unwrap_or(target);
        let restored = fs::create_dir_all(parent).and_then(|()| {
            let tmp = unique_sibling(parent, ".restore");
            fs::write(&tmp, bytes)
                .and_then(|()| fs::rename(&tmp, &dst))
                .inspect_err(|_| {
                    let _ = fs::remove_file(&tmp);
                })
        });
        restored.map_err(|e| format!("cannot restore {}: {e}", dst.display()))?;
    }
    Ok(())
}

fn unique_sibling(parent: &Path, prefix: &str) -> PathBuf {
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    parent.join(format!("{prefix}-{}-{nonce}-{seq}", std::process::id()))
}

/// Materialize the embedded catalog into `<cache_base>/catalog/<version>-<sha12>/`.
///
/// Idempotent and concurrency-safe: if the version+digest stamp already matches,
/// writes only what the tree has lost since. Otherwise stages into a unique
/// sibling temp directory and atomically renames into place without ever deleting
/// an already-valid catalog directory.
pub fn materialize_catalog(
    cache_base: Option<&Path>,
    engine_version: &str,
) -> Result<PathBuf, String> {
    if EMBEDDED_FILES.is_empty() {
        return Err("embedded catalog is empty in this binary build".to_string());
    }
    let (base, temp_fallback) = match cache_base {
        Some(p) => (p.to_path_buf(), false),
        None => default_cache_base_inner(),
    };
    ensure_safe_dir(&base, temp_fallback)?;

    let sha12 = &EMBEDDED_CATALOG_SHA256[..12.min(EMBEDDED_CATALOG_SHA256.len())];
    let catalog_parent = base.join("catalog");
    ensure_safe_dir(&catalog_parent, false)?;

    let target = catalog_parent.join(format!("{engine_version}-{sha12}"));
    let stamp = expected_stamp(engine_version);

    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing embedded catalog target {}: path is a symlink",
                target.display()
            ));
        }
    }

    if is_materialized(&target, &stamp) {
        restore_lost_files(&target)?;
        return Ok(target);
    }

    let stage = unique_sibling(&catalog_parent, ".staging");
    fs::create_dir(&stage).map_err(|e| format!("mkdir {}: {e}", stage.display()))?;

    let write_res: Result<(), String> = (|| {
        for (rel, bytes) in EMBEDDED_FILES {
            let clean = validate_rel_path(rel)?;
            let dst = stage.join(&clean);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
            }
            fs::write(&dst, bytes).map_err(|e| format!("write {}: {e}", dst.display()))?;
        }
        fs::write(stage.join(STAMP_FILE), &stamp)
            .map_err(|e| format!("write {}: {e}", stage.join(STAMP_FILE).display()))?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_dir_all(&stage);
        return Err(err);
    }

    // Fast path: another concurrent caller already materialized a valid target.
    if is_materialized(&target, &stamp) {
        let _ = fs::remove_dir_all(&stage);
        return Ok(target);
    }

    // Attempt direct atomic promotion without touching any existing valid target.
    match fs::rename(&stage, &target) {
        Ok(()) => Ok(target),
        Err(first_err) => {
            if is_materialized(&target, &stamp) {
                let _ = fs::remove_dir_all(&stage);
                return Ok(target);
            }
            match fs::symlink_metadata(&target) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    let _ = fs::remove_dir_all(&stage);
                    Err(format!(
                        "refusing embedded catalog target {}: path is a symlink",
                        target.display()
                    ))
                }
                Ok(_) => {
                    // Target exists but is corrupt/incomplete: move it aside atomically,
                    // promote our staged catalog, and then remove the stale copy.
                    let stale = unique_sibling(&catalog_parent, ".stale");
                    if fs::rename(&target, &stale).is_ok() {
                        match fs::rename(&stage, &target) {
                            Ok(()) => {
                                let _ = fs::remove_dir_all(&stale);
                                Ok(target)
                            }
                            Err(second_err) => {
                                let _ = fs::remove_dir_all(&stale);
                                let _ = fs::remove_dir_all(&stage);
                                if is_materialized(&target, &stamp) {
                                    Ok(target)
                                } else {
                                    Err(format!(
                                        "rename {} -> {}: {second_err}",
                                        stage.display(),
                                        target.display()
                                    ))
                                }
                            }
                        }
                    } else if is_materialized(&target, &stamp) {
                        let _ = fs::remove_dir_all(&stage);
                        Ok(target)
                    } else {
                        match fs::rename(&stage, &target) {
                            Ok(()) => Ok(target),
                            Err(retry_err) => {
                                let _ = fs::remove_dir_all(&stage);
                                if is_materialized(&target, &stamp) {
                                    Ok(target)
                                } else {
                                    Err(format!(
                                        "rename {} -> {}: {retry_err}",
                                        stage.display(),
                                        target.display()
                                    ))
                                }
                            }
                        }
                    }
                }
                Err(_) => match fs::rename(&stage, &target) {
                    Ok(()) => Ok(target),
                    Err(_) => {
                        let _ = fs::remove_dir_all(&stage);
                        if is_materialized(&target, &stamp) {
                            Ok(target)
                        } else {
                            Err(format!(
                                "rename {} -> {}: {first_err}",
                                stage.display(),
                                target.display()
                            ))
                        }
                    }
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier, Mutex};
    use std::thread;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn embedded_catalog_contains_missions_routing_and_materializes_idempotently() {
        assert!(
            embedded_file_count() >= 100,
            "expected >= 100 embedded catalog files, got {}",
            embedded_file_count()
        );
        assert_eq!(EMBEDDED_CATALOG_SHA256.len(), 64);
        assert!(embedded_file("skills/ship-it/SKILL.md").is_some());
        assert!(embedded_file("runtime/providers/capabilities.json").is_some());
        assert!(embedded_file("runtime/quarantine.json").is_some());
        assert!(embedded_file("open_fleet/ui_assets/index.html").is_some());
        assert!(
            embedded_file("evals/routing.json").is_some(),
            "evals/routing.json must be embedded for standalone intent routing"
        );

        let tmp = env::temp_dir().join(format!("of-embedded-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let dir1 = materialize_catalog(Some(&tmp), "0.7.0").expect("first materialize");
        let dir2 = materialize_catalog(Some(&tmp), "0.7.0").expect("second materialize");
        assert_eq!(dir1, dir2);
        assert!(dir1.join("skills/review-it/SKILL.md").is_file());
        assert!(dir1.join("runtime/quarantine.json").is_file());
        assert!(dir1.join("evals/routing.json").is_file());
        assert!(dir1.join(STAMP_FILE).is_file());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn concurrent_materialize_catalog_never_destroys_valid_target() {
        let tmp = env::temp_dir().join(format!(
            "of-embedded-race-test-{}-{}",
            std::process::id(),
            STAGE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&tmp);
        let threads = 8usize;
        let barrier = Arc::new(Barrier::new(threads));
        let mut handles = Vec::with_capacity(threads);

        for _ in 0..threads {
            let b = Arc::clone(&barrier);
            let base = tmp.clone();
            handles.push(thread::spawn(move || {
                b.wait();
                let dir = materialize_catalog(Some(&base), "1.1.0-race")
                    .expect("concurrent materialize_catalog must succeed");
                // Immediately read files inside the materialized catalog to prove
                // no racing thread deleted or corrupted it under our feet.
                assert!(
                    dir.join("skills/review-it/SKILL.md").is_file(),
                    "SKILL.md missing after concurrent materialize"
                );
                assert!(
                    dir.join("evals/routing.json").is_file(),
                    "evals/routing.json missing after concurrent materialize"
                );
                assert!(
                    dir.join(STAMP_FILE).is_file(),
                    "stamp file missing after concurrent materialize"
                );
                dir
            }));
        }

        let results: Vec<PathBuf> = handles
            .into_iter()
            .map(|h| h.join().expect("thread panicked"))
            .collect();
        for path in &results {
            assert_eq!(path, &results[0]);
        }

        // Verify no leftover staging or stale directories remain.
        let catalog_parent = tmp.join("catalog");
        let entries: Vec<String> = fs::read_dir(&catalog_parent)
            .expect("readdir catalog")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            entries.len(),
            1,
            "expected only final target dir, found {entries:?}"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn materialize_heals_corrupt_target_atomically() {
        let tmp = env::temp_dir().join(format!(
            "of-embedded-heal-test-{}-{}",
            std::process::id(),
            STAGE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&tmp);
        let sha12 = &EMBEDDED_CATALOG_SHA256[..12];
        let corrupt = tmp.join("catalog").join(format!("1.1.0-heal-{sha12}"));
        fs::create_dir_all(&corrupt).expect("mkdir corrupt");
        fs::write(corrupt.join("junk.txt"), b"partial").expect("write junk");

        let dir = materialize_catalog(Some(&tmp), "1.1.0-heal").expect("heal materialize");
        assert_eq!(dir, corrupt);
        assert!(!dir.join("junk.txt").exists());
        assert!(dir.join("skills/ship-it/SKILL.md").is_file());
        assert!(dir.join(STAMP_FILE).is_file());
        let _ = fs::remove_dir_all(&tmp);
    }

    /// AR-94 (#811): the stamp alone vouched for a tree that had lost files since.
    #[test]
    fn materialize_restores_lost_files_and_keeps_the_users_edits() {
        let tmp = env::temp_dir().join(format!(
            "of-embedded-restore-test-{}-{}",
            std::process::id(),
            STAGE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&tmp);
        let dir = materialize_catalog(Some(&tmp), "1.1.0-restore").expect("materialize");
        let missing = "skills/review-it/SKILL.md";
        let emptied = "skills/ship-it/SKILL.md";
        let edited = "skills/map-it/SKILL.md";
        fs::remove_dir_all(dir.join("skills/review-it")).expect("rm");
        fs::write(dir.join(emptied), b"").expect("truncate");
        fs::write(dir.join(edited), b"mine").expect("edit");
        fs::write(dir.join("skills/notes.txt"), b"mine too").expect("add");

        let again = materialize_catalog(Some(&tmp), "1.1.0-restore").expect("restore");
        assert_eq!(again, dir);
        for rel in [missing, emptied] {
            assert_eq!(
                fs::read(dir.join(rel)).expect(rel),
                embedded_file(rel).expect(rel),
                "{rel}"
            );
        }
        assert_eq!(fs::read(dir.join(edited)).expect("edited"), b"mine");
        assert_eq!(
            fs::read(dir.join("skills/notes.txt")).expect("added"),
            b"mine too"
        );

        // A directory the user replaced with a link is theirs: nothing is written through it.
        #[cfg(unix)]
        {
            let elsewhere = tmp.join("elsewhere");
            fs::create_dir_all(&elsewhere).expect("mkdir");
            fs::remove_dir_all(dir.join("skills/review-it")).expect("rm");
            std::os::unix::fs::symlink(&elsewhere, dir.join("skills/review-it")).expect("link");
            materialize_catalog(Some(&tmp), "1.1.0-restore").expect("with a link");
            assert_eq!(fs::read_dir(&elsewhere).expect("ls").count(), 0);
        }
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn default_cache_base_never_uses_shared_tmp_dot_open_fleet() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let saved_cache = env::var_os("OPEN_FLEET_CACHE_DIR");
        let saved_home = env::var_os("HOME");
        let saved_profile = env::var_os("USERPROFILE");

        env::remove_var("OPEN_FLEET_CACHE_DIR");
        env::remove_var("HOME");
        env::remove_var("USERPROFILE");

        let base = default_cache_base();

        if let Some(v) = saved_cache {
            env::set_var("OPEN_FLEET_CACHE_DIR", v);
        }
        if let Some(v) = saved_home {
            env::set_var("HOME", v);
        }
        if let Some(v) = saved_profile {
            env::set_var("USERPROFILE", v);
        }

        assert_ne!(
            base,
            env::temp_dir().join(".open-fleet"),
            "must never fall back to world-shared /tmp/.open-fleet"
        );
        let name = base
            .file_name()
            .and_then(|s| s.to_str())
            .expect("base filename");
        assert!(
            name.starts_with("open-fleet-"),
            "expected per-user open-fleet-* directory, got {base:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn materialize_refuses_symlink_cache_and_enforces_0700_private_fallback() {
        use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

        let tmp = env::temp_dir().join(format!(
            "of-embedded-sym-test-{}-{}",
            std::process::id(),
            STAGE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).expect("mkdir");

        // 1. Symlink cache_base must be refused.
        let real_dir = tmp.join("real");
        fs::create_dir_all(&real_dir).expect("mkdir real");
        let link_base = tmp.join("link-base");
        symlink(&real_dir, &link_base).expect("symlink");
        let err = materialize_catalog(Some(&link_base), "1.1.0-sym").unwrap_err();
        assert!(
            err.contains("symlink"),
            "expected symlink refusal, got {err}"
        );

        // 2. Private fallback directory must be created with 0700 and refuse looser modes.
        let priv_dir = tmp.join("private-fallback");
        ensure_safe_dir(&priv_dir, true).expect("create private fallback");
        let mode = fs::symlink_metadata(&priv_dir).expect("stat").mode() & 0o777;
        assert_eq!(mode, 0o700, "private fallback must be 0700, got {mode:04o}");

        fs::set_permissions(&priv_dir, fs::Permissions::from_mode(0o755)).expect("chmod");
        let mode_err = ensure_safe_dir(&priv_dir, true).unwrap_err();
        assert!(
            mode_err.contains("insecure permissions"),
            "expected insecure permissions refusal, got {mode_err}"
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
