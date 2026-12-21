- **Every blocking exit of `verify-gate.sh` also prints a line on stdout** (#811). Claude Code
  treats an exit 2 with blank stdout and a stderr containing `No such file` or `can't open` as a
  missing hook script and does not block, and the gate wrote all its messages to stderr: a
  manifest naming a missing negative-control artifact, or a gate installed without `verify.py`,
  let the turn end on a RED verdict. An EXIT trap now prints `verify-gate: BLOCKING (exit 2)`
  on stdout for every exit 2; an allow prints nothing new.
