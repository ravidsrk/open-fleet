- **The experiment runners treat a process group of zombies as gone** (#811). `scripts/wip_curve.py`
  and `scripts/_ablation_run.py` judged a group by `killpg(pgid, 0)`, which keeps answering for
  members that exited and are not reaped, so where orphans are reaped late or never `kill_group`
  waited out its 10 s and kept the group listed as live. Where `/proc` is this process's own
  process table the members' states now decide, by the posix provider's rule: zombies are gone,
  a process whose main thread exited while another thread runs is alive, and without that table
  the probe decides as before. A refused probe (EPERM) no longer reads as gone: the table decides.
