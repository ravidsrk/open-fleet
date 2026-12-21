- **The staggered-builder WIP-curve test no longer races a wall clock** (#811).
  `test_a_done_unit_is_reviewed_while_a_slower_builder_runs` gave T6's stand-in builder a fixed
  20 s, and a CI runner about 1.5 times slower than the fastest spent that on three worker
  launches: 6 of 18 shard-5 jobs failed with no scheduler fault. The inert stand-in gains a
  `_hold_task` knob (run until the run's own record holds n `review.started` events, s seconds at
  most), and the fixture holds T6's builder until two reviews have started, so the order the test
  checks is caused, not timed. The knob exists only in the stand-in; a live run refuses
  `--inert-script`.
