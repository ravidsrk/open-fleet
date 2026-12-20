- **`open-fleet init` and `doctor` no longer count a hook whose binary is gone as wired** (#811).
  The installer recognised its own hooks by substrings, so a hook naming a moved
  `open-fleet` binary (which the host cannot start) was reported wired and never repaired,
  and a user hook that merely mentioned the words kept the real hooks from being added. It now
  parses its own command shapes, rewrites a missing absolute executable in place, and the
  doctor checks (Rust and the Python `verify-gate.sh` check) require the named file to exist.
