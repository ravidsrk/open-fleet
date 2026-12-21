- **A wheel-installed CLI no longer loads its catalog and verifier scripts from the current
  directory** (#811). `find_catalog_root` dropped the cwd and its parents as candidates, so a
  repository under check can no longer supply its own `floor_guard.py` or `verify.py`; with no
  `--root`, `OPEN_FLEET_ROOT` or catalog beside the package, `open-fleet` exits 2 with
  `no open-fleet catalog found` (`--version` and `--help` still work).
