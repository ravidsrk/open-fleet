- **The docs say what the engine download's checksum proves, and what it does not** (#811). The
  installers, the npm wrapper and the Action compare a download only with the `.sha256` served
  by the same release: that catches corruption, not a substituted release. `README.md`,
  `docs/install.md` and `runtime/threat-model.md` now say so instead of calling the binary
  "SHA-256-verified"; the release workflow already refuses to overwrite a published asset.
