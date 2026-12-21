- **The native floor reads untracked files in-process and its hook has a deadline** (#811).
  `open-fleet floor` started one `git diff --no-index` per untracked file, about 2 ms each, so
  ten thousand or more untracked files outran the floor hook's 30 s host timeout and the stop
  ended with no decision. It now lists them once and renders each file's all-added patch
  itself (a FIFO, device or vanished file is exit 2 at once); the hook ends its own run at
  100 s as could-not-run, and `open-fleet init` writes, and raises its older entries to, a
  120 s host timeout. The reference engine keeps its per-file git call for now.
