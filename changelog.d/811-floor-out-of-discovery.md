- **The floor flags a test renamed or moved out of its runner's discovery** (#811).
  `def test_total` -> `def total_check` in the same hunk, or `git mv tests/test_pay.py
  tests/pay_helpers.py`, stopped the test running and was clean in both engines. Both now report
  `test-made-easier` (`renamed-undiscoverable`, `moved-out-of-discovery`); a class rename stays
  silent, since unittest collects a TestCase subclass whatever its name.
