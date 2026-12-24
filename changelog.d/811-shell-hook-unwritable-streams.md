- **The shell deny hook refuses when it cannot write its decision or its reason** (#811). With
  nobody reading its stdout, or a full device behind it, the hook ended with status 1 or died of
  SIGPIPE in every mode, and a broken stderr did the same to every refusal that exits 2. Hosts
  block only on exit 2, so the refused call could run. Both cases now end with exit 2, as the
  native hook already did. A call whose output can be written gets the same bytes and status.
