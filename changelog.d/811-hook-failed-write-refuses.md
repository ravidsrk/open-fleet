- **The native hook refuses when it cannot write its decision** (#811). A reader that went away
  or a full device used to end the hook with a panic (exit 101), which hosts treat as a
  non-blocking error; it now exits 2 with the reason on stderr.
