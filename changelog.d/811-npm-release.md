- **An npm release would publish the launcher, not someone else's package** (#811). The release workflow
  ran `npm publish cli`, and npm takes a bare name for a registry package: an unrelated one called `cli`
  exists. The first release would have published the five platform packages and then failed.
