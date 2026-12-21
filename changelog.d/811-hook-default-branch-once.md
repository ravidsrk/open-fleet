- **The native hook looks up the default branch once per call** (#811). A command with many
  `git push` segments ran three git processes per segment; it now runs them at most once.
