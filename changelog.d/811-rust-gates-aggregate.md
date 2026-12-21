- **`rust-engine` gets an always-running aggregate job, `rust-gates`, and a red run on `main` now
  files an alert** (#811). The workflow had three jobs and no single context to require, so pull
  requests merged with the Rust engine red, and `alert-on-failure` watched only `validate` and
  `negative-control-demo`. `rust-gates` needs every other job and fails unless each succeeded
  (failed, cancelled and skipped needs all fail it), and the alert now watches `rust-engine`.
  It blocks merges once the owner adds `rust-gates` to `main`'s required status checks
  ([ops](../docs/ops.md#merge-gate)).
