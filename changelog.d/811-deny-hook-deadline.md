- **A slow, crashed or missing deny hook now blocks the call instead of allowing it** (#811).
  A timed-out hook renders no decision on Claude Code, and a crash or a missing binary was a
  non-blocking error, so a refused command padded to outlast the 30 s limit ran. Both hook
  engines now end an evaluation at 10 s with exit 2 and the reason on stderr
  (`OPEN_FLEET_HOOK_DEADLINE_MS` can only lower it), and every Claude registration this repo
  writes (`open-fleet init`, `deny-hook --settings`, worker worktrees) carries `"timeout": 30`
  and `"onFailure": "block"` (Claude Code 2.1.295 or later); `init` adds both keys to its own
  older entries. Cost: a moved or deleted hook binary blocks every matched call until
  `open-fleet init` is re-run.
