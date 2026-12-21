- **A process whose main thread exited while another thread runs is counted alive** (#811).
  Such a process reads `Z` in `/proc/<pid>/stat` with more than one thread, and its own `cwd` and
  `environ` can no longer be read. Three older sites took the `Z` alone for an exit:
  `containment.py`'s `process_table` (so the sweep and the live-run containment probe missed it),
  and the POSIX provider's orphan proof (`_group_members_under`) and backend probe
  (`_backend_alive`). Each now counts `Z`/`X` as exited only with one thread left, and reads the
  environment or working directory through a thread that still runs.
