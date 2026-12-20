- **`open-fleet setup --wire-hooks` gives the verify gate the same 2400 s host limit as the plugin hooks** (#811).
  It wired the `Stop` and `TaskCompleted` gate with `"timeout": 120` against the gate's own
  2100 s verifier deadline, so the host cancelled any verification longer than two minutes and
  the stop went through without a decision. The gate path is now shell-quoted, so a checkout
  path with a space no longer splits into the wrong words. Re-run `setup --wire-hooks` to
  replace the old entries.
