- **The engine docs name only the npm package this repo owns, and say it is not published
  yet** (#811). `docs/ENGINE.md` pointed at `npx open-fleet`, an unscoped name this project does
  not own and anyone may register, and described `npx @open-fleet/cli` as if it worked; both
  return E404. The layout line now names `@open-fleet/cli`, and the npm bullet says the package
  is not on npm until the release workflow publishes it.
