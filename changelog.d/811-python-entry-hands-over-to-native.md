- **The installed `open-fleet` script hands native verbs to the native engine, and
  `open-fleet floor --base origin/main` works in the Python engine** (#811). The console script
  and `python3 -m open_fleet` called the Python `main()` directly, so a native engine was never
  used, and the pass-through verbs `floor`, `verify` and `preflight` refused a flag right after
  the verb ("unrecognized arguments") unless it came after `--`. They now forward every argument
  after the verb; `OPEN_FLEET_ENGINE=python` keeps every verb in Python, and
  `demo --include-first-run` / `--profile`, which only the Python engine has, stay in Python.
