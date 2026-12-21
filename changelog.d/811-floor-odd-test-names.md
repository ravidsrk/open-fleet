- **`assertion-removed` sees a test file whose name ends in a space or is not UTF-8** (#811).
  Both floor engines stripped every space around a diff header path, so one commit could rename
  `tests/test_a.py` to `tests/test_a.py ` (which no runner discovers) and drop an assertion with
  the guard clean. Now only the TAB git appends is removed, an assertion moved to a name with a
  part that starts or ends in whitespace is not counted as kept, and a header path that is not
  valid UTF-8 is a could-not-run (exit 2) instead of a mangled name read as a deleted file.
