- **A process that exits while the process table is read no longer makes the table unreadable**
  (#811). Since the main-thread fix, `containment.py`'s `environ_of` and the POSIX provider's
  `_cwd_of` listed `/proc/<pid>/task` with `pathlib`'s `glob` for every process on every scan,
  and `glob` lets the error of a process reaped mid-scan out (`ENOENT` on Python 3.11, `ESRCH`
  on 3.11 and 3.12). One unrelated process exiting at the wrong moment then made a sweep with
  nothing left to end answer "not vouched": a WIP-curve dry run stopped `orphan-alive` and a
  first-run teardown read "not verified" in CI, and a worker stop could raise after recording
  its fence and before it signalled the group. Both now list threads with `os.listdir`, only
  when the process's own file gave nothing, and read a vanished directory as a process that has
  gone. In the process table a thread directory that cannot be read for any other reason still
  fails the scan, on every Python (3.12 and 3.13 had swallowed it and vouched).
