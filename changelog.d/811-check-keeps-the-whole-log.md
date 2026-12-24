- **`scripts/check.py` keeps the whole log of a failed step** (#811). It showed the last 60 lines and
  deleted the rest; it names a file with all of them now, and says so when it runs as root, where
  some tests fail although the code is right. The contributor docs state what the suite needs of a
  host.
