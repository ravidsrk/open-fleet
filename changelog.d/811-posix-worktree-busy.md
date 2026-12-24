- **The posix runtime no longer removes a worktree from under a live worker** (#811). `worktree rm`
  deleted the directory of a dispatch that was still ready, running or retained. It is refused now
  (`worktree_busy`), also with `--force`, until the worker is stopped.
