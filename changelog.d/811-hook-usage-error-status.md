- **A wrongly registered hook refuses even when its stderr cannot be written** (#811).
  `open-fleet hook --mode <unknown>` exited 101, and `deny-hook.sh <unexpected argument>` died of a
  signal or exited 1, when the usage error had no reader or a full device behind it. Hosts let the
  call run on those statuses. Both exit 2 now.
