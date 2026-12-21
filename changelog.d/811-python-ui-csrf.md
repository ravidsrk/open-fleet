- **The Python Mission Control server refuses cross-site requests** (#811).
  `open_fleet/ui_server.py` now applies the native server's rules: a `Host` that is not a
  loopback name or the bound host on the bound port is refused on every request, and a `POST`
  needs `Content-Type: application/json`, no foreign `Origin`, no cross-site `Sec-Fetch-Site` and
  the per-process `X-Open-Fleet-Token` the served page carries, so a web page can no longer
  record a human gate approval or start a solo review.
