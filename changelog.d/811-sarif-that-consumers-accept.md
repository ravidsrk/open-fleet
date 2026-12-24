- **`open-fleet floor --sarif` writes valid SARIF in every case** (#811). It declares the
  `new-exception` rule when a result names it, percent-encodes the file URIs (a space, a non-ASCII
  letter, `#`, `%`), and when the check cannot run it prints a SARIF log with
  `executionSuccessful: false` and `results: null` instead of a JSON object that is not SARIF. The
  reason is on stderr and the exit status is still 2.
