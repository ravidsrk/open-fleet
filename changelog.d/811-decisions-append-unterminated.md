- **`decisions append` no longer glues a record onto an unterminated last line** (#811).
  When `docs/DECISIONS.md` ended without a newline, the next append landed on the same physical
  line, so neither record parsed as itself and a glued retirement let a retired waiver grant
  again. Both engines now end that line first and write each record in one write (the native
  engine issued two writes per record, which concurrent appenders could interleave).
