- **A `report-only` unit can no longer pass code off as prose under a `.txt` name** (#811). Both
  engines list the changed paths with `--no-renames`, so `git mv app.py app.txt` counts `app.py`;
  a path under the tests globs is code whatever its suffix; and a `.txt` file is prose only inside
  a `docs/` or `doc/` directory and never a `requirements*.txt`, `constraints*.txt` or
  `CMakeLists.txt` manifest. `.md`, `.rst` and the other prose suffixes are unchanged.
