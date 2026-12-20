- **`open-fleet init` no longer deletes a real directory or file at a skill destination** (#811).
  It removed whatever sat at `<skills>/<mission>` recursively, with no backup, and did so before
  a later step (an unsafe or invalid `settings.json`) could fail the run. Now every destination
  and every settings file is checked before the first write: a symlink is replaced as before, a
  real directory only when it carries the `.open-fleet-installed` marker that `--mode copy` now
  writes or is identical to the source, and anything else stops the run with the path named
  and nothing changed. A copy made by an earlier `init --mode copy` has no marker: it is
  replaced only while it is still identical to the source, otherwise `init` refuses it once;
  remove it by hand and re-run.
