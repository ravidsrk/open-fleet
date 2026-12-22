- **Inventory and run-report git reads can no longer hang** (#811). Every git call they make
  has a timeout and a closed stdin, and a FIFO or device where git would open its config is
  refused before git runs, so `inventory.py check --at` and the run-report binding check fail
  closed instead of blocking forever.
