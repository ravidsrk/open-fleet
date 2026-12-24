- **CI runs the Action with a pull request's own engine and with the Python fallback** (#811). Only
  the pinned release was run. Two extra jobs test that wiring; the gate itself is unchanged.
- **CI runs the compiled-binary smoke test with a binary** (#811). The test returned early wherever
  no engine was built, which was every job that ran it.
