- **A posix stop no longer reports a worker stopped while it can still write** (#811). SIGKILL
  only queues the death: a member of the killed group first finishes the system call it is in,
  so `worker-stop` returned `stopped` while the agent could still truncate, write or rename one
  file (0.18 s later in one CI run; for as long as its I/O stalls in general). The stop now waits
  until no member of the group is left running. When one is still alive 10 s after SIGKILL the
  fence keeps its `stopped` state but reports `termination.pidGroup: "kill_unconfirmed"` with the
  surviving pids, and at the top level `killConfirmed: false` and a `warning` not to salvage,
  remove or respawn into the worktree yet. A group that holds only zombies counts as gone, so a
  stop no longer waits out its 3 s grace (or the 120 s sandbox-sync grace) and sends a needless
  SIGKILL where pid 1 does not reap. Without `/proc` (macOS) the check falls back to `killpg`.
