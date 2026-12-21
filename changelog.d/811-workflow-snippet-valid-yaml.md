- **`open-fleet ci-check --workflow-snippet` prints a workflow GitHub accepts** (#811). The native
  engine's snippet put every step at column 0, so a pasted file was rejected; it is now the same
  text, byte for byte, as the Python engine's. Both snippets also carry one comment line with the
  `uses:` form to write outside this repository, where `./.github/actions/open-fleet-verify`
  does not resolve.
