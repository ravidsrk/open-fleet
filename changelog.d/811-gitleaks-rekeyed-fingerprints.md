- **The secret scan is green again after the history rewrite** (#811).
  The rewrite on `main` gave the nine waived test and evidence fixtures new commit ids, so
  gitleaks reported them as nine new leaks on every PR. `.gitleaksignore` now also lists the
  nine post-rewrite fingerprints (byte-identical blobs; the old ids stay because tags still reach
  them). The floor guard holds this change until the owner's waiver lands on `main`.
