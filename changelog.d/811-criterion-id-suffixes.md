- **`verify` now refuses a contract that writes a criterion as `AC-1a`, `AC-2.1` or `ac-3`** (#811).
  These ids were neither counted nor flagged, so a six-criterion contract could grade as two and
  pass. Both engines now flag a counted family written with a letter or decimal suffix anywhere,
  and a lower- or mixed-case spelling where a criterion is declared (first on its line, after a
  list marker or table pipe), with the existing "in a form the extractor does not count" refusal.
  They are never counted silently; write each criterion as its own `- AC-n:` item.
