- **`threshold-lowered` now catches a raised zero tolerance and a raised ceiling** (#811).
  A constraints number that was exactly 0 and is now not (`0 failures` -> `9 failures`,
  `0 findings` -> `40 findings`) was silent in both engines, since no number went down; it is
  now flagged unless the cell states a floor (`>=`, `at least`, `min`). The reference engine
  also flags a number under a ceiling cue (`<=`, `at most`, `max`) that went up, as the native
  engine already did. A tightened ceiling is still flagged by the reference engine only.
