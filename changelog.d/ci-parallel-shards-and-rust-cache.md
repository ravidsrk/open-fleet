- **CI suites now run 4 workers inside each shard and Rust CI caches Cargo builds with parallel
  musl and parity oracles**. `scripts/shard-tests.py` gains `--workers` to LPT-subpartition a
  shard across concurrent processes and combine their parallel coverage files into one shard
  file for the D9 floor; `.github/workflows/validate.yml` runs `--workers 4` across the 6-shard
  matrix with rebalanced class-split weights for the heaviest modules. `.github/workflows/rust-engine.yml`
  pins `actions/cache` (v6.1.0, Node 24) for Cargo registry and `target/`, splits the static `musl`
  build into a parallel job, and runs all 18 parity oracle suites across 4 workers using the new
  `--suite` selector on `scripts/rust_deny_hook_oracle.py`.
