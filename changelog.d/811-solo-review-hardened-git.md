- **Python solo review runs hardened git** (#811). `open_fleet/solo_review.py` refuses an
  empty, option-shaped or control-character base before any git call (so
  `--output=<path>` can no longer write a file), and reads git with `--end-of-options`,
  `--no-ext-diff --no-textconv`, `GIT_NO_REPLACE_OBJECTS=1` and no graft file, so a replace
  ref can no longer change the tree and file list it reviews. The read-only git calls in
  `open_fleet/state.py` and `open_fleet/setup.py` ignore replace refs too.
