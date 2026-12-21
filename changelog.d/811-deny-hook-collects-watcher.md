- **The shell deny hook collects its deadline watcher before it exits** (#811). The watcher that
  enforces the hook's time budget was stopped but never waited for, and it never waited for its
  own `sleep`, so every evaluation left two processes for the adoptive parent. Where pid 1 does
  not reap, 50 tool calls left 100 zombies, and under a pids limit every later call was refused.
  The hook now waits for both, leaves nothing behind, and answers every payload with the same
  exit code and output as before. A hook started with SIGTERM ignored starts no watcher (a shell
  cannot trap that signal, so the watcher could neither stop the hook nor be stopped by it); its
  payload reader's own alarm still refuses a slow payload.
