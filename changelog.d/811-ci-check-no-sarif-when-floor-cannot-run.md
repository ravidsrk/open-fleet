- **`ci-check --sarif-out` writes no SARIF log when the floor guard could not run** (#811). An
  unresolvable base left a valid log with zero results, which an `always()` upload to Code
  Scanning reads as a clean scan and uses to close open alerts. `ci-check` now writes none (as
  `floor --sarif-out` already did), removes a stale file at that path, and reports
  `sarif_written: false` with a line saying why in the floor component's JSON.
