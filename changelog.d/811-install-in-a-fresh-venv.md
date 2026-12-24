- **The documented `pip install -e .` works in a fresh virtual environment** (#811). The README and
  the CLI page passed `--no-build-isolation`, which fails on Python 3.12 and later, where a new
  environment has no `setuptools`. The package now states its licence in the current form
  (`license = "MIT"`) and builds with `setuptools` 77.0.3 or later, which pip fetches by itself.
