- **The Python Mission Control server bounds its connections** (#811). A connection that sent nothing
  held a thread for good, without a limit on how many. One that is silent for 10 seconds is closed,
  and past 32 at a time a new one gets a 503, as in the native engine.
