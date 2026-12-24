- **CI checks the engine's Rust dependencies** (#811). A dependency with a licence outside a short list,
  from anywhere but crates.io, or with an open version range now fails the pull request. Known
  vulnerabilities and withdrawn versions are reported without failing it. The rules are in `deny.toml`.
