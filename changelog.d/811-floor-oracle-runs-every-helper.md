- **The floor parity oracle runs the native binary for every test it counts** (#811).
  `scripts/rust_floor_oracle.py` redirected only the test module's `run_guard`; the 54 tests
  through `run_main` still ran the reference engine in-process and passed whatever the native
  engine did. `run_main` now runs the binary too; three tests that inspect the reference
  engine's internals through mocks are skipped by name. `tests/test_rust_floor_oracle.py`
  pins it, which also makes the reference in `CLI-CONTRACT.md` true.
