- **The POSIX stop tests assert the documented contract of the host they run on** (#811). Seven
  real-process stop tests added on this branch read `/proc` unconditionally and could not pass
  where the documentation says the suite also runs (macOS). Each now asks the provider whether it
  has a process table: with one, the Linux assertions run as before; without one, the test first
  asserts that the host really has no `/proc`, then asserts the documented fallback (only the
  group is signalled, nothing is listed, what left the group still writes) and ends what it
  started. Exercised on Linux in a mount namespace without procfs; a real macOS run is still owed.
