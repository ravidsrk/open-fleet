- **The native hook refuses a payload over 8 MiB without reading it whole** (#811). One byte
  over the cap, or a failed read, is denied with exit 2 and the reason on stderr.
