- **A hard link can no longer stand in for a guard file** (#811). `ln .claude/settings.json
  notes.json` was allowed, and a later write to `notes.json` (a redirect, `tee`, the Write or Edit
  tool) rewrote the guard file; the legacy shell hook allowed even the one-command form. Both
  hooks now refuse a hard link whose source is a guard file (`ln` without `-s`, `cp -l`/`--link`,
  `link`), and on unix refuse a write to an existing name that shares a guard file's
  `(st_dev, st_ino)`. A hard link to any other file is still allowed. An interpreter that builds
  the guard path at run time, links it and writes through the link in one program stays a known
  gap, pinned in `tests/test_escape_probe.py` and named in `runtime/threat-model.md`.
