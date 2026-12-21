- **A skipped `--auto-nc` is reported as skipped, not as a pass** (#811). Every `skipped_*`
  outcome (empty diff, no production diff, only new files) exits 0 and ran no control, yet
  `verify --auto-nc` printed `OK (...)` and `ci-check` reported verify status `pass`, so a PR that
  only adds files with a test that can never fail showed `verify | PASS`. `verify --auto-nc` now
  prints `SKIPPED (<reason>): no control was executed`, and `ci-check` reports verify status
  `skipped` with `skip_reason` and that line first (the overall verdict is unchanged). A `.txt`
  dependency or build manifest (`requirements*.txt`, `constraints*.txt`, `CMakeLists.txt`) is no
  longer skipped as documentation, on the same rule as the report-only check. `docs/cli-and-mcp.md`
  states the limit.
