- **The native deny hook judges an unknown tool's shell command in the strict lanes** (#811). A
  tool the hook did not know (`PowerShell`, an MCP shell such as `mcp__shell__run`,
  `run_terminal_cmd`) passed with exit 0 whatever its `command` held, `rm -rf /` included. With
  `ORCA_HOOK_STRICT_EXIT` or headless-strict, or for a lowercase (strict) tool name, a string or
  argv-list `command`, `cmd` or `script` on such a tool is now judged exactly as a Bash command,
  so what Bash refuses is refused there too and an unparseable one is refused. The default lane
  and the legacy shell hook are unchanged, a structured (non-shell) field is not judged, and
  routing `PowerShell` through the installer's hook matcher stays an open product decision.
