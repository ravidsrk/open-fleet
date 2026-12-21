- **The README says what the floor gate catches** (#811).
  It promised the gate "catches deleted or skipped tests"; a committed deletion of a whole test
  file is clean in both engines by design. The line now names what is caught (skipped tests,
  assertions stripped from a test file that stays or moves) and says that deleting a whole test
  file is left to review.
