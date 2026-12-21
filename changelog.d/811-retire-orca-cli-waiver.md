- **The one-change floor waiver for `tests/test_orca_cli.py` is retired** (#811).
  The 2026-10-28 one-way grant for #729 only was never retired, so assertion drops in that file
  still read `clean (1 waived)` on every later change. A `superseded` record ends it once this
  lands, and a repository test fails while any single-use floor waiver still grants.
