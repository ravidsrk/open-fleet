- **`scripts/install-engine.sh` exits 0 after a successful install, and the engine checksum
  check is now exercised by tests** (#811). Its exit trap ended on a failed `[ -n "" ]` under
  `set -e`, so every successful `curl … | sh` install exited 1 (and a checksum mismatch exited 1
  instead of 3). Its header now states its exit statuses (0 installed, 2 usage or environment, 3
  checksum mismatch) and a test pins 3. New offline tests run the download branch of the
  installer, the POSIX launcher and the npm wrapper: a correct digest installs, a tampered binary
  or an empty `.sha256` is refused and installs nothing.
