- **Both deny-hook engines refuse when their stdout is closed or the null device** (#811). In the
  modes that exit 0 and speak through stdout (Claude Code's own path and Goose), a deny or an ask
  sent there exited 0 with nothing delivered, which hosts read as "no objection", so the refused
  call ran. It now exits 2 with a refusal on stderr. The modes that exit 2, an allowed
  call, and a stdout that can be read are unchanged. On Windows the native hook cannot tell that
  its stdout is discarded and behaves as before.
