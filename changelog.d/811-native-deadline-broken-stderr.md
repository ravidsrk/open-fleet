- **The native hook's deadline refuses even when its stderr cannot be written** (#811). The
  report of an expired budget panicked on a stderr with no reader or a full device behind it, the
  refusal was lost with it, and the hook ran on past its deadline (without end while its stdin
  stayed open). It now exits 2 at the deadline whatever happens to the report.
