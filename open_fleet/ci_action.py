"""Drop-in CI PR verification runner (backs .github/actions/open-fleet-verify/action.yml).

Executes floor_guard.py, diff_scope.py, and optional verify.py in one fail-closed pass,
emits GitHub Actions outputs ($GITHUB_OUTPUT) and Step Summary markdown ($GITHUB_STEP_SUMMARY),
and can also run locally via `open-fleet ci-check`.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

if __name__ == "__main__" and str(Path(__file__).resolve().parent.parent) not in sys.path:
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from open_fleet import find_catalog_root

RISK_LENS_FLAGS = ("SECURITY", "AUTH", "MIGRATIONS", "PERF", "A11Y")

# How long the verify child may run (AR-123, #811). Without the executed negative control it is a
# few git and gh calls. With it, verify.py runs the bound command three times under its own 600 s
# timeout each (NC_TIMEOUT_S), so the bound sits above 3 x 600 s: the verifier then times its own
# run out first, says which, and removes its scratch checkouts. 2100 s is what verify-gate.sh
# allows the same verifier. solo_review.py uses the same pair.
VERIFY_TIMEOUT_S = 180
VERIFY_EXECUTE_NC_TIMEOUT_S = 2100


def _run_script(argv: list[str], *, cwd: Path, root: Path, timeout: int = 180) -> dict[str, Any]:
    env = dict(os.environ)
    env["OPEN_FLEET_ROOT"] = str(root)
    try:
        proc = subprocess.run(
            argv,
            cwd=str(cwd),
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout,
            stdin=subprocess.DEVNULL,
        )
        return {
            "ok": proc.returncode == 0,
            "returncode": proc.returncode,
            "stdout": proc.stdout,
            "stderr": proc.stderr,
        }
    except subprocess.TimeoutExpired:
        return {"ok": False, "returncode": 124, "stdout": "", "stderr": f"timed out after {timeout}s"}
    except OSError as exc:
        return {"ok": False, "returncode": 127, "stdout": "", "stderr": str(exc)}


def dropped_control_flags(*, manifest: str = "", execute_nc: bool = False, nc_command: str = "") -> str | None:
    """Why this combination would run no negative control that it asks for, or None (AR-84, #811).

    The verify leg runs only on a manifest: without one both flags were dropped and the run said
    PASS. (The native engine also has --auto-nc / --test-cmd and refuses their combinations.)"""
    if manifest.strip():
        return None
    asked = [flag for flag, given in (("--execute-nc", execute_nc), ("--nc-command", bool(nc_command.strip())))
             if given]
    if not asked:
        return None
    return (f"{' and '.join(asked)} {'needs' if len(asked) == 1 else 'need'} --manifest: the negative control "
            "is part of the verify leg, which runs only on a manifest. Name one or drop the flag; a check "
            "that would not run is refused, not skipped.")


def ci_exit_code(result: dict[str, Any]) -> int:
    """0 pass, 1 a check failed, 2 a check could not run (which outranks a failed one)."""
    legs = (result["floor_guard"], result["diff_scope"], result["verify"])
    if any(leg.get("could_not_run") for leg in legs):
        return 2
    return 0 if result["ok"] else 1


def run_ci_verify(
    *,
    base: str,
    root: Path | None = None,
    repo: Path | None = None,
    run_floor_guard: bool = True,
    run_diff_scope: bool = True,
    strict_scope: bool = False,
    fail_on_risk_lenses: bool = False,
    manifest: str = "",
    contract_source: str = "",
    contract_digest: str = "",
    execute_nc: bool = False,
    nc_command: str = "",
    allow_static_nc: bool = False,
    no_gh: bool = False,
    unit_class: str = "",
    lighting: str = "",
    lane: str = "",
    provenance: str = "",
    github_repo: str = "",
) -> dict[str, Any]:
    """Run the composable PR verification checks and return a structured verdict."""
    base_root = (root or find_catalog_root()).resolve()
    target_repo = (repo or Path.cwd()).resolve()
    base_ref = str(base or "").strip()
    if not base_ref:
        raise ValueError("base ref is required")
    refusal = dropped_control_flags(manifest=manifest, execute_nc=execute_nc, nc_command=nc_command)
    if refusal:
        raise ValueError(refusal)

    floor_result: dict[str, Any] = {"skipped": True, "ok": True, "status": "skipped", "output": ""}
    if run_floor_guard:
        fg = _run_script(
            [sys.executable, "-I", str(base_root / "runtime" / "scripts" / "floor_guard.py"), "--base", base_ref],
            cwd=target_repo,
            root=base_root,
            timeout=90,
        )
        floor_result = {
            "skipped": False,
            "ok": fg["ok"],
            "returncode": fg["returncode"],
            "could_not_run": fg["returncode"] not in (0, 1),
            "status": "pass" if fg["ok"] else "fail",
            "output": (fg["stdout"] + "\n" + fg["stderr"]).strip(),
        }

    scope_result: dict[str, Any] = {
        "skipped": True,
        "ok": True,
        "status": "skipped",
        "flags": {},
        "triggered_lenses": [],
        "unmatched": [],
        "error": None,
    }
    if run_diff_scope:
        ds_cmd = [
            sys.executable,
            "-I",
            str(base_root / "runtime" / "scripts" / "diff_scope.py"),
            "--repo",
            str(target_repo),
            "--base",
            base_ref,
            "--json",
        ]
        if strict_scope:
            ds_cmd.append("--strict")
        ds = _run_script(ds_cmd, cwd=target_repo, root=base_root, timeout=90)
        parsed: dict[str, Any] = {}
        if ds["stdout"].strip():
            try:
                loaded = json.loads(ds["stdout"])
                if isinstance(loaded, dict):
                    parsed = loaded
            except ValueError:
                parsed = {}
        flags = parsed.get("flags") if isinstance(parsed.get("flags"), dict) else {}
        lenses = [flag for flag in RISK_LENS_FLAGS if flags.get(flag)]
        scope_ok = ds["ok"] and not parsed.get("error")
        if fail_on_risk_lenses and lenses:
            scope_ok = False
        scope_result = {
            "skipped": False,
            "ok": scope_ok,
            "returncode": ds["returncode"],
            # Paths no rule matched are a finding; every other error means there is no verdict.
            "could_not_run": not ds["ok"] and parsed.get("error") != "unmatched",
            "status": "pass" if scope_ok else "fail",
            "flags": flags,
            "triggered_lenses": lenses,
            "unmatched": parsed.get("unmatched") or [],
            "error": parsed.get("error") or (ds["stderr"].strip() if not ds["ok"] else None),
            "fail_on_risk_lenses_triggered": bool(fail_on_risk_lenses and lenses),
        }

    verify_result: dict[str, Any] = {"skipped": True, "ok": True, "status": "skipped", "output": ""}
    if manifest.strip():
        v_cmd = [
            sys.executable,
            "-I",
            str(base_root / "runtime" / "scripts" / "verify.py"),
            "--manifest",
            manifest.strip(),
            "--base",
            base_ref,
        ]
        if contract_source.strip():
            v_cmd.extend(["--contract-source", contract_source.strip()])
        if contract_digest.strip():
            v_cmd.extend(["--contract-digest", contract_digest.strip()])
        if execute_nc:
            v_cmd.append("--execute-nc")
        if nc_command.strip():
            v_cmd.extend(["--nc-command", nc_command.strip()])
        if allow_static_nc:
            v_cmd.append("--allow-static-nc")
        if no_gh:
            v_cmd.append("--no-gh")
        if unit_class.strip():
            v_cmd.extend(["--unit-class", unit_class.strip()])
        if lighting.strip():
            v_cmd.extend(["--lighting", lighting.strip()])
        if lane.strip():
            v_cmd.extend(["--lane", lane.strip()])
        if provenance.strip():
            v_cmd.extend(["--provenance", provenance.strip()])
        if github_repo.strip():
            v_cmd.extend(["--repo", github_repo.strip()])
        vr = _run_script(v_cmd, cwd=target_repo, root=base_root,
                         timeout=VERIFY_EXECUTE_NC_TIMEOUT_S if execute_nc else VERIFY_TIMEOUT_S)
        verify_result = {
            "skipped": False,
            "ok": vr["ok"],
            "returncode": vr["returncode"],
            # verify.py exits 2 for a unit that is NOT done; anything else but 0 is no verdict.
            "could_not_run": vr["returncode"] not in (0, 2),
            "status": "pass" if vr["ok"] else "fail",
            "output": (vr["stdout"] + "\n" + vr["stderr"]).strip(),
        }

    overall_ok = bool(floor_result["ok"] and scope_result["ok"] and verify_result["ok"])
    return {
        "ok": overall_ok,
        "base": base_ref,
        "repo": str(target_repo),
        "floor_guard": floor_result,
        "diff_scope": scope_result,
        "verify": verify_result,
        "triggered_lenses": scope_result["triggered_lenses"],
    }


def render_step_summary(result: dict[str, Any]) -> str:
    """Format a GitHub Actions Markdown Step Summary table for the verification run."""
    overall = "PASS" if result["ok"] else "FAIL"
    fg = result["floor_guard"]
    ds = result["diff_scope"]
    vr = result["verify"]
    lenses = ", ".join(result.get("triggered_lenses") or []) or "none"
    lines = [
        f"## open-fleet PR Verification — `{overall}`",
        "",
        f"- **Base ref:** `{result['base']}`",
        f"- **Triggered risk lenses:** `{lenses}`",
        "",
        "| Gate | Status | Detail |",
        "|---|---|---|",
        f"| `floor_guard.py` | `{fg['status'].upper()}` | {(fg.get('output') or 'skipped').splitlines()[0][:120]} |",
        f"| `diff_scope.py` | `{ds['status'].upper()}` | lenses={lenses}"
        + (f" · error={ds['error']}" if ds.get("error") else "")
        + " |",
        f"| `verify.py` | `{vr['status'].upper()}` | {(vr.get('output') or 'skipped (no manifest provided)').splitlines()[0][:120]} |",
        "",
    ]
    if not fg["ok"] and fg.get("output"):
        lines.extend(["### Floor Guard Findings", "```text", fg["output"][:3000], "```", ""])
    if not vr["ok"] and vr.get("output"):
        lines.extend(["### Verifier Output", "```text", vr["output"][:3000], "```", ""])
    return "\n".join(lines)


def render_workflow_snippet(*, base_branch: str = "main", include_manifest: bool = False) -> str:
    """Return a copy-ready GitHub Actions workflow using the reusable open-fleet-verify composite action."""
    manifest_lines = (
        "          manifest: docs/reports/unit-manifest.json\n"
        "          execute-nc: \"true\"\n"
        "          nc-command: \"pytest tests/\"\n"
        if include_manifest
        else "          # Optional: bind an evidence manifest & executed negative control\n"
        "          # manifest: docs/reports/unit-manifest.json\n"
    )
    return (
        "name: open-fleet PR Verification\n"
        "\n"
        "on:\n"
        "  pull_request:\n"
        f"    branches: [{base_branch}]\n"
        "\n"
        "permissions:\n"
        "  contents: read\n"
        "\n"
        "jobs:\n"
        "  open-fleet-verify:\n"
        "    runs-on: ubuntu-latest\n"
        "    timeout-minutes: 40\n"
        "    steps:\n"
        "      - uses: actions/checkout@v4\n"
        "        with:\n"
        "          fetch-depth: 0\n"
        "          persist-credentials: false\n"
        "      - name: Run open-fleet PR verification gate\n"
        "        # outside the open-fleet repository use: "
        "ravidsrk/open-fleet/.github/actions/open-fleet-verify@<release tag or commit SHA>\n"
        "        uses: ./.github/actions/open-fleet-verify\n"
        "        with:\n"
        "          base-ref: origin/${{ github.base_ref }}\n"
        "          run-floor-guard: \"true\"\n"
        "          run-diff-scope: \"true\"\n"
        f"{manifest_lines}"
    )


def _write_github_outputs(result: dict[str, Any]) -> None:
    out_path = (os.environ.get("GITHUB_OUTPUT") or "").strip()
    if out_path:
        lenses = ",".join(result.get("triggered_lenses") or [])
        with Path(out_path).open("a", encoding="utf-8") as fh:
            fh.write(f"overall-ok={'true' if result['ok'] else 'false'}\n")
            fh.write(f"floor-guard-status={result['floor_guard']['status']}\n")
            fh.write(f"diff-scope-status={result['diff_scope']['status']}\n")
            fh.write(f"verify-status={result['verify']['status']}\n")
            fh.write(f"triggered-lenses={lenses}\n")
    summary_path = (os.environ.get("GITHUB_STEP_SUMMARY") or "").strip()
    if summary_path:
        with Path(summary_path).open("a", encoding="utf-8") as fh:
            fh.write(render_step_summary(result) + "\n")


class _BadBoolean(ValueError):
    """A boolean input spelled neither way (AR-53, #811)."""


def _parse_bool(val: str | bool, name: str = "value", default: bool = False) -> bool:
    """One rule, as the Action's native path reads it: 1/true/yes/on or 0/false/no/off, trimmed and
    in any case; empty is the input's default. Anything else raises: reading `enabled` as false
    skipped the floor guard and printed PASS where the native path ran it (AR-53, #811)."""
    if isinstance(val, bool):
        return val
    text = str(val or "").strip().lower()
    if not text:
        return default
    if text in ("1", "true", "yes", "on"):
        return True
    if text in ("0", "false", "no", "off"):
        return False
    raise _BadBoolean(f"input {name} must be true or false (1/0, yes/no, on/off are read too), got {val!r}")


def refuse(err: ValueError, *, as_json: bool) -> int:
    """Report inputs that no check could run on: exit 2, as the native engine."""
    if as_json:
        print(json.dumps({"ok": False, "error": str(err)}))
    else:
        print(f"open-fleet ci-check: FAIL: {err}", file=sys.stderr)
    return 2


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="open-fleet ci-check", description="Run open-fleet PR verification gate")
    parser.add_argument("--root", default="", help="open-fleet catalog root")
    parser.add_argument("--repo", default=".", help="target repository path")
    parser.add_argument("--base", default=os.environ.get("OF_BASE_REF", "origin/main"))
    parser.add_argument("--run-floor-guard", default=os.environ.get("OF_RUN_FLOOR_GUARD", "true"))
    parser.add_argument("--run-diff-scope", default=os.environ.get("OF_RUN_DIFF_SCOPE", "true"))
    parser.add_argument("--strict-scope", default=os.environ.get("OF_STRICT_SCOPE", "false"))
    parser.add_argument("--fail-on-risk-lenses", default=os.environ.get("OF_FAIL_ON_RISK_LENSES", "false"))
    parser.add_argument("--manifest", default=os.environ.get("OF_MANIFEST", ""))
    parser.add_argument("--contract-source", default=os.environ.get("OF_CONTRACT_SOURCE", ""))
    parser.add_argument("--contract-digest", default=os.environ.get("OF_CONTRACT_DIGEST", ""))
    parser.add_argument("--execute-nc", default=os.environ.get("OF_EXECUTE_NC", "false"))
    parser.add_argument("--nc-command", default=os.environ.get("OF_NC_COMMAND", ""))
    parser.add_argument("--allow-static-nc", default=os.environ.get("OF_ALLOW_STATIC_NC", "false"))
    parser.add_argument("--no-gh", default=os.environ.get("OF_NO_GH", "false"))
    parser.add_argument("--unit-class", default=os.environ.get("OF_UNIT_CLASS", ""))
    parser.add_argument("--lighting", default=os.environ.get("OF_LIGHTING", ""))
    parser.add_argument("--lane", default=os.environ.get("OF_LANE", ""))
    parser.add_argument("--provenance", default=os.environ.get("OF_PROVENANCE", ""))
    parser.add_argument("--github-repo", default=os.environ.get("OF_GITHUB_REPO", ""))
    parser.add_argument("--auto-nc", default=os.environ.get("OF_AUTO_NC", "false"),
                        help="native engine only: this Python fallback refuses it (exit 2)")
    parser.add_argument("--test-cmd", default=os.environ.get("OF_TEST_CMD", ""),
                        help="native engine only: this Python fallback refuses it (exit 2)")
    parser.add_argument("--sarif-file", default=os.environ.get("OF_SARIF_FILE", ""),
                        help="native engine only: this Python fallback refuses it (exit 2)")
    parser.add_argument("--json", action="store_true", help="emit structured JSON result")
    args = parser.parse_args(argv)
    try:
        flags = {name: _parse_bool(getattr(args, name.replace("-", "_")), name, default)
                 for name, default in (("run-floor-guard", True), ("run-diff-scope", True),
                                       ("strict-scope", False), ("fail-on-risk-lenses", False),
                                       ("auto-nc", False), ("execute-nc", False),
                                       ("allow-static-nc", False), ("no-gh", False))}
    except _BadBoolean as err:
        print(f"open-fleet ci-check: {err}", file=sys.stderr)
        return 2

    # AR-12 (#811): manifest-free auto-nc (with its test-cmd) and SARIF output exist only in the
    # native engine. Dropping them here reported PASS where the native engine fails the same
    # tautological test, so the fallback refuses instead of grading what it did not check.
    native_only = [name for name, given in (("auto-nc", flags["auto-nc"]),
                                            ("test-cmd", bool(str(args.test_cmd).strip())),
                                            ("sarif-file", bool(str(args.sarif_file).strip())))
                   if given]
    if native_only:
        print(f"open-fleet ci-check (Python fallback): input(s) {', '.join(native_only)} need the native "
              "open-fleet engine; this fallback has no manifest-free auto-nc and writes no SARIF, so it "
              "refuses rather than report a verdict it did not check. Use the native engine "
              "(OPEN_FLEET_BIN, open-fleet on PATH, or auto-download on a platform with a release "
              "asset) or remove the input(s).", file=sys.stderr)
        return 2

    root = Path(args.root).expanduser().resolve() if args.root else find_catalog_root()
    repo = Path(args.repo).expanduser().resolve()
    try:
        res = run_ci_verify(
            base=args.base,
            root=root,
            repo=repo,
            run_floor_guard=flags["run-floor-guard"],
            run_diff_scope=flags["run-diff-scope"],
            strict_scope=flags["strict-scope"],
            fail_on_risk_lenses=flags["fail-on-risk-lenses"],
            manifest=args.manifest,
            contract_source=args.contract_source,
            contract_digest=args.contract_digest,
            execute_nc=flags["execute-nc"],
            nc_command=args.nc_command,
            allow_static_nc=flags["allow-static-nc"],
            no_gh=flags["no-gh"],
            unit_class=args.unit_class,
            lighting=args.lighting,
            lane=args.lane,
            provenance=args.provenance,
            github_repo=args.github_repo,
        )
    except ValueError as err:
        return refuse(err, as_json=args.json)
    _write_github_outputs(res)
    if args.json:
        print(json.dumps(res, indent=2))
    else:
        print(render_step_summary(res))
    return ci_exit_code(res)


if __name__ == "__main__":
    sys.exit(main())
