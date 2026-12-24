- **`open-fleet --version` from the Python CLI says that it is the Python CLI** (#811). It prints
  `open-fleet <version> (python)`, so its number is no longer mistaken for the native engine's, which
  is versioned apart. An installed copy reads its own package metadata; without a catalog beside it,
  it printed `0.0.0`.
