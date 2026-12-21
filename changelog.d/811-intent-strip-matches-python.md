- **The Rust engine strips an intent field as the Python reference does** (#811). A mutation unit
  whose `intent.goal` (or `ruled_out`, `why`) was only an information separator (U+001C..U+001F)
  was refused by `verify.py`, whose `str.strip()` removes them, and passed by `open-fleet verify`,
  whose `trim()` does not: the engines disagreed on a verdict. Both now count such a field as
  empty. New tests pin the Python side's whitespace-only intent and its option-shaped `head_sha`
  refusal, which no test covered.
