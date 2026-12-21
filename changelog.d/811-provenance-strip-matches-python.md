- **The Rust engine strips provenance fields and artifact digests as the Python reference does**
  (#811). Python's `str.strip()` removes the information separators U+001C..U+001F; the Rust
  engine's `trim()` did not, at the provenance `standard` and audit fields and at a pinned
  artifact digest. So `provenance.model = "\u001f"` under a claimed standard passed Rust and
  failed Python, a `standard` of `"\u001c"` claimed a standard in Rust only, and a digest ending in
  U+001F failed Rust only. Rust now uses the same strip at the three places; no message changes.
