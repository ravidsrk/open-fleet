- **The held-out leakage check reports a partial clone instead of dying on it** (#811). With git 2.43
  `heldout.py check` ended with git's own error and named nothing; it lists what the clone never
  fetched as UNSCANNED now, for the default scan too.
- **A clone without tags is told to fetch the tags** (#811). VF-Bench, its gate and the badge check
  blamed a shallow clone for every absent pinned commit.
