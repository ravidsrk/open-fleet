- **The native engine puts back files its unpacked catalog has lost** (#811). The copy under
  `~/.open-fleet/catalog` was trusted by its completion stamp alone, so a mission file deleted or
  emptied since stayed gone and `doctor` still said ready. A missing or empty file is restored; one
  with content is never overwritten, and nothing is deleted.
