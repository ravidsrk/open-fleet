- **The reference floor reads the base ledger line by line as git does** (#811). It split the
  ledger with `str.splitlines()`, so a complete waiver hidden behind `\x1c`, `\x1d`, `\x1e`, VT,
  FF, NEL, U+2028/U+2029 or a bare CR inside another record granted in the reference engine only,
  and an answer of `allow\x1f` (or `allow` padded with a Unicode space, in both engines) granted.
  Both engines now split on LF only, compare the answer padded by space or tab only, and grant
  nothing for a waiver id with a record holding a line-break character, so a retirement written
  with one still retires. `decisions check` and `append` refuse U+001C..U+001E as line breaks.
