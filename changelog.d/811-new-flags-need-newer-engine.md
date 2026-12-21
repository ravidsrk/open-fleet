- **The docs and the Action say which flags the 1.1.1 release lacks** (#811). `floor --sarif`,
  `ci-check --sarif-out`, `verify --auto-nc --test-cmd` and `init --floor-only` exist only in
  source builds newer than the one engine release, 1.1.1, which rejects them. The CLI reference
  and the Action's input descriptions now say so, and the Action asks the engine in use
  (`ci-check --help`) before it passes `--sarif-out`, `--auto-nc` or `--test-cmd`, failing the
  step (exit 2) naming the input instead. The release that ships them is still to be cut.
