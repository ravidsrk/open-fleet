- **`release-engine.yml` publishes only behind its siblings' guards** (#811). Any `engine-v*` tag
  (lightweight, off `main`, pushed by any writer, before CI finished) published the engine
  binary, the Homebrew formula and the npm packages, a re-pushed tag replaced the assets, and a
  missing `NPM_TOKEN` skipped npm silently. A first `guard` job, which every other job needs,
  now refuses anyone but the maintainer, a tag that is not `engine-vMAJOR.MINOR.PATCH` equal to
  `engine-v` + `ENGINE_VERSION`, a lightweight tag, a tag off `main` and a run that is not on
  that tag; the workspace tests and parity oracles run before publishing; assets are never
  clobbered; a missing `NPM_TOKEN` is a warning. A dispatch from a branch now fails the guard.
  The `engine-v*` tag ruleset stays with the owner ([ops](../docs/ops.md#publishing-releases)).
