- **A process group the caller may not signal is no longer reported gone** (#811). The POSIX
  provider read any error from the `killpg(pgid, 0)` probe as "the group is gone", including
  EPERM, which means members are left that this user may not signal (a `sudo` child). A stop then
  answered `terminated`, with no `killConfirmed: false` and no warning, while that process kept
  writing in the worktree. Only "no such process" now means gone; on EPERM the process table
  decides, so a running foreign member is a survivor (`kill_unconfirmed`, `survivors`). Side
  effects: without `/proc`, an EPERM probe now gives `kill_unconfirmed` after the grace plus 10 s;
  the sandbox-sync wait no longer ends early when a recorded group id now belongs to another
  user's group (it runs to `OPEN_FLEET_SANDBOX_SYNC_GRACE_S`). Not closed, listed for the owner:
  where `/proc` is mounted with `hidepid`, another user's members are invisible and a stop can
  still answer `terminated`.
