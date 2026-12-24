"""open_fleet — Product shell for the open-fleet autonomous engineering fleet catalog.

Provides a zero-dependency (Python 3.11+ stdlib) unified CLI, MCP JSON-RPC 2.0 server,
host onboarding/setup wizard, intent-based mission router, live SQLite/event/merge-queue
state inspector, and Mission Control web dashboard on top of the verified open-fleet kernel.
"""

from pathlib import Path
import json


def find_catalog_root(start: str | Path | None = None) -> Path:
    """Locate the open-fleet catalog root (directory holding skills/, playbooks/, runtime/).

    Candidates are `start` (and its parents), OPEN_FLEET_ROOT / ORCA_FLEET_ROOT and the
    directory holding this package. The current directory is never a candidate: a repository
    under check must not supply the verifier scripts that check it. Raises FileNotFoundError
    when nothing resolves.
    """
    import os

    candidates: list[Path] = []
    if start is not None:
        p = Path(start).expanduser().resolve()
        candidates.extend([p, *p.parents])
    for var in ("OPEN_FLEET_ROOT", "ORCA_FLEET_ROOT"):
        val = (os.environ.get(var) or "").strip()
        if val:
            candidates.append(Path(val).expanduser().resolve())
    here = Path(__file__).resolve().parent.parent
    candidates.append(here)
    seen: set[Path] = set()
    for cand in candidates:
        if cand in seen:
            continue
        seen.add(cand)
        if (cand / "skills").is_dir() and (cand / "playbooks").is_dir() and (cand / "runtime").is_dir():
            return cand
    raise FileNotFoundError("no open-fleet catalog found: set OPEN_FLEET_ROOT or pass --root")


def catalog_version(root: Path | None = None) -> str:
    """Read the canonical catalog version from .claude-plugin/plugin.json."""
    base = root or find_catalog_root()
    plugin = base / ".claude-plugin" / "plugin.json"
    try:
        data = json.loads(plugin.read_text(encoding="utf-8"))
        ver = data.get("version")
        if isinstance(ver, str) and ver.strip():
            return ver.strip()
    except (OSError, ValueError):
        return "0.0.0"
    return "0.0.0"


def program_version() -> str:
    """The version of the Python CLI that is running, whichever catalog it reads (AR-87, #811).

    A checkout states it in the plugin.json beside this package; an installed copy, which has no
    catalog beside it, in its distribution's metadata. "unknown" when neither does, so that a
    missing file never reads as a release number."""
    import importlib.metadata

    package = Path(__file__).resolve().parent
    beside = catalog_version(package.parent)
    if beside != "0.0.0":
        return beside
    # PyPI's `open-fleet` is another project: take the version only from the distribution that
    # installed this very file.
    for dist in importlib.metadata.distributions(name="open-fleet"):
        if Path(str(dist.locate_file("open_fleet/__init__.py"))).resolve() == package / "__init__.py":
            return dist.version
    return "unknown"


__all__ = ["catalog_version", "find_catalog_root", "program_version"]
