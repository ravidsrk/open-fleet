- **Every engine download is limited in time and stays on HTTPS** (#811). The launcher, the
  installer, the Action and the npm wrapper could wait for ever on a release host that stalled. Each
  file now has 15 seconds to connect and 5 minutes in all; the wrapper also stops at 256 MiB, and the
  Action follows redirects to HTTPS only.
