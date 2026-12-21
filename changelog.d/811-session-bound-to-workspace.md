- **A progressive session is used only from the workspace that started it** (#811). Both engines'
  `load_session` refuse, and `list_sessions` leave out, a session whose stored `repo` is not the
  caller's canonical workspace, so every path that loads one (CLI, both MCP servers, Mission
  Control, approve, advance) inherits the binding. Workspaces with no `.git` still share the store
  under `~/.open-fleet/sessions`, but one can no longer list, read or advance another's session.
  A session file that records no `repo` is refused: no existing test pins such a file as usable,
  and it cannot show which workspace it belongs to. Session files are not moved.
