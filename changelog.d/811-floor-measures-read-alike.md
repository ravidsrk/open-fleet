- **The two floor engines now read a constraints-line edit alike** (#811). The reference guard
  (the engine CI runs) was clean on four real loosenings the native engine flagged: two floors
  swapped on one line, a widened unit (`< 200 ms` -> `< 200 s`), a ceiling raised while its
  clauses were reordered, and a second number under `min`/`max`; the native engine was clean on a
  comparator carve-out (`coverage 80 (>= 60 on legacy)`). Each engine gains the other's reading as
  a last, additive step, so neither is clean on a line it flagged before. Left open: tightened
  ceilings and reorders that only the reference flags (the remainder of the raised-ceiling fix),
  and the reference now inherits the native over-flags on odd lines (`p95 no less than 95 ms`).
