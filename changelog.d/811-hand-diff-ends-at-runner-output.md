- **A hand-mutant diff now ends where the runner output begins** (#811). Go's `--- FAIL:` line
  or a `+++ exited with 1 +++` banner after the quoted diff was read as a new file header naming
  a path the unit never changed, so an honest mutant was refused; both engines now count hunk
  lines and stop the diff at the first line that cannot belong to it.
