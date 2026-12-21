- **The floor flags a `return` added ahead of a test's assertions** (#811).
  A bare `return` (or `return None`, or `if ...: return` on one line, or a `return` under an
  added `if`) at the top of a test function let it pass without asserting, and both engines were
  clean. Both now report `test-made-easier` (`early-return`) when the enclosing function is a
  test and an assertion follows inside it. Only added lines count; the repository's own existing
  instance in `tests/test_posix_provider.py` waits for the owner's waiver.
