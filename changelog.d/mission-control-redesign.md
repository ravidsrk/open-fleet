- **Mission Control starts from what you want done.** `open-fleet ui` opened on a wall of counters and
  spread one job over three of its six tabs. It now asks for a goal, names the mission that fits, checks
  that this machine can run it, and gives you the prompt or starts a tracked session, all on one page.
  Five sections replace the tabs: Launch, Sessions, Review, Evidence and Setup. What waits on you comes
  first, with one button for each decision; sessions are drawn as a route with their gates; reviews,
  self-tests and machine checks answer in sentences where they used to print raw output; and a session
  that would merge into your default branch is refused before it starts. Every view has its own address,
  Back and reload keep your place, and the page works on a phone, from the keyboard and in light or dark.
  It is still one self-contained file that both servers send, now with its two typefaces inside
  ([notices](../THIRD_PARTY_NOTICES.md), [guide](../docs/cli-and-mcp.md)). `/api/overview` gains `git`:
  the branch and commit checked out, and the base the branch would merge into. Closing a tab while the
  Python server is still answering no longer prints a traceback in the terminal.
