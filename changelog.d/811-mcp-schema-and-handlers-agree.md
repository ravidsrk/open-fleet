- **An MCP tool now does what it was asked or says that it cannot** (#811). The native
  `fleet_run_demo` ran the negative-control demo when asked for `first-run`, and the Python one did
  so for any unknown `kind`: both refuse a kind they do not run, and the native schema lists only
  the one it has. `fleet_preflight` requires the `mission` its schema requires (without one it
  answered ok for a mission nobody named). The native `fleet_decisions` no longer lists a `doors`
  argument it never read, and refuses it.
