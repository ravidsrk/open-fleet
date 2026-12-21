- **The native floor guard refuses an INI file with a repeated section or option** (#811). The
  reference reads `setup.cfg` and `tox.ini` with strict `configparser` and flags a file it cannot
  parse as `guard-surface`; the native reader merged a repeated section header or option and
  called the change clean. It now refuses both (a repeated `[DEFAULT]` still merges), as the
  reference does.
