- **Writing the host settings keeps a symlinked settings file a symlink, and keeps its mode**
  (#811). `open-fleet setup` (Python) replaced a symlinked `~/.claude/settings.json` or
  `~/.claude.json` with a regular 0600 file, and the native `open-fleet init` replaced an
  in-directory link with a regular file and widened a 0600 file to 0644. Both engines now write
  through to the file the link names and keep an existing file's permission bits; Python refuses
  a dangling link. One difference remains, and it destroys nothing: the native engine still
  refuses a link that leaves the settings directory, where Python (user scope only) writes
  through it.
