- **The shell deny hook's deadline now covers its read of the event** (#811). While the hook waited
  for a stdin that its host never closed, its deadline could not end it, so it outlived the host's
  own timeout, and a hook that times out gives no decision. The read carries the same budget now.
  It costs about 10 ms more per call on the shell path; the native engine already did this.
