- **The native engine keeps an unsigned one-way line on an unpinned ledger, as the reference does** (#811).
  With no `.orca/human-grant-pubkey` pinned, `open-fleet` dropped every one-way line with any
  grant problem, so a one-way `superseded` written without a human source retired a floor waiver
  in the reference engine and not in the native one, and `decisions active` listed different
  records. It now drops such a line only when it carries a signature nothing can verify.
