- **Native `readiness --check-cert` no longer claims the reference certification verdict** (#811).
  It checks the record's structure, coverage, evidence paths and pin freshness, but not the
  witness bindings `certification.py check` proves (run-report binding, receipt quotes, in-repo
  witness ancestry). Its OK now reads `certification: structure OK … not re-verified by the native
  engine` and names the reference command, and the JSON (and the Mission Control first-run check)
  carries `"bindings_verified": false`. Porting those rules is a follow-up.
