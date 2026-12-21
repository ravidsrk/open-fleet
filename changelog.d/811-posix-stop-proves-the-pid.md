- **A posix `worker-stop`, `-abandon` or `-release` no longer signals a recycled pid** (#811). A
  dispatch still `running` after its monitor died kept a pid the kernel may have handed to an
  unrelated process group, and the fence sent that group SIGTERM, then SIGKILL. The recorded pid
  is now signalled only while it is still the lane's monitor; otherwise the stop reports
  `pidGroup: "not-ours"` and reaches only a group with a member working in the dispatch's
  worktree or lane.
