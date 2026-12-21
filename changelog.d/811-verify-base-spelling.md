- **Python `verify --base origin/main` checks ancestry again** (#811). The Action and the MCP tool
  pass the prefixed form, which the Python engine prefixed a second time
  (`refs/remotes/origin/origin/main`), found no ref, skipped the ancestry and base-binding checks
  and printed `verify: OK`. `main`, `origin/main` and `refs/remotes/origin/main` now name the same
  ref in both engines, as the Rust engine already did.
