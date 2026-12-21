- **Python `events emit` and the ingest verbs refuse to append onto a torn or edited event
  record** (#811). They skipped a line that did not parse, chained the new event onto it and
  exited 0, leaving a record that `verify` then failed; the native engine already refused. Both
  engines now verify the whole chain under the lock before writing a byte and exit 3
  (FAIL-CLOSED) with the file left unchanged.
