- **The floor hook `open-fleet init` installs now blocks a stop on floor violations** (#811).
  The host blocks a `Stop` or `TaskCompleted` only on exit 2, but the installed
  `open-fleet floor --quiet` exited 1 on findings, so the turn ended and the violations were
  never shown, and it exited 2 outside a git work tree, refusing every stop. `init` now wires
  `open-fleet hook --mode floor`: findings exit 2 with the list on stderr, a clean tree or a
  directory that is no git work tree exits 0, and any other failure to run exits 2 once, then 0
  with a warning on a stop that already continued (`stop_hook_active`). Re-running `init`
  rewrites the old entries in place. `open-fleet floor` keeps its 0/1/2 exit codes for CI.
