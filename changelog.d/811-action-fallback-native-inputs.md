- **The verify Action's Python fallback refuses `auto-nc`, `test-cmd` and `sarif-file`** (#811).
  Without a native engine the Action ran `open_fleet/ci_action.py`, which has no manifest-free
  auto-nc and writes no SARIF: it dropped those inputs and reported PASS where the native engine
  fails the same tautological test. The fallback now prints an `::error::` line naming the
  input(s) and exits 2; the input descriptions say they need the native engine.
