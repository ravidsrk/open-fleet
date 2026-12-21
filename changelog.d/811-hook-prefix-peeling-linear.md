- **The deny hook peels stacked command prefixes in linear time** (#811). `plain_words` and the
  `env`/wrapper, `sudo`, launcher and wrapper-word peels in `crates/of-hook/src/shlex_util.rs`
  copied the whole remaining word list for every prefix they removed, so 16 KB of `env`
  prefixes took about 5 s and 32 KB about 20 s. They now walk one list with a start offset and
  return the same words. The receipt scan in the frozen `shell_parse.rs` still copies per
  prefix, so a very long prefix run costs more than linear there; the hook's evaluation deadline
  still refuses anything that outlives it.
