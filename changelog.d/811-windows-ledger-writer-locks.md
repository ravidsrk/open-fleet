- **The native ledger writers lock on Windows too** (#811). On non-Unix builds `egress write`
  read the ledger, built a replacement and renamed it over the old one with no lock, so of two
  concurrent writers one receipt was silently lost while both exited 0; `events` writers took no
  lock either. `egress write` now holds a sidecar `.<ledger>.lock` (created atomically, removed
  after the rename; a stale one makes later writers refuse after 30 s, naming it) and `events`
  holds std's whole-file lock. `CLI-CONTRACT.md` now says which writers lock and how.
