- **The PreToolUse deny hook now answers Claude Code in the shape it honours** (#811). On
  Claude Code's own path the hook printed a top-level `"decision": "deny"` (or `"ask"`) next to
  the nested block; the host accepts only `approve`/`block` there, discarded the whole reply and
  ran the refused call. That path now prints only `hookSpecificOutput`; a headless-strict deny
  (`CODEX_CI`, `CODEX_SANDBOX`, `OPEN_FLEET_HEADLESS_STRICT`) exits 2 with the reason on stderr;
  `--verify-settings` refuses a Claude registration whose probe reply the host would drop. The
  strict and goose bytes are unchanged. Minimum Claude Code host: 2.1.295.
