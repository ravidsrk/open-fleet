- **Two native `ci-check` runs in one CI step no longer spoil each other's outputs** (#811). The engine
  wrote each line of `GITHUB_OUTPUT` in three pieces, so a second run could land in the middle of one,
  and GitHub fails a step whose output file holds a broken line. Each run now appends its lines, and its
  step summary, in one write, as the Python engine does.
