- **A session can no longer close as a released or deployed terminal without the human promote
  gate** (#811). Both engines now cut the `-WITH-` qualifier before the promote check, so
  `RELEASED-WITH-PARKED` needs the `promote` approval like `RELEASED`; a clean terminal must be
  one of the session's `allowed_terminals`; a receipt whose `kind` is not the current phase's is
  refused; and a refused advance persists nothing.
