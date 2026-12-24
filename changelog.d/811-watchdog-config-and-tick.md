- **The watchdog refuses a threshold that no worker can reach** (#811). `NaN`, `Infinity` or `1e999`
  in `watchdog.json` loaded, and hung workers were then reported as healthy.
- **One failed nudge no longer hides the workers after it** (#811). The tick ended there, so a hung
  or wedged worker later in the list was not nudged or reported for as long as the first one's
  transport failed. Every worker is handled now; the exit status is still 2.
