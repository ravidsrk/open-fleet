- **`open-fleet setup --wire-hooks` and `--uninstall` keep a user hook that shares the gate's
  entry, and refuse a settings file they cannot merge into** (#811). They dropped the whole
  `Stop`/`TaskCompleted` entry when any hook in it named `verify-gate.sh`, and silently replaced
  a `settings.json` whose top level or `hooks` was not an object or whose event value was not an
  array. Only the gate's own hook commands are removed now, and those shapes exit 1 with the file
  untouched.
