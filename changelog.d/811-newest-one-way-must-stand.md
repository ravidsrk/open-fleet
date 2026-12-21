- **A floor waiver grants only if its newest one-way record stands** (#811). A one-way
  `superseded` or `deny` that no signature check could verify (no key pinned and the line carries
  `sig=`, signed by another key, corrupted, or unsigned under a pinned key) was dropped on its own,
  so the older grant it retired granted again in both engines. Now a waiver id whose newest one-way
  line does not stand grants nothing, even when an older unsigned grant exists: fail closed, as for
  an unreadable stamp. `decisions active` still lists such a grant; changing what it lists is left
  to the maintainer.
