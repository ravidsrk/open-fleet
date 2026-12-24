- **The native `doctor` names the runtime that is really used** (#811). With no runtime set it said
  `auto`, which falls back to posix, while the engine uses `orca`; and an empty
  `OPEN_FLEET_RUNTIME` hid a set `ORCA_FLEET_RUNTIME`.
