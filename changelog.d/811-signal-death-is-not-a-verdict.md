- **An engine that a signal ended is reported as could-not-run** (#811). The npm wrapper and the
  native CLI's Python delegate exited 1, the status of a failed check, when the program they ran was
  killed; both now say so and exit 2. Inside the native engine a killed `git` no longer reads as "this
  key is not set": a child ended by a signal has a negative return code, as in the Python reference.
