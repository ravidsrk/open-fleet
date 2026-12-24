- **`open-fleet ci-check` no longer passes a negative control that it did not run** (#811).
  `--execute-nc` or `--nc-command` without `--manifest` was dropped without a word and the run said
  PASS; so were `--auto-nc` next to `--manifest` and `--test-cmd` without `--auto-nc`. Each is
  refused now, exit 2, in the CLI, the Action and its Python fallback. A check that could not run (an
  unresolvable base, a verifier that timed out) also exits 2; it exited 1, the status of a failed
  check.
