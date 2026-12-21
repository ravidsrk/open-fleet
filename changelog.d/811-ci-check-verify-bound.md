- **`ci-check` and `solo-review` bound their `verify` child by what the executed control may
  take** (#811). The verify child was stopped at 180 s in both engines' `ci-check` (and in the
  Python `solo-review`), while with `--execute-nc` the verifier runs the bound command three
  times under its own 600 s timeout: a valid unit whose bound test takes more than about 60 s a
  run was refused as `timed out after 180s`, and the stopped verifier left the bound command
  running in a scratch checkout. The bound is now 180 s without `--execute-nc` and 2100 s with it
  (what `verify-gate.sh` allows the same verifier), in both engines; the native `solo-review`,
  which had no bound, gets the same pair. The workflow snippet `ci-check --workflow-snippet`
  prints now sets `timeout-minutes: 40`, so the job is not cancelled before the verify child's
  own bound.
