- **The Python MCP server no longer lets an agent approve a human gate, leave the workspace
  or pass `nc_command`** (#811). `open_fleet/mcp_server.py` now ports the native boundary:
  every path argument is confined to the server's workspace root, a foreign `root` override is
  refused, `fleet_session_approve_gate` needs `OPEN_FLEET_MCP_ALLOW_HUMAN_GATE=1`, and
  `fleet_solo_review` refuses `nc_command` unless `OPEN_FLEET_MCP_ALLOW_EXECUTE_NC=1`.
  `docs/cli-and-mcp.md` states the boundary for both servers.
