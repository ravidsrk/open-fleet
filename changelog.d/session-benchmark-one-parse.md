- **Listing sessions no longer parses the catalog once per phase.** `/api/sessions` and
  `open-fleet session benchmark` looked each mission up again for every one of its phases. The mission is
  now handed to the packet builder in both engines, with the same numbers out. In Python the call went
  from about a second to about 25 ms, which Mission Control waits for on every page.
