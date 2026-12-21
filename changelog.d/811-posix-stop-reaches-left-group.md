- **A posix stop now ends the worker's processes that left its process group** (#811).
  `worker-stop` signalled one process group and answered `stopped` / `pidGroup: terminated`
  while a child the agent had started outside that group kept running: the command of a GNU
  `timeout`, a `setsid` child, a job-control background job, a tool command a harness starts in a
  session of its own. On Linux the stop now also ends whatever descends from a member of the
  worker's group proven to be its own, or is still in the session its monitor leads (SIGTERM with
  the group, then SIGSTOP and SIGKILL after the same grace, each process known by pid and start
  time; one that could not be killed is continued), and reports it under
  `termination.descendants`; an unconfirmed kill there sets `killConfirmed: false` as for the
  group. The liveness sweep does the same for the agent a vanished monitor left. Without `/proc`
  only the group is signalled, as before. NOT closed: a process that left the session and whose
  parent exited (a daemon, `setsid -f`), or one the worker had another daemon start. The stop
  lists such a process under `termination.stillCarryingDispatchId` (and `dispatch_id_still_carried`
  in the lane's `events.jsonl`) when its environment still names the dispatch, and does not
  signal it, because that list can hold a daemon others share. `worker_ops.py stop` prints
  `KILL_CONFIRMED=false` and `STILL_CARRYING_DISPATCH_ID=<n>` for such a stop, so an unclean
  `STATE=stopped` is told apart from a clean one.
