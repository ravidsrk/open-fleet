- **`verify --auto-nc` resolves `--base` by exact name, so a ref named `origin/main` cannot fake an empty diff** (#811).
  The base went through git's short-name lookup, which prefers `refs/tags/origin/main` and
  `refs/heads/origin/main` over `refs/remotes/origin/main`: a ref planted at HEAD made the
  base equal the head and a tautological test passed as `skipped_empty_diff`. The base is now
  a full commit id, a full `refs/...` name, or the remote-tracking branch (then the exact local
  branch for a repository with no remote); a short `main` now means `origin/main` when both exist.
