- **The Action's boolean inputs follow one strict rule on both engine paths** (#811). The Python
  fallback read every spelling but `1/true/yes/on` as false, so `run-floor-guard: enabled`
  skipped the floor guard and printed PASS where the native path ran it, and an empty value
  skipped it too. Every boolean input now accepts `true/false`, `1/0`, `yes/no` and `on/off`
  (trimmed, any case), an empty value keeps the input's default, and any other value exits 2
  naming the input before an engine is chosen. `auto-download` now also reads `yes`/`on`.
