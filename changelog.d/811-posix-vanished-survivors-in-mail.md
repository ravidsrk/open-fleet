- **Crash recovery names the survivors when it could not confirm the orphan stop** (#811). When
  the liveness sweep (or launch reconcile) found a vanished monitor, it stopped the group the
  monitor left, but a process that outlived SIGKILL (a `sudo` child) was recorded only in the
  lane's `events.jsonl`; the `worker_died` mail read like any vanished monitor and invited a
  respawn into a worktree that process still writes to. The mail's `lastTail` now names the
  survivors and says not to respawn into or remove the worktree until they are gone. A guard in
  `worktree_rm` itself is not part of this change.
