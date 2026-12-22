- **The `open-fleet-verify` Action checks the whole `engine-version` value and never echoes a
  refused one** (#811). It was matched one line at a time, so a value whose first line was a
  version reached the download URL with the rest, and a refused value was printed after
  `::error::`, where a second line could carry a workflow command. A refused value now exits 2
  with a fixed message, before any download.
