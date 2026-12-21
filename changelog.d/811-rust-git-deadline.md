- **The native engine's git calls end at 60 s** (#811).
  A FIFO at `.gitattributes` or an ignore file blocked git, and `open-fleet floor` with it,
  forever, and each killed run left its git custody directory behind; the reference engine
  already stops at 60 s. Every git process the native engine starts now runs under a 60 s
  deadline: on expiry it is killed, the run is could-not-run (exit 2), and the custody directory
  is removed.
