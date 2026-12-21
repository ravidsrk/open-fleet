- **The POSIX provider reads `/proc` as its process table only when it is this process's own**
  (#811). A `/proc` that exists but is not the caller's table (procfs not mounted in a chroot or
  minimal sandbox, or a pid namespace entered without remounting `/proc`) read as "nothing is
  running", so a stop of a TERM-ignoring agent answered `terminated` at once and never sent
  SIGKILL. `/proc` now counts as the table only when `/proc/self` names the caller's own pid, as
  `spawn_identity` already checks; otherwise the stop falls back to `killpg`, the documented
  no-`/proc` behaviour.
