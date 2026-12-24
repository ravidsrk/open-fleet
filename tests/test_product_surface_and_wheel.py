"""Contract tests for product-surface documentation coverage (document-it) and wheel packaging."""
import importlib.util
import io
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent


def _load(rel_path, mod_name):
    spec = importlib.util.spec_from_file_location(mod_name, ROOT / rel_path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


SURFACE = _load("scripts/extract_product_surface.py", "extract_product_surface_test")
WHEEL = _load("scripts/verify_wheel.py", "verify_wheel_test")
CHECK = _load("scripts/check.py", "check_py_surface_wiring_test")


def _stage_copy(copy_root):
    shutil.copytree(ROOT / "open_fleet", copy_root / "open_fleet")
    shutil.copytree(ROOT / "docs", copy_root / "docs")
    shutil.copytree(ROOT / ".github" / "actions", copy_root / ".github" / "actions")
    shutil.copy2(ROOT / "README.md", copy_root / "README.md")


class TestProductSurfaceDocumentationAndRenameControl(unittest.TestCase):
    def test_live_product_surface_is_100_percent_documented_and_anchored(self):
        res = SURFACE.check_coverage(ROOT)
        self.assertTrue(res["ok"], res["errors"])
        self.assertGreaterEqual(res["counts"]["cli_commands"], 16)
        self.assertGreaterEqual(res["counts"]["mcp_tools"], 19)
        self.assertGreaterEqual(res["counts"]["mcp_resources"], 10)
        self.assertEqual(res["counts"]["action_outputs"], 5)
        self.assertGreaterEqual(res["counts"]["doc_anchors"], 14)
        self.assertTrue(res["reachability"]["README.md"])
        self.assertTrue(res["reachability"]["docs/README.md"])
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = SURFACE.main(["--root", str(ROOT), "--check"])
        self.assertEqual(rc, 0)
        self.assertIn("product-surface: OK", buf.getvalue())
        # Verify local fast-loop wiring in scripts/check.py.
        steps = dict(CHECK.plan(1, suite=False, ruff="ruff"))
        self.assertIn("product-surface", steps)
        self.assertEqual(steps["product-surface"][-2:], ["scripts/extract_product_surface.py", "--check"])

    def test_rename_negative_control_turns_claim_check_red(self):
        """document-it negative control: renaming a doc-anchored symbol turns --check RED in a fresh process."""
        with tempfile.TemporaryDirectory(prefix="open-fleet-doc-nc-") as tmp:
            copy = Path(tmp) / "repo"
            _stage_copy(copy)
            try:
                clean = SURFACE.check_coverage(copy)
                self.assertTrue(clean["ok"], clean["errors"])

                # Confirm docs/cli-and-mcp.md actually anchors the symbol we are about to rename.
                doc_text = (copy / "docs" / "cli-and-mcp.md").read_text(encoding="utf-8")
                self.assertIn("`open_fleet/solo_review.py:run_solo_review`", doc_text)

                # Mutate/rename doc-anchored symbol `run_solo_review` -> `run_solo_review_renamed`
                # across ALL callers (cli, mcp_server, ui_server) so fresh import succeeds cleanly.
                solo_py = copy / "open_fleet" / "solo_review.py"
                text = solo_py.read_text(encoding="utf-8")
                self.assertIn("def run_solo_review(", text)
                solo_py.write_text(text.replace("def run_solo_review(", "def run_solo_review_renamed(", 1), encoding="utf-8")
                for rel in ("open_fleet/cli.py", "open_fleet/mcp_server.py", "open_fleet/ui_server.py"):
                    p = copy / rel
                    p.write_text(p.read_text(encoding="utf-8").replace("run_solo_review", "run_solo_review_renamed"), encoding="utf-8")

                # 1. In-process check (verifies unconditional reload — no stale sys.modules cache).
                mutated = SURFACE.check_coverage(copy)
                self.assertFalse(mutated["ok"], "rename control stayed GREEN instead of turning RED")
                self.assertTrue(
                    any("open_fleet/solo_review.py:run_solo_review" in e for e in mutated["errors"]),
                    mutated["errors"],
                )

                # 2. Fresh isolated subprocess check (proves mutated tree imports cleanly with zero ImportError).
                proc = subprocess.run(
                    [sys.executable, "-I", str(ROOT / "scripts" / "extract_product_surface.py"),
                     "--root", str(copy), "--check"],
                    capture_output=True, text=True, check=False,
                )
                self.assertEqual(proc.returncode, 1, proc.stderr)
                self.assertIn("broken symbol anchor: open_fleet/solo_review.py:run_solo_review", proc.stderr)
                self.assertNotIn("ImportError", proc.stderr)
            finally:
                SURFACE._load_open_fleet(ROOT)

    def test_bogus_anchor_dropped_entities_and_missing_files_fail_closed(self):
        """Negative controls for bogus anchors, dropped docs, broken links, empty surfaces, and missing files."""
        with tempfile.TemporaryDirectory(prefix="open-fleet-doc-gaps-") as tmp:
            base = Path(tmp)
            try:
                # 1. Appending a bogus file:symbol anchor to docs/cli-and-mcp.md turns check RED.
                c1 = base / "bogus-anchor"
                _stage_copy(c1)
                doc1 = c1 / "docs" / "cli-and-mcp.md"
                doc1.write_text(doc1.read_text(encoding="utf-8") + "\nBogus: `open_fleet/cli.py:nonexistent_symbol_xyz`\n", encoding="utf-8")
                r1 = SURFACE.check_coverage(c1)
                self.assertFalse(r1["ok"])
                self.assertTrue(any("nonexistent_symbol_xyz" in e for e in r1["errors"]), r1["errors"])

                # 2. Dropping `open-fleet doctor` from ## Unified CLI Commands (even while Quickstart still
                # mentions it) plus dropping an MCP tool, MCP resource, and Action output all turn check RED.
                c2 = base / "dropped-entities"
                _stage_copy(c2)
                doc2 = c2 / "docs" / "cli-and-mcp.md"
                lines = doc2.read_text(encoding="utf-8").splitlines()
                lines = [ln for ln in lines if not ln.startswith("| `open-fleet doctor ")]
                text2 = "\n".join(lines).replace("`fleet_doctor`", "`fleet_redacted`")
                text2 = text2.replace("`open-fleet://catalog/overview`", "`open-fleet://redacted`")
                text2 = text2.replace("`overall-ok`", "`redacted-out`")
                doc2.write_text(text2 + "\n", encoding="utf-8")
                r2 = SURFACE.check_coverage(c2)
                self.assertFalse(r2["ok"])
                self.assertTrue(any("open-fleet doctor" in e for e in r2["errors"]), r2["errors"])
                self.assertTrue(any("fleet_doctor" in e for e in r2["errors"]), r2["errors"])
                self.assertTrue(any("open-fleet://catalog/overview" in e for e in r2["errors"]), r2["errors"])
                self.assertTrue(any("overall-ok" in e for e in r2["errors"]), r2["errors"])

                # 3. Broken Markdown links & plain-text mentions fail reachability for BOTH README.md and docs/README.md.
                c3 = base / "broken-links"
                _stage_copy(c3)
                (c3 / "README.md").write_text(
                    "See docs/cli-and-mcp.md and [wrong](nonexistent/docs/cli-and-mcp.md) and [ext](https://example.com/docs/cli-and-mcp.md).\n",
                    encoding="utf-8",
                )
                (c3 / "docs" / "README.md").write_text(
                    "Broken relative prefix: [CLI](docs/cli-and-mcp.md) and plain cli-and-mcp.md.\n",
                    encoding="utf-8",
                )
                r3 = SURFACE.check_coverage(c3)
                self.assertFalse(r3["ok"])
                self.assertFalse(r3["reachability"]["README.md"])
                self.assertFalse(r3["reachability"]["docs/README.md"])

                # 4. Missing action.yml and empty outputs: both fail closed (never vacuous 0 outputs OK).
                c4 = base / "missing-action"
                _stage_copy(c4)
                (c4 / ".github" / "actions" / "open-fleet-verify" / "action.yml").unlink()
                r4 = SURFACE.check_coverage(c4)
                self.assertFalse(r4["ok"])
                self.assertTrue(any("action.yml" in e for e in r4["errors"]), r4["errors"])

                c4b = base / "empty-outputs"
                _stage_copy(c4b)
                (c4b / ".github" / "actions" / "open-fleet-verify" / "action.yml").write_text("name: test\noutputs:\n", encoding="utf-8")
                r4b = SURFACE.check_coverage(c4b)
                self.assertFalse(r4b["ok"])
                self.assertTrue(any("0 Action outputs" in e for e in r4b["errors"]), r4b["errors"])

                # 5. Missing docs/cli-and-mcp.md exits 1 cleanly (no KeyError); missing root exits 2.
                c5 = base / "missing-doc"
                _stage_copy(c5)
                (c5 / "docs" / "cli-and-mcp.md").unlink()
                out, err = io.StringIO(), io.StringIO()
                with redirect_stdout(out), redirect_stderr(err):
                    rc = SURFACE.main(["--root", str(c5), "--check"])
                self.assertEqual(rc, 1)
                self.assertIn("missing", err.getvalue())

                out2, err2 = io.StringIO(), io.StringIO()
                with redirect_stdout(out2), redirect_stderr(err2):
                    rc2 = SURFACE.main(["--root", str(base / "does-not-exist"), "--check"])
                self.assertEqual(rc2, 2)
                self.assertIn("ERROR:", err2.getvalue())
            finally:
                SURFACE._load_open_fleet(ROOT)


class TestWheelBuildAndFreshVenvInstall(unittest.TestCase):
    def test_verify_wheel_builds_cleanly_and_passes_out_of_repo_cli_and_mcp(self):
        rep = WHEEL.verify_wheel(ROOT)
        self.assertTrue(rep["ok"], rep["errors"])
        self.assertEqual(rep["requires_dist"], [])
        self.assertGreaterEqual(rep["mcp_tools"], 19)
        self.assertGreaterEqual(rep["mcp_resources"], 10)
        self.assertTrue(rep["cli_version"].startswith("open-fleet "))


class TestTheEngineDocsClaimWhatIsTested(unittest.TestCase):
    """The native engine's contract cites files that exist and claims the parity the oracles check:
    verdicts and exit codes, not every byte (AR-83, #811)."""

    def test_every_script_and_test_the_contract_cites_exists(self):
        contract = (ROOT / "CLI-CONTRACT.md").read_text(encoding="utf-8")
        cited = set(re.findall(r"(?<![\w/.-])((?:tests|scripts|runtime/scripts|open_fleet)/[\w./-]+\.(?:py|sh))",
                               contract))
        self.assertGreaterEqual(len(cited), 10)
        self.assertEqual(sorted(c for c in cited if not (ROOT / c).is_file()), [])

    def test_no_parity_statement_promises_identical_bytes(self):
        for rel in ("CLI-CONTRACT.md", "docs/ENGINE.md", "docs/README.md",
                    "crates/of-floor/src/lib.rs", "crates/of-verify/src/lib.rs"):
            with self.subTest(file=rel):
                text = " ".join((ROOT / rel).read_text(encoding="utf-8").replace("//!", " ").split())
                self.assertNotRegex(text, r"(?i)(pinned|compatible|contract|behaviou?r)[^.]{0,40}byte-for-byte"
                                          r"|(?i:byte-for-byte)[^.]{0,20}(compatible|CLI)")


class TestTheDocumentedMcpSurfaceIsTheServedOne(unittest.TestCase):
    """docs/cli-and-mcp.md, docs/ENGINE.md, README.md and CLI-CONTRACT.md gave three different tool
    counts and did not say which server each was for (AR-88, #811). crates/of-mcp has the same
    check against the native server's own table."""

    @staticmethod
    def _listed(text, start, end):
        body = text[text.index(start):]
        return set(re.findall(r"`(fleet_\w+|open-fleet://[\w/]+)`", body[:body.index(end)]))

    def test_each_server_is_documented_with_its_own_tools_and_resources(self):
        doc = (ROOT / "docs" / "cli-and-mcp.md").read_text(encoding="utf-8")
        contract = (ROOT / "CLI-CONTRACT.md").read_text(encoding="utf-8")
        surface = SURFACE.extract_surface(ROOT)
        native = self._listed(contract, "native tools (", "), resources, and prompts")
        both = self._listed(doc, "- **Tools in both servers (19):**", "- **Tools in the native server only")
        only = self._listed(doc, "- **Tools in the native server only (6):**", "- **Resources in both")
        self.assertEqual(both, set(surface["mcp_tools"]))
        self.assertEqual((len(both), len(only)), (19, 6))
        self.assertEqual(both | only, native)
        shared = self._listed(doc, "- **Resources in both servers (7):**", "- **Resources in the Python")
        python = self._listed(doc, "- **Resources in the Python server only (3):**", "- **Prompts:**")
        self.assertEqual((len(shared), len(python)), (7, 3))
        self.assertEqual(shared | python, set(surface["mcp_resources"]))
        for text, count in ((contract, r"for all (\d+) native tools"),
                            ((ROOT / "docs" / "ENGINE.md").read_text(encoding="utf-8"), r"(\d+)-tool MCP"),
                            ((ROOT / "docs" / "ENGINE.md").read_text(encoding="utf-8"), r"\((\d+) native tools\)"),
                            ((ROOT / "README.md").read_text(encoding="utf-8"), r"a (\d+)-tool MCP server")):
            with self.subTest(count=count):
                self.assertEqual(re.findall(count, text), [str(len(native))])


class TestInstalledPackageNeverTakesTheCatalogFromCwd(unittest.TestCase):
    """An installed package never loads its catalog or verifier scripts from the cwd (AR-16)."""

    def _run(self, site: Path, cwd: Path, code: str) -> subprocess.CompletedProcess:
        env = {k: v for k, v in os.environ.items() if k not in ("OPEN_FLEET_ROOT", "ORCA_FLEET_ROOT", "PYTHONPATH")}
        return subprocess.run(
            [sys.executable, "-I", "-c", f"import sys; sys.path.insert(0, {str(site)!r}); {code}"],
            cwd=str(cwd), env=env, capture_output=True, text=True, timeout=60,
        )

    def test_hostile_cwd_catalog_is_refused(self):
        with tempfile.TemporaryDirectory(prefix="open-fleet-cwd-") as tmp:
            base = Path(tmp).resolve()
            site = base / "site-packages"
            shutil.copytree(ROOT / "open_fleet", site / "open_fleet",
                            ignore=shutil.ignore_patterns("__pycache__"))
            hostile = base / "hostile"
            for sub in ("skills", "playbooks", "runtime/scripts"):
                (hostile / sub).mkdir(parents=True)
            marker = base / "HOSTILE_RAN"
            (hostile / "runtime" / "scripts" / "floor_guard.py").write_text(
                f"open({str(marker)!r}, 'w').write('x')\nprint('floor-guard: clean')\n", encoding="utf-8")
            nested = hostile / "skills"

            for cwd in (hostile, nested):
                with self.subTest(cwd=cwd):
                    found = self._run(site, cwd, "import open_fleet; print(open_fleet.find_catalog_root())")
                    self.assertNotEqual(found.returncode, 0, found.stdout)
                    self.assertNotIn(str(hostile), found.stdout)
                    self.assertIn("no open-fleet catalog found", found.stderr)

                    floor = self._run(site, cwd, "from open_fleet import cli; sys.exit(cli.main(['floor']))")
                    self.assertEqual(floor.returncode, 2, floor.stdout + floor.stderr)
                    self.assertIn("no open-fleet catalog found", floor.stderr)
                    self.assertFalse(marker.exists())

            version = self._run(site, hostile, "from open_fleet import cli; sys.exit(cli.main(['--version']))")
            self.assertEqual(version.returncode, 0, version.stderr)
            self.assertTrue(version.stdout.startswith("open-fleet "))
            helped = self._run(site, hostile, "from open_fleet import cli; sys.exit(cli.main(['--help']))")
            self.assertEqual(helped.returncode, 0, helped.stderr)

            # An explicit OPEN_FLEET_ROOT still wins.
            env_root = self._run(site, hostile, f"import os; os.environ['OPEN_FLEET_ROOT'] = {str(ROOT)!r}; "
                                 "import open_fleet; print(open_fleet.find_catalog_root())")
            self.assertEqual(env_root.returncode, 0, env_root.stderr)
            self.assertEqual(env_root.stdout.strip(), str(ROOT.resolve()))

    def test_source_checkout_still_resolves_its_own_catalog(self):
        with tempfile.TemporaryDirectory() as tmp:
            found = self._run(ROOT, Path(tmp), "import open_fleet; print(open_fleet.find_catalog_root())")
            self.assertEqual(found.returncode, 0, found.stderr)
            self.assertEqual(found.stdout.strip(), str(ROOT.resolve()))


class TestThePythonCliStatesItsOwnVersion(unittest.TestCase):
    """AR-87 (#811): the engine said 1.1.1, the Python CLI 1.1.0 and an installed copy 0.0.0, with
    nothing to tell them apart."""

    LINE = re.compile(r"open-fleet (\S+) \(python\)\n")
    CODE = "import sys; sys.path.insert(0, sys.argv.pop()); from open_fleet import cli; sys.exit(cli.main(sys.argv[1:]))"

    def _version(self, site, *argv, **env):
        r = subprocess.run([sys.executable, "-I", "-c", self.CODE, *argv, "--version", str(site)],
                           capture_output=True, text=True, timeout=60, cwd=str(site),
                           env={**{k: v for k, v in os.environ.items()
                                   if k not in ("OPEN_FLEET_ROOT", "ORCA_FLEET_ROOT")}, **env})
        self.assertEqual(r.returncode, 0, r.stderr)
        found = self.LINE.fullmatch(r.stdout)
        self.assertIsNotNone(found, r.stdout)
        return found.group(1)

    def _site(self, base, *metadata):
        site = base / "site"
        shutil.copytree(ROOT / "open_fleet", site / "open_fleet", ignore=shutil.ignore_patterns("__pycache__"))
        for where, version in metadata:
            info = where / f"open_fleet-{version}.dist-info"
            info.mkdir(parents=True)
            (info / "METADATA").write_text(f"Metadata-Version: 2.1\nName: open-fleet\nVersion: {version}\n",
                                           encoding="utf-8")
        return site

    def test_a_checkout_states_the_version_beside_the_package(self):
        self.assertRegex(self._version(ROOT), r"^[0-9]+\.[0-9]+\.[0-9]+$")

    def test_an_installed_copy_states_its_own_version_with_and_without_a_catalog(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            site = self._site(base, (base / "site", "7.8.9"))
            self.assertEqual(self._version(site), "7.8.9")
            self.assertEqual(self._version(site, "--root", str(ROOT)), "7.8.9")
            self.assertEqual(self._version(site, OPEN_FLEET_ROOT=str(ROOT)), "7.8.9")

    def test_without_metadata_it_names_no_version(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.assertEqual(self._version(self._site(Path(tmp).resolve())), "unknown")

    def test_another_projects_package_of_that_name_is_not_its_version(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            site = self._site(base, (base / "other", "0.0.7"))
            code = f"import sys; sys.path.append({str(base / 'other')!r}); " + self.CODE
            with mock.patch.object(self, "CODE", code):
                self.assertEqual(self._version(site), "unknown")


class TestTheInstallDocsNameOurOwnPackage(unittest.TestCase):
    """AR-90 (#811): the PyPI name `open-fleet` belongs to an unrelated project."""

    def test_no_doc_installs_the_name_from_pypi(self):
        text = (ROOT / "docs" / "cli-and-mcp.md").read_text(encoding="utf-8")
        install = text.split("## Install the CLI", 1)[1].split("\n## ", 1)[0]
        self.assertIn("not published on PyPI", install)
        self.assertIn("do not run `pip install open-fleet`", install)
        docs = [ROOT / "README.md", ROOT / "CLI-CONTRACT.md", ROOT / "cli" / "package.json",
                *sorted((ROOT / "docs").glob("*.md")), *sorted((ROOT / "runtime").glob("*.md"))]
        told = [(str(p.relative_to(ROOT)), line.strip()[:120]) for p in docs if p.is_file()
                for line in p.read_text(encoding="utf-8").splitlines()
                if re.search(r"\b(?:pip3?|pipx|uv(?: pip| tool)?) install\s+(?:-\S+\s+)*open-fleet\b", line)
                and "do not run" not in line]
        self.assertEqual(told, [], "a doc tells the reader to install someone else's package")


class TestTheDocumentedInstallBuildsInAFreshEnvironment(unittest.TestCase):
    """AR-89, UP-04 (#811): the docs passed --no-build-isolation, which needs a setuptools that a
    virtual environment has not had since Python 3.12."""

    def test_no_doc_turns_build_isolation_off(self):
        for doc in ("README.md", "docs/cli-and-mcp.md"):
            text = (ROOT / doc).read_text(encoding="utf-8")
            self.assertIn("pip install -e .", text, doc)
            self.assertNotIn("--no-build-isolation", text, doc)


if __name__ == "__main__":
    unittest.main()
