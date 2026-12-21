- **The native engine refuses a leap-second or year-0000 timestamp, as the reference engine
  does** (#811). `open-fleet egress write --ts 2026-06-30T23:59:60Z` (or year `0000`) exited 0,
  and the reference verifier then called the receipt TAMPER and refused every later write and
  `grants` on that ledger. Native `egress write`, `egress verify` and the events timestamp
  check now refuse both shapes.
