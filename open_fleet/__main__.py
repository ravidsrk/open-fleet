"""Allow invoking the unified CLI via `python3 -m open_fleet`."""

import sys

from open_fleet.cli import console_main


if __name__ == "__main__":
    sys.exit(console_main())
