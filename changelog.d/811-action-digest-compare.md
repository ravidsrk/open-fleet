- **The `open-fleet-verify` Action compares the downloaded engine's SHA-256 directly, and a test
  runs that check** (#811). With `auto-download` on, it used `sha256sum --check` (or `shasum -c`),
  which verifies whatever file a line of the `.sha256` names, and `shasum` also took a SHA-1
  digest; it now compares the downloaded file's SHA-256 with the first field of the `.sha256`, as
  the three installers do, and refuses anything else with exit 2 and an `::error::` line. An
  offline test runs the step script on correct, tampered and empty downloads, a line naming
  another file and a SHA-1 digest.
