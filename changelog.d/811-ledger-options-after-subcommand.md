- **`decisions.py` reads `--file`, `--doors` and `--pin-ref` after the subcommand too** (#811).
  `decisions.py append --file X ...` exited 2 where the native engine appended; both orders now
  work, and the option after the subcommand wins when both are given.
