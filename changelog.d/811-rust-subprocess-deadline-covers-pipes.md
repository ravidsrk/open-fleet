- **The Rust engine's subprocess deadline now covers a process that holds the output pipe, and
  `ci-check` bounds its `verify` leg** (#811). `run_proc_bytes` killed the direct child at the
  deadline but then waited, without a bound, for both pipes to close, so a test command that left
  a background process on stdout (`server &`) turned a deadline into however long that process
  lived (17 s for two 8 s phases of `verify --auto-nc`). The wait for the pipes now ends at the
  same deadline and returns 124 with the output read so far. `open-fleet ci-check` ran its
  `verify` child with no deadline at all; it now stops it with returncode 124 at 180 s, or at
  2100 s with `--execute-nc`, as the Python fallback does (see the ci-check verify bound entry).
  No new process group is made, so `verify-gate.sh` still ends the
  verifier's children with it.
