- **Both engines read one explicit DECISIONS timestamp grammar** (#811).
  The reference engine parsed stamps with `datetime.fromisoformat` and the native engine with
  RFC 3339 plus naive formats, so a minute-precision retirement such as `2026-12-02T10:30Z`
  retired a waiver in one engine and was unreadable in the other (49 such lines in this repo's
  own ledger). Both now apply the same regex: `YYYY-MM-DD`, optionally `T` or one space,
  `HH:MM`, optional `:SS` and fraction, then `Z`, `±HH:MM`, `±HHMM` or nothing. A floor waiver
  id with any unreadable stamp now grants nothing, instead of dropping only that record.
