- **The of-hook DoS timing asserts get a debug-build budget** (#811).
  Four `< 500 ms` wall-clock asserts in a debug-build test failed on loaded macOS runners on
  unchanged code. They now use one budget: 500 ms in an optimised build, where the bound is
  meaningful, and 5 s in a debug build. The fail-closed exit codes are asserted as before.
