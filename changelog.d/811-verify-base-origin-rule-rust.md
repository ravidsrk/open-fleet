- **The Rust engine resolves a manifest `--base` by the documented origin rule** (#811). For the
  ancestry, base-binding and symbol checks of `verify --manifest`, the Rust engine also anchored a
  full commit id, another remote's ref (`upstream/main`) or a local `refs/...` name, where the
  Python reference and `docs/verify-gate.md` read every spelling as a branch on origin. The exit
  codes differed in 5 of 13 spellings. Rust now follows the documented rule: `main`, `origin/main`
  and `refs/remotes/origin/main` name `refs/remotes/origin/main`, and any other spelling names a
  branch origin does not hold, so the advisory lane notes the skipped ancestry check and a lane
  claiming soundness fails closed instead of passing trivially on a commit-id base. `--auto-nc`
  keeps its wider reading. Teaching both engines commit ids and other remotes is left for a later
  decision.
