#!/usr/bin/env python3
"""Contract tests for the Wave 1 Rust engine workspace, launcher, and npm packaging."""
import argparse
import contextlib
import hashlib
import importlib.util
import io
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent


class RustEnginePackaging(unittest.TestCase):
    def test_engine_version_matches_workspace_and_cli_packages(self):
        version = (ROOT / "ENGINE_VERSION").read_text(encoding="utf-8").strip()
        self.assertRegex(version, r"^\d+\.\d+\.\d+$")

        cargo = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
        self.assertEqual(cargo["workspace"]["package"]["version"], version)
        self.assertEqual(
            cargo["workspace"]["members"],
            [
                "crates/of-common",
                "crates/of-floor",
                "crates/of-install",
                "crates/of-ledgers",
                "crates/of-catalog",
                "crates/of-verify",
                "crates/of-hook",
                "crates/of-mcp",
                "crates/of-cli",
            ],
        )
        self.assertTrue((ROOT / "Cargo.lock").is_file(), "Cargo.lock must be committed")

        cli_pkg = json.loads((ROOT / "cli" / "package.json").read_text(encoding="utf-8"))
        self.assertEqual(cli_pkg["version"], version)
        self.assertEqual(cli_pkg["bin"], {"open-fleet": "bin/open-fleet.js"})

        opt_deps = cli_pkg.get("optionalDependencies", {})
        self.assertEqual(len(opt_deps), 5)
        for pkg_name, pkg_ver in opt_deps.items():
            self.assertEqual(pkg_ver, version, f"{pkg_name} version mismatch")

        platform_dirs = sorted((ROOT / "cli" / "platform-packages").iterdir())
        self.assertEqual(
            [p.name for p in platform_dirs],
            ["darwin-arm64", "darwin-x64", "linux-arm64", "linux-x64", "windows-x64"],
        )
        for pdir in platform_dirs:
            ppkg = json.loads((pdir / "package.json").read_text(encoding="utf-8"))
            self.assertEqual(ppkg["version"], version)
            self.assertIn(ppkg["name"], opt_deps)

    def test_launcher_scripts_are_executable_and_verify_sha256(self):
        sh_launcher = ROOT / "scripts" / "open-fleet"
        js_launcher = ROOT / "cli" / "bin" / "open-fleet.js"
        for launcher in (sh_launcher, js_launcher):
            self.assertTrue(launcher.is_file(), f"missing {launcher}")
            mode = launcher.stat().st_mode
            self.assertTrue(mode & stat.S_IXUSR, f"{launcher} is not executable")

        sh_text = sh_launcher.read_text(encoding="utf-8")
        self.assertIn("sha256", sh_text.lower())
        self.assertIn("ENGINE_VERSION", sh_text)
        self.assertIn("OPEN_FLEET_BIN", sh_text)

        js_text = js_launcher.read_text(encoding="utf-8")
        self.assertIn("sha256", js_text.lower())
        self.assertIn("OPEN_FLEET_BIN", js_text)

        installer = ROOT / "scripts" / "install-engine.sh"
        self.assertTrue(installer.is_file(), "missing scripts/install-engine.sh")
        self.assertTrue(installer.stat().st_mode & stat.S_IXUSR, "scripts/install-engine.sh must be executable")
        inst_text = installer.read_text(encoding="utf-8")
        version = (ROOT / "ENGINE_VERSION").read_text(encoding="utf-8").strip()
        self.assertIn(f'DEFAULT_VERSION="{version}"', inst_text)
        self.assertIn("sha256", inst_text.lower())
        self.assertIn("OPEN_FLEET_INSTALL_DIR", inst_text)

        release_wf = (ROOT / ".github" / "workflows" / "release-engine.yml").read_text(encoding="utf-8")
        self.assertIn("open-fleet.rb", release_wf)
        self.assertIn("publish-npm", release_wf)

    def _published(self) -> list[list[str]]:
        """The `npm` command lines of the release workflow's publish step, run against a stand-in npm."""
        text = (ROOT / ".github" / "workflows" / "release-engine.yml").read_text(encoding="utf-8")
        step = text.split("      - name: Publish @open-fleet/cli and platform packages", 1)[1]
        script = "\n".join(ln[10:] for ln in step.split("        run: |\n", 1)[1].splitlines())
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            shutil.copytree(ROOT / "cli", root / "cli")
            (root / "dist").mkdir()
            for plat in (root / "cli" / "platform-packages").iterdir():
                ext = ".exe" if plat.name.startswith("windows") else ""
                (root / "dist" / f"open-fleet-{plat.name}{ext}").write_text("binary\n", encoding="utf-8")
            npm = root / "bin" / "npm"
            npm.parent.mkdir()
            npm.write_text('#!/bin/sh\nprintf "%s\\n" "$*" >> "$NPM_LOG"\n', encoding="utf-8")
            npm.chmod(0o755)
            env = {**os.environ, "PATH": f"{npm.parent}{os.pathsep}{os.environ['PATH']}", "TAG_NAME": "engine-v0.0.0",
                   "NODE_AUTH_TOKEN": "none", "NPM_LOG": str(root / "log"), "GITHUB_STEP_SUMMARY": str(root / "summary")}
            r = subprocess.run(["bash", "-c", script], cwd=root, env=env, capture_output=True, text=True, timeout=60)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            return [ln.split() for ln in (root / "log").read_text(encoding="utf-8").splitlines()]

    def test_the_release_publishes_our_folders_not_registry_packages(self):
        """AR-142 (#811): `npm publish cli` packs the registry's unrelated package named `cli`; only a
        path that starts with ./ is certain to mean the folder."""
        names = []
        for command, target, *_ in self._published():
            self.assertEqual(command, "publish")
            self.assertTrue(target.startswith("./"), f"npm may read {target!r} as a registry package")
            names.append(json.loads((ROOT / target / "package.json").read_text(encoding="utf-8"))["name"])
        wrapper = json.loads((ROOT / "cli" / "package.json").read_text(encoding="utf-8"))
        self.assertEqual(names, [*sorted(wrapper["optionalDependencies"]), wrapper["name"]])

    def test_every_npm_package_names_its_own_repository(self):
        """UP-28 (#811): npm ties a package to its source, and to a trusted publisher, by this field,
        letter for letter, and nothing else in CI would notice a typo in it."""
        for folder in ("cli", *(f"cli/platform-packages/{p.name}" for p in (ROOT / "cli" / "platform-packages").iterdir())):
            with self.subTest(folder):
                package = json.loads((ROOT / folder / "package.json").read_text(encoding="utf-8"))
                self.assertEqual(package["repository"], {
                    "type": "git", "url": "https://github.com/ravidsrk/open-fleet.git", "directory": folder})

    def test_docs_and_contract_exist(self):
        contract = (ROOT / "CLI-CONTRACT.md").read_text(encoding="utf-8")
        self.assertIn("open-fleet floor", contract)
        self.assertIn("open-fleet init", contract)
        self.assertIn("open-fleet doctor", contract)

        engine_doc = (ROOT / "docs" / "ENGINE.md").read_text(encoding="utf-8")
        self.assertIn("of-floor", engine_doc)
        self.assertIn("scripts/rust_floor_oracle.py", engine_doc)
        self.assertIn("engine_binary_sha256", engine_doc)
        self.assertIn("v1.0.0", engine_doc)

    def test_ci_runs_the_compiled_binary_smoke_test_with_a_binary(self):
        """AR-101 (#811): no job had both the test and a binary, so it returned early everywhere."""
        name = "tests.test_rust_engine_packaging.RustEnginePackaging.test_compiled_binary_smoke_if_present"
        self.assertEqual(self.id().rsplit(".", 1)[0], name.rsplit(".", 1)[0])
        workflow = (ROOT / ".github" / "workflows" / "rust-engine.yml").read_text(encoding="utf-8")
        self.assertRegex(workflow, r"OPEN_FLEET_REQUIRE_BINARY=1 python3 -I -m unittest discover -s tests "
                                   r"-p test_rust_engine_packaging\.py -k " + re.escape(name.split(".", 2)[2]))
        env = {**os.environ, "OPEN_FLEET_REQUIRE_BINARY": "1"}
        with tempfile.TemporaryDirectory() as td:  # the same test where there is no binary
            for rel in ("tests/test_rust_engine_packaging.py", "ENGINE_VERSION"):
                (Path(td) / rel).parent.mkdir(exist_ok=True)
                shutil.copy2(ROOT / rel, Path(td) / rel)
            r = subprocess.run([sys.executable, "-m", "unittest", name], cwd=td, env=env,
                               capture_output=True, text=True, timeout=120)
        self.assertEqual(r.returncode, 1, r.stderr)
        self.assertIn("there is no engine at", r.stderr)

    def test_ci_runs_the_action_with_each_engine(self):
        """AR-100 (#811): only the pinned release was run, so nothing tested the other two ways."""
        workflow = (ROOT / ".github" / "workflows" / "product-package.yml").read_text(encoding="utf-8")
        gate, wiring = workflow.split("  pr-gate:\n", 1)[1].split("  pr-gate-wiring:\n", 1)
        for job in (gate, wiring):
            self.assertIn("uses: ./.github/actions/open-fleet-verify", job)
        self.assertNotIn("GITHUB_ENV", gate, "the gate runs the pinned release")
        self.assertIn("engine: [this-pull-request, python]", wiring)
        for setting in ("cargo build --release --locked -p of-cli", '"OPEN_FLEET_BIN=', '"OPEN_FLEET_ENGINE=python"',
                        'auto-download: "false"'):
            self.assertIn(setting, wiring)

    def test_compiled_binary_smoke_if_present(self):
        ext = ".exe" if os.name == "nt" else ""
        binary = ROOT / "target" / "release" / f"open-fleet{ext}"
        if not binary.is_file():
            if os.environ.get("OPEN_FLEET_REQUIRE_BINARY") == "1":
                self.fail(f"OPEN_FLEET_REQUIRE_BINARY=1, and there is no engine at {binary}")
            return
        version = (ROOT / "ENGINE_VERSION").read_text(encoding="utf-8").strip()
        r = subprocess.run([str(binary), "--version"], capture_output=True, text=True, check=True)
        self.assertEqual(r.stdout.strip(), f"open-fleet {version}")

        doc = subprocess.run(
            [str(binary), "doctor", "--repo", str(ROOT), "--json"],
            capture_output=True, text=True, check=True,
        )
        payload = json.loads(doc.stdout)
        self.assertEqual(payload["engine_version"], version)
        self.assertTrue(payload["git_available"])
        self.assertGreaterEqual(payload["missions_count"], 22)

        with tempfile.TemporaryDirectory(prefix="of-init-smoke-") as tmp:
            init = subprocess.run(
                [str(binary), "init", "--repo", str(ROOT), "--home", tmp,
                 "--harness", "claude,cursor", "--json"],
                capture_output=True, text=True, check=True,
            )
            res = json.loads(init.stdout)
            self.assertTrue(res["ok"])
            self.assertEqual([t["harness"] for t in res["targets"]], ["claude", "cursor"])
            self.assertGreaterEqual(res["targets"][0]["missions_installed"], 22)
            self.assertTrue(res["targets"][0]["hook_wired"])
            self.assertTrue((Path(tmp) / ".claude" / "skills" / "ship-it").is_symlink())
            self.assertTrue((Path(tmp) / ".cursor" / "skills" / "ship-it").is_symlink())
            self.assertTrue((Path(tmp) / ".claude" / "settings.json").is_file())

        with tempfile.TemporaryDirectory(prefix="of-floor-only-smoke-") as tmp_fo:
            fo = subprocess.run(
                [str(binary), "init", "--repo", str(ROOT), "--home", tmp_fo,
                 "--harness", "claude", "--floor-only", "--json"],
                capture_output=True, text=True, check=True,
            )
            fo_res = json.loads(fo.stdout)
            self.assertTrue(fo_res["ok"])
            self.assertTrue(fo_res["floor_only"])
            self.assertEqual(fo_res["targets"][0]["missions_installed"], 0)
            self.assertTrue(fo_res["targets"][0]["hook_wired"])
            self.assertFalse((Path(tmp_fo) / ".claude" / "skills").exists())
            settings = json.loads((Path(tmp_fo) / ".claude" / "settings.json").read_text(encoding="utf-8"))
            self.assertIn("Stop", settings["hooks"])
            self.assertIn("TaskCompleted", settings["hooks"])
            self.assertNotIn("PreToolUse", settings["hooks"])

        sarif = subprocess.run(
            [str(binary), "floor", "--base", "HEAD", "--sarif"],
            cwd=str(ROOT), capture_output=True, text=True, check=True,
        )
        sarif_doc = json.loads(sarif.stdout)
        self.assertEqual(sarif_doc["version"], "2.1.0")
        self.assertEqual(sarif_doc["runs"][0]["tool"]["driver"]["name"], "open-fleet floor")

        auto_nc_help = subprocess.run(
            [str(binary), "verify", "--auto-nc", "--help"],
            capture_output=True, text=True, check=True,
        )
        self.assertIn("--auto-nc", auto_nc_help.stdout)
        self.assertIn("--test-cmd", auto_nc_help.stdout)


class RustOracleHarnesses(unittest.TestCase):
    @staticmethod
    def _load(path):
        spec = importlib.util.spec_from_file_location(path.stem, path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        return mod

    def test_shared_oracle_helper_default_binary_and_runner(self):
        helper = self._load(ROOT / "scripts" / "_rust_oracle.py")
        with mock.patch.dict(os.environ, {"OPEN_FLEET_BIN": "/tmp/custom-open-fleet"}):
            self.assertEqual(helper.default_binary(), Path("/tmp/custom-open-fleet"))
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("OPEN_FLEET_BIN", None)
            self.assertTrue(str(helper.default_binary()).endswith("open-fleet")
                            or str(helper.default_binary()).endswith("open-fleet.exe"))

        with tempfile.TemporaryDirectory(prefix="of-oracle-unit-") as tmp:
            stub = Path(tmp) / "open-fleet"
            stub.write_text("#!/bin/sh\necho '--base'\n", encoding="utf-8")
            stub.chmod(0o755)
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(buf):
                rc_missing = helper.run_oracle(
                    "unit_oracle", "desc", lambda b, s, a: 0, ["--bin", str(Path(tmp) / "absent")]
                )
                rc_abort = helper.run_oracle(
                    "unit_oracle", "desc", lambda b, s, a: None, ["--bin", str(stub)]
                )
                rc_empty = helper.run_oracle(
                    "unit_oracle", "desc", lambda b, s, a: 0, ["--bin", str(stub)]
                )
                rc_ok = helper.run_oracle(
                    "unit_oracle", "desc", lambda b, s, a: 0, ["--bin", str(stub)],
                    require_nonempty=False,
                )
            self.assertEqual(rc_missing, 2)
            self.assertEqual(rc_abort, 1)
            self.assertEqual(rc_empty, 1)
            self.assertEqual(rc_ok, 0)

    def test_all_rust_oracle_scripts_wire_and_filter_cleanly(self):
        oracles = sorted((ROOT / "scripts").glob("rust_*_oracle.py"))
        self.assertGreaterEqual(len(oracles), 11)
        self.assertGreaterEqual(len(oracles), 15)
        # An oracle's main() must hand back the process's own subprocess (the leak made every
        # later `[python, dispatch-sign.py, ...]` in this worker run a deleted stub). Restored
        # here whatever an oracle does, so a regression is reported by THIS test only.
        self.addCleanup(setattr, subprocess, "Popen", subprocess.Popen)
        self.addCleanup(setattr, subprocess, "run", subprocess.run)
        with tempfile.TemporaryDirectory(prefix="of-oracle-stub-") as tmp:
            stub = Path(tmp) / "open-fleet"
            stub.write_text("#!/bin/sh\necho 'Usage: open-fleet floor --base REF'\n", encoding="utf-8")
            stub.chmod(0o755)
            missing = Path(tmp) / "no-such-bin"
            for oracle_path in oracles:
                with self.subTest(oracle=oracle_path.name):
                    mod = self._load(oracle_path)
                    patched_before = (subprocess.run, subprocess.Popen)
                    buf = io.StringIO()
                    with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(buf):
                        rc_missing = mod.main(["--bin", str(missing)])
                        rc_dry = mod.main(["--bin", str(stub), "-k", "__no_such_test_pattern__"])
                    self.assertEqual(rc_missing, 2)
                    self.assertEqual(rc_dry, 1)
                    self.assertIn("running 0 end-to-end CLI tests", buf.getvalue())
                    self.assertEqual((subprocess.run, subprocess.Popen), patched_before,
                                     f"{oracle_path.name} main() left subprocess patched")

    def test_deny_hook_oracle_supports_suite_selection(self):
        mod = self._load(ROOT / "scripts" / "rust_deny_hook_oracle.py")
        self.assertEqual(set(mod.SUITES), {"deny_hook", "multi", "conformance", "trajectory"})
        with tempfile.TemporaryDirectory(prefix="of-dh-suite-") as tmp:
            stub = Path(tmp) / "open-fleet"
            stub.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            stub.chmod(0o755)
            for key in sorted(mod.SUITES):
                with self.subTest(suite=key):
                    buf = io.StringIO()
                    with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(buf):
                        rc = mod.main(["--bin", str(stub), "--suite", key,
                                       "-k", "__no_such_test_pattern__"])
                    self.assertEqual(rc, 1)
                    self.assertIn("running 0 end-to-end CLI tests", buf.getvalue())



class TheVerifyOracleReachesTheEngineAR65(unittest.TestCase):
    """#811 AR-65: of the tests the verify parity oracle selected, 16 passed against a binary
    that always exits 0 AND against one that always exits 2, so they were no parity evidence.
    They are named in `BINARY_INDEPENDENT` with a reason and not run there; every test the
    oracle does run must fail against at least one of those stubs."""

    @staticmethod
    def _load(path):
        spec = importlib.util.spec_from_file_location(path.stem, path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        return mod

    def test_no_test_the_verify_oracle_runs_passes_against_a_binary_that_does_nothing(self):
        helper = self._load(ROOT / "scripts" / "_rust_oracle.py")
        oracle = self._load(ROOT / "scripts" / "rust_verify_oracle.py")
        self.addCleanup(setattr, subprocess, "Popen", subprocess.Popen)
        self.addCleanup(setattr, subprocess, "run", subprocess.run)
        cwd = os.getcwd()
        self.addCleanup(os.chdir, cwd)
        survivors = helper.stub_survivors(oracle._build_suite, argparse.Namespace(pattern=None))
        self.assertEqual(survivors, [], "tag each with its reason in BINARY_INDEPENDENT, or make it reach the engine")

    def test_every_binary_independent_test_is_named_with_a_reason_and_still_exists(self):
        oracle = self._load(ROOT / "scripts" / "rust_verify_oracle.py")
        sources = (ROOT / "tests" / "test_verify.py").read_text(encoding="utf-8") + \
            (ROOT / "tests" / "test_vfbench.py").read_text(encoding="utf-8")
        self.assertTrue(oracle.BINARY_INDEPENDENT)
        for qual, why in oracle.BINARY_INDEPENDENT.items():
            with self.subTest(test=qual):
                cls, meth = qual.split(".")
                self.assertIn(f"class {cls}(", sources)
                self.assertIn(f"def {meth}(self", sources)
                self.assertGreater(len(why.split()), 5)

    def test_the_one_sided_checks_run_and_are_named_apart_from_the_tests_left_out(self):
        """#811 AR-65 follow-up: two one-way checks (a note must be ABSENT) start the engine
        once each, and fail when it prints that note, yet they were left out as if they never
        reached it. They run again, named in `ONE_SIDED`; only tests that never start the
        engine stay in `BINARY_INDEPENDENT`."""
        helper = self._load(ROOT / "scripts" / "_rust_oracle.py")
        oracle = self._load(ROOT / "scripts" / "rust_verify_oracle.py")
        self.addCleanup(setattr, subprocess, "Popen", subprocess.Popen)
        self.addCleanup(setattr, subprocess, "run", subprocess.run)
        suite = unittest.TestSuite()
        with contextlib.redirect_stdout(io.StringIO()):
            oracle._build_suite(Path("open-fleet"), suite, argparse.Namespace(pattern=None))
        built = {".".join(t.id().split(".")[-2:]) for t in suite}
        for qual in ("SuffixedAndLowerCaseCriterionIds.test_a_lower_case_slug_in_prose_is_not_a_criterion",
                     "SuffixedAndLowerCaseCriterionIds.test_a_sentence_ending_after_an_id_is_not_a_suffix"):
            with self.subTest(test=qual):
                self.assertIn(qual, built)
                self.assertIn(qual, oracle.ONE_SIDED)
        self.assertLessEqual(set(oracle.ONE_SIDED), built)
        self.assertEqual(set(oracle.BINARY_INDEPENDENT) & built, set())
        self.assertEqual(set(oracle.BINARY_INDEPENDENT) & set(oracle.ONE_SIDED), set())
        self.assertEqual(helper.declared_one_sided(suite), oracle.ONE_SIDED)
        for qual, why in oracle.ONE_SIDED.items():
            with self.subTest(test=qual):
                self.assertGreater(len(why.split()), 5)
        self.assertLessEqual(helper.MIN_SELECTED["rust_verify_oracle"], len(built))


class TheActionManifestStaysValidYamlAR55(unittest.TestCase):
    """#811 AR-55 follow-up: a description gained `yet: build`, a colon and a space inside a
    plain (unquoted) YAML scalar, and the runner refused to load the Action at all. CI has no
    YAML parser (the suite is stdlib-only), so this pins the one rule that broke the manifest:
    a single-line `key: value` whose value is a plain scalar holds no `: ` and does not end in
    `:`. Lines inside block scalars (`run: |` bodies) are text, not entries, and are left out."""

    ENTRY = re.compile(r"^( *)(- +)?([A-Za-z0-9_.\-]+|\"[^\"]*\"|'[^']*'):(?: +(.*))?$")

    def _bad_lines(self, text):
        bad, block = [], None
        for n, line in enumerate(text.splitlines(), 1):
            indent = len(line) - len(line.lstrip(" "))
            if block is not None:
                if not line.strip() or indent > block:
                    continue  # a line of a block scalar
                block = None
            m = self.ENTRY.match(line)
            if not m:
                continue
            value = re.sub(r"(^| )#.*$", "", m.group(4) or "").rstrip()
            if re.fullmatch(r"[|>][-+0-9]*", value):
                block = len(m.group(1)) + len(m.group(2) or "")
                continue
            if not value or value[0] in "'\"|>[{&*!%":
                continue
            if ": " in value or value.endswith(":"):
                bad.append(f"{n}: {line.strip()[:80]}")
        return bad

    def test_no_plain_scalar_in_an_action_or_workflow_holds_a_mapping_colon(self):
        files = sorted((ROOT / ".github" / "actions").glob("*/action.yml"))
        files += sorted((ROOT / ".github" / "workflows").glob("*.yml"))
        self.assertTrue(any(f.parent.parent.name == "actions" for f in files))
        for path in files:
            with self.subTest(path=str(path.relative_to(ROOT))):
                self.assertEqual(self._bad_lines(path.read_text(encoding="utf-8")), [])

    def test_the_rule_catches_the_line_that_broke_the_manifest(self):
        text = (
            "inputs:\n"
            "  auto-nc:\n"
            "    description: Needs an engine (not released yet: build from source)\n"
            "runs:\n"
            "  steps:\n"
            "    - run: |\n"
            "        echo \"a: b\"\n"
            "      shell: bash\n"
        )
        self.assertEqual(self._bad_lines(text), ["3: description: Needs an engine (not released yet: build from source)"])


class TheReleasedEngineLacksTheNewFlagsAR55(unittest.TestCase):
    """AR-55 (#811): `floor --sarif`, `ci-check --sarif-out`, `verify --auto-nc --test-cmd` and
    `init --floor-only` exist only in source builds newer than the one release, 1.1.1, which
    rejects them ("unexpected argument", exit 2), and the Action downloads 1.1.1 by default."""

    ACTION = ROOT / ".github" / "actions" / "open-fleet-verify" / "action.yml"

    def _run_action(self, help_text, **inputs):
        script = self.ACTION.read_text(encoding="utf-8").split("run: |\n", 1)[1]
        script = "\n".join(ln[8:] if ln.startswith("        ") else ln for ln in script.splitlines())
        with tempfile.TemporaryDirectory() as tmp:
            calls = Path(tmp) / "calls"
            fake = Path(tmp) / "open-fleet"
            fake.write_text("#!/bin/sh\n"
                            f"echo \"$*\" >> '{calls}'\n"
                            "if [ \"$2\" = --help ]; then cat <<'EOF'\n" + help_text + "\nEOF\nfi\nexit 0\n",
                            encoding="utf-8")
            fake.chmod(0o755)
            env = {"PATH": os.environ.get("PATH", ""), "HOME": tmp, "OPEN_FLEET_BIN": str(fake),
                   "OF_ACTION_PATH": str(self.ACTION.parent), "OF_ROOT_INPUT": "", "OF_REPO": ".",
                   "OF_BASE_REF": "origin/main", "OF_SARIF_FILE": "", "OF_TEST_CMD": "", "OF_AUTO_NC": "false",
                   "OF_AUTO_DOWNLOAD": "false", "OF_ENGINE_VERSION": "1.1.1", "OF_MANIFEST": "",
                   "OF_CONTRACT_SOURCE": "", "OF_CONTRACT_DIGEST": "", "OF_NC_COMMAND": "", "OF_UNIT_CLASS": "",
                   "OF_LIGHTING": "", "OF_LANE": "", "OF_PROVENANCE": "", "OF_GITHUB_REPO": "",
                   "OF_RUN_FLOOR_GUARD": "true", "OF_RUN_DIFF_SCOPE": "true", "OF_STRICT_SCOPE": "false",
                   "OF_FAIL_ON_RISK_LENSES": "false", "OF_EXECUTE_NC": "false", "OF_ALLOW_STATIC_NC": "false",
                   "OF_NO_GH": "false", **inputs}
            proc = subprocess.run(["bash", "-c", script], env=env, cwd=tmp, capture_output=True, text=True,
                                  timeout=60)
            ran = calls.read_text(encoding="utf-8").splitlines() if calls.exists() else []
            return proc, ran

    def test_the_action_asks_the_engine_before_it_passes_a_flag_it_may_not_have(self):
        old_help = "Usage: open-fleet ci-check [OPTIONS]\n      --base <BASE>\n      --skip-floor"
        for inputs, name in (({"OF_SARIF_FILE": "x.sarif"}, "sarif-file"), ({"OF_AUTO_NC": "true"}, "auto-nc"),
                             ({"OF_TEST_CMD": "pytest -q"}, "test-cmd")):
            with self.subTest(input=name):
                proc, ran = self._run_action(old_help, **inputs)
                self.assertEqual(proc.returncode, 2, proc.stdout + proc.stderr)
                self.assertIn(f"::error::open-fleet-verify: input(s) {name} need an open-fleet engine newer",
                              proc.stdout)
                self.assertEqual(ran, ["ci-check --help"], "the gate ran on an engine that lacks the flag")
        new_help = old_help + "\n      --sarif-out <SARIF_OUT>\n      --auto-nc\n      --test-cmd <TEST_CMD>"
        proc, ran = self._run_action(new_help, OF_SARIF_FILE="x.sarif", OF_AUTO_NC="true", OF_TEST_CMD="pytest -q")
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertEqual(ran[0], "ci-check --help")
        self.assertIn("--sarif-out x.sarif", ran[1])
        proc, ran = self._run_action(old_help)  # none of the three: no probe, the gate runs
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertEqual(len(ran), 1)
        self.assertTrue(ran[0].startswith("ci-check --base origin/main"), ran)

    def test_the_docs_say_the_new_flags_need_an_engine_newer_than_the_release(self):
        released = (ROOT / "ENGINE_VERSION").read_text(encoding="utf-8").strip()
        note = f"need an engine newer than {released}"
        lines = [ln for ln in (ROOT / "docs" / "cli-and-mcp.md").read_text(encoding="utf-8").splitlines()
                 if any(flag in ln for flag in ("--sarif", "--auto-nc", "--floor-only"))
                 and not ln.startswith("    ")]  # the YAML example's own lines
        self.assertTrue(lines)
        for line in lines:
            with self.subTest(line=line[:60]):
                # Holds while ENGINE_VERSION names the release that lacks them (1.1.1); the release
                # that ships them bumps ENGINE_VERSION, and these notes go with it.
                if released == "1.1.1":
                    self.assertIn(note, line)
        text = self.ACTION.read_text(encoding="utf-8")
        for name in ("sarif-file", "auto-nc", "test-cmd"):
            described = text.split(f"  {name}:", 1)[1].split("required:", 1)[0]
            if released == "1.1.1":
                self.assertIn("needs an engine newer than 1.1.1", described.lower(), name)


class TheNpmWrapperIsNamedHonestlyAR58(unittest.TestCase):
    """AR-58: the docs name only the npm package this repo owns, and say it is not on npm yet."""

    def test_no_doc_tells_a_reader_to_run_an_unscoped_npx_open_fleet(self):
        docs = [ROOT / "README.md", ROOT / "CLI-CONTRACT.md", *sorted((ROOT / "docs").glob("*.md"))]
        for doc in docs:
            with self.subTest(doc=doc.name):
                # The unscoped name is not this project's; anyone may register it.
                self.assertNotIn("npx open-fleet", doc.read_text(encoding="utf-8"))

    def test_the_engine_doc_names_the_wrapper_package_and_says_it_is_not_published(self):
        pkg = json.loads((ROOT / "cli" / "package.json").read_text(encoding="utf-8"))["name"]
        self.assertEqual(pkg, "@open-fleet/cli")
        lines = (ROOT / "docs" / "ENGINE.md").read_text(encoding="utf-8").splitlines()
        layout = [ln for ln in lines if ln.startswith("cli/ ")]
        self.assertEqual(len(layout), 1)
        self.assertIn(f"npx {pkg}", layout[0])
        npm = [ln for ln in lines if ln.startswith("- **npm (`cli/`):**")]
        self.assertEqual(len(npm), 1)
        # Remove with the doc note once the release workflow has published the package.
        self.assertIn("not published to npm yet", npm[0])


if __name__ == "__main__":
    unittest.main()


class TheChecksumClaimIsHonestAR59(unittest.TestCase):
    """#811 AR-59: the installers compare a download with the `.sha256` of the same release,
    which catches corruption but not a substituted release. The docs say so, and the release
    workflow never overwrites a published asset."""

    def test_the_docs_say_what_the_engine_checksum_proves_and_does_not(self):
        readme = (ROOT / "README.md").read_text(encoding="utf-8")
        self.assertFalse("SHA-256-verified static binary" in readme, "README oversells the checksum")
        self.assertIn("not a substituted release", readme)
        install = (ROOT / "docs" / "install.md").read_text(encoding="utf-8")
        self.assertIn("What the engine download's checksum proves", install)
        self.assertIn("It does not prove who built the binary", install)
        threat = (ROOT / "runtime" / "threat-model.md").read_text(encoding="utf-8")
        self.assertIn("catches\ncorruption, not a substituted release", threat)

    def test_the_release_workflow_never_overwrites_an_asset(self):
        wf = (ROOT / ".github" / "workflows" / "release-engine.yml").read_text(encoding="utf-8")
        code = [ln for ln in wf.splitlines() if not ln.lstrip().startswith("#")]
        self.assertEqual([ln for ln in code if "--clobber" in ln], [])
        self.assertIn('gh release upload "$TAG_NAME" dist/*', wf)


class TheDownloadChecksumIsEnforcedAR66(unittest.TestCase):
    """#811 AR-66: run the installers' download branch for real, offline. A `curl` shim on PATH
    (the shell installers) and an injected `https.get` (the npm wrapper) serve the release assets
    from a local directory and record each URL; nothing reaches the network. A correct digest
    installs; a tampered binary or an empty `.sha256` is refused and installs nothing. Each
    refusal fails if the installer's comparison is replaced by `true`."""

    CURL_SHIM = (
        "#!/bin/sh\n"
        "# Offline stand-in for curl: serves release assets from $FAKE_RELEASE_DIR.\n"
        "out=''; url=''\n"
        "while [ $# -gt 0 ]; do\n"
        "  case \"$1\" in\n"
        "    -o) out=\"$2\"; shift 2 ;;\n"
        "    --proto|--retry|--connect-timeout) shift 2 ;;\n"
        "    -*) shift ;;\n"
        "    *) url=\"$1\"; shift ;;\n"
        "  esac\n"
        "done\n"
        "printf '%s\\n' \"$url\" >> \"$FAKE_FETCH_LOG\"\n"
        "src=\"$FAKE_RELEASE_DIR/${url##*/}\"\n"
        "[ -f \"$src\" ] || exit 22\n"
        "cp \"$src\" \"$out\"\n"
    )
    HTTPS_SHIM = (
        "// Offline stand-in for https.get: serves release assets from FAKE_RELEASE_DIR.\n"
        "const fs = require('fs'); const https = require('https'); const path = require('path');\n"
        "const { EventEmitter } = require('events'); const { Readable } = require('stream');\n"
        "https.get = function (url, opts, cb) {\n"
        "  const u = new URL(String(url));\n"
        "  fs.appendFileSync(process.env.FAKE_FETCH_LOG, u.toString() + '\\n');\n"
        "  const file = path.join(process.env.FAKE_RELEASE_DIR, path.basename(u.pathname));\n"
        "  const req = new EventEmitter();\n"
        "  process.nextTick(() => {\n"
        "    const found = fs.existsSync(file);\n"
        "    const res = Readable.from(found ? [fs.readFileSync(file)] : []);\n"
        "    res.statusCode = found ? 200 : 404; res.headers = {};\n"
        "    cb(res);\n"
        "  });\n"
        "  return req;\n"
        "};\n"
    )
    ENGINE = b"#!/bin/sh\necho fake-engine-ran \"$@\"\n"

    def setUp(self):
        td = tempfile.TemporaryDirectory(prefix="of-ar66-")
        self.addCleanup(td.cleanup)
        self.tmp = Path(td.name)
        self.version = (ROOT / "ENGINE_VERSION").read_text(encoding="utf-8").strip()
        machine = os.uname().machine
        self.arch = "arm64" if machine in ("arm64", "aarch64") else "x64"
        self.asset = f"open-fleet-{'darwin' if os.uname().sysname == 'Darwin' else 'linux'}-{self.arch}"
        shims = self.tmp / "shims"
        shims.mkdir()
        (shims / "curl").write_text(self.CURL_SHIM, encoding="utf-8")
        (shims / "curl").chmod(0o755)
        (self.tmp / "https-shim.js").write_text(self.HTTPS_SHIM, encoding="utf-8")
        self.log = self.tmp / "fetched.log"
        self.env = {
            "PATH": f"{shims}{os.pathsep}/usr/bin{os.pathsep}/bin",
            "HOME": str(self.tmp / "home"),
            "TMPDIR": str(self.tmp),
            "FAKE_FETCH_LOG": str(self.log),
        }

    def release(self, label, binary, digest_text):
        rel = self.tmp / f"release-{label}"
        rel.mkdir()
        (rel / self.asset).write_bytes(binary)
        (rel / f"{self.asset}.sha256").write_text(digest_text, encoding="utf-8")
        return rel

    def cases(self):
        good = hashlib.sha256(self.ENGINE).hexdigest()
        return {
            "correct": (self.ENGINE, f"{good}  {self.asset}\n"),
            "tampered": (self.ENGINE + b"# swapped\n", f"{good}  {self.asset}\n"),
            "empty-sha256": (self.ENGINE, ""),
        }

    def run_tool(self, argv, release, **extra):
        env = {**self.env, "FAKE_RELEASE_DIR": str(release), **extra}
        return subprocess.run(argv, env=env, capture_output=True, text=True, timeout=300)

    def test_install_engine_sh_installs_only_a_binary_that_matches_its_digest(self):
        for label, (binary, digest) in self.cases().items():
            with self.subTest(case=label):
                dest = self.tmp / f"bin-{label}"
                r = self.run_tool(["sh", str(ROOT / "scripts" / "install-engine.sh")],
                                  self.release(f"inst-{label}", binary, digest),
                                  OPEN_FLEET_INSTALL_DIR=str(dest))
                installed = dest / "open-fleet"
                if label == "correct":
                    self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                    self.assertEqual(installed.read_bytes(), self.ENGINE)
                    self.assertIn("sha256 verified", r.stdout)
                else:
                    self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
                    self.assertEqual(r.returncode, 3, "a checksum mismatch exits 3 (header of install-engine.sh)")
                    self.assertIn("checksum mismatch", r.stderr)
                    self.assertFalse(installed.exists(), "a refused download was installed")
                    self.assertEqual(sorted(p.name for p in dest.iterdir()) if dest.exists() else [], [])
        urls = self.log.read_text(encoding="utf-8").split()
        base = f"https://github.com/ravidsrk/open-fleet/releases/download/engine-v{self.version}/{self.asset}"
        self.assertEqual(set(urls), {base, f"{base}.sha256"})

    def test_the_posix_launcher_runs_only_a_binary_that_matches_its_digest(self):
        checkout = self.tmp / "checkout"
        (checkout / "scripts").mkdir(parents=True)
        shutil.copy2(ROOT / "scripts" / "open-fleet", checkout / "scripts" / "open-fleet")
        shutil.copy2(ROOT / "ENGINE_VERSION", checkout / "ENGINE_VERSION")
        for label, (binary, digest) in self.cases().items():
            with self.subTest(case=label):
                cache = self.tmp / f"cache-{label}"
                r = self.run_tool(["sh", str(checkout / "scripts" / "open-fleet"), "doctor"],
                                  self.release(f"launch-{label}", binary, digest),
                                  OPEN_FLEET_CACHE_DIR=str(cache))
                cached = cache / self.version / "open-fleet"
                if label == "correct":
                    self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                    self.assertEqual(r.stdout.strip(), "fake-engine-ran doctor")
                    self.assertEqual(cached.read_bytes(), self.ENGINE)
                else:
                    self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
                    self.assertIn("SHA-256 verification failed", r.stderr)
                    self.assertNotIn("fake-engine-ran", r.stdout)
                    self.assertFalse(cached.exists(), "a refused download was cached")

    def test_the_npm_wrapper_runs_only_a_binary_that_matches_its_digest(self):
        node = shutil.which("node")
        pkg = self.tmp / "pkg" / "cli"
        (pkg / "bin").mkdir(parents=True)
        shutil.copy2(ROOT / "cli" / "bin" / "open-fleet.js", pkg / "bin" / "open-fleet.js")
        shutil.copy2(ROOT / "cli" / "package.json", pkg / "package.json")
        for label, (binary, digest) in (self.cases().items() if node else ()):
            with self.subTest(case=label):
                cache = self.tmp / f"npm-cache-{label}"
                r = self.run_tool([node, "-r", str(self.tmp / "https-shim.js"),
                                   str(pkg / "bin" / "open-fleet.js"), "doctor"],
                                  self.release(f"npm-{label}", binary, digest),
                                  OPEN_FLEET_CACHE_DIR=str(cache))
                cached = cache / self.version / "open-fleet"
                if label == "correct":
                    self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                    self.assertEqual(r.stdout.strip(), "fake-engine-ran doctor")
                    self.assertEqual(cached.read_bytes(), self.ENGINE)
                else:
                    self.assertEqual(r.returncode, 2, r.stdout + r.stderr)
                    self.assertIn("SHA-256 verification failed", r.stderr)
                    self.assertNotIn("fake-engine-ran", r.stdout)
                    self.assertFalse(cached.exists(), "a refused download was cached")
        # Without Node.js on the host only the next-strongest fact holds: the comparison itself.
        js = (ROOT / "cli" / "bin" / "open-fleet.js").read_text(encoding="utf-8")
        self.assertTrue("if (!expected || expected !== actual) {" in js, "the digest comparison is gone")

    def test_the_npm_wrapper_does_not_turn_a_killed_engine_into_a_verdict(self):
        """AR-91 (#811): an engine that a signal ended exited 1 through the wrapper, a failed check."""
        node = shutil.which("node")
        pkg = self.tmp / "pkg-signal" / "cli"
        (pkg / "bin").mkdir(parents=True)
        for rel in ("bin/open-fleet.js", "package.json"):
            shutil.copy2(ROOT / "cli" / rel, pkg / rel)
        for script, want in ((("exit 1", 1), ("exit 2", 2), ("kill -9 $$", 2), ("kill -15 $$", 2)) if node else ()):
            with self.subTest(engine=script):
                binary, label = f"#!/bin/sh\n{script}\n".encode(), re.sub(r"\W+", "-", script)
                r = self.run_tool([node, "-r", str(self.tmp / "https-shim.js"),
                                   str(pkg / "bin" / "open-fleet.js"), "doctor"],
                                  self.release(f"npm-{label}", binary,
                                               f"{hashlib.sha256(binary).hexdigest()}  {self.asset}\n"),
                                  OPEN_FLEET_CACHE_DIR=str(self.tmp / f"npm-cache-{label}"))
                self.assertEqual(r.returncode, want, r.stdout + r.stderr)
                self.assertEqual("before it finished" in r.stderr, "kill" in script, r.stderr)
        # Without Node.js on the host only the next-strongest fact holds: no default to 1.
        self.assertNotIn("? 1", (ROOT / "cli" / "bin" / "open-fleet.js").read_text(encoding="utf-8"))

    def test_every_download_is_https_only_and_bounded(self):
        """AR-97 (#811): a stalled release host held the launcher, the wrapper and the CI step for good."""
        for rel in ("scripts/open-fleet", "scripts/install-engine.sh",
                    ".github/actions/open-fleet-verify/action.yml"):
            lines = [ln.strip() for ln in (ROOT / rel).read_text(encoding="utf-8").splitlines()]
            curls = [ln for ln in lines if ln.startswith("curl -")]
            wgets = [ln for ln in lines if ln.startswith("wget -")]
            self.assertTrue(curls, rel)
            for ln in curls:
                for flag in ("--proto '=https'", "--tlsv1.2", "--connect-timeout 15", "--max-time 300",
                             "--retry 3", "--retry-max-time 300"):
                    self.assertIn(flag, ln, rel)
            for ln in wgets:
                self.assertRegex(ln, r"(--timeout=|-T )30\b", rel)

    # What a host does that never answers, answers for ever, or trickles. Each long timer of the
    # wrapper runs out at once here, and `timeout` is the event Node raises for the option.
    BAD_HOST_SHIM = (
        "const https = require('https'); const { EventEmitter } = require('events');\n"
        "const { Readable } = require('stream'); const later = global.setTimeout;\n"
        "global.setTimeout = (f, ms, ...a) => later(f, ms >= 60000 ? 300 : ms, ...a);\n"
        "https.get = function (url, opts, cb) {\n"
        "  const req = new EventEmitter(); let res; const block = Buffer.alloc(8 << 20);\n"
        "  req.destroy = () => { if (res) res.destroy(); };\n"
        "  if (process.env.BAD_HOST === 'silent') {\n"
        "    if (opts.timeout > 0) later(() => req.emit('timeout'), 10);\n"
        "    later(() => process.exit(77), 5000);\n"
        "    return req;\n"
        "  }\n"
        "  let sent = 0;\n"
        "  res = process.env.BAD_HOST === 'endless'\n"
        "    ? new Readable({ read() { this.push(sent++ < 40 ? block : null); } })\n"
        "    : new Readable({ read() { later(() => this.push(sent++ < 200 ? 'x' : null), 25); } });\n"
        "  res.statusCode = 200; res.headers = {}; process.nextTick(() => cb(res));\n"
        "  return req;\n"
        "};\n"
    )

    def test_the_npm_wrapper_gives_up_on_a_host_that_stalls_or_never_ends(self):
        node = shutil.which("node")
        pkg = self.tmp / "pkg-bounds" / "cli"
        (pkg / "bin").mkdir(parents=True)
        for rel in ("bin/open-fleet.js", "package.json"):
            shutil.copy2(ROOT / "cli" / rel, pkg / rel)
        (self.tmp / "bad-host.js").write_text(self.BAD_HOST_SHIM, encoding="utf-8")
        cases = {"silent": "nothing received for 30 s", "endless": "more than 268435456 bytes",
                 "trickle": "no complete answer within 300 s"}
        for host, why in (cases.items() if node else ()):
            with self.subTest(host=host):
                r = self.run_tool([node, "-r", str(self.tmp / "bad-host.js"),
                                   str(pkg / "bin" / "open-fleet.js"), "doctor"], self.tmp,
                                  BAD_HOST=host, OPEN_FLEET_CACHE_DIR=str(self.tmp / f"cache-{host}"))
                self.assertEqual(r.returncode, 2, r.stdout + r.stderr)
                self.assertIn(why, r.stderr)
        # Without Node.js on the host only the next-strongest fact holds: the three limits.
        js = (ROOT / "cli" / "bin" / "open-fleet.js").read_text(encoding="utf-8")
        for limit in ("timeout: IDLE_TIMEOUT_MS", "size > MAX_DOWNLOAD_BYTES", "DOWNLOAD_TIMEOUT_MS\n    );"):
            self.assertIn(limit, js)

    ACTION_TOOLS = ("bash", "sh", "uname", "mktemp", "chmod", "mv", "grep", "tr", "sed", "cat", "dirname",
                    "pwd", "cp", "rm", "env", "awk", "printf", "true", "false", "ls")

    def _action_path(self, name, *checksum_tools):
        """A PATH of the step script's tools plus the given checksum tools, and the curl shim."""
        d = self.tmp / f"path-{name}"
        d.mkdir()
        for tool in self.ACTION_TOOLS + checksum_tools:
            found = shutil.which(tool, path=f"/usr/bin{os.pathsep}/bin")
            if found:
                (d / tool).symlink_to(found)
        (d / "curl").symlink_to(self.tmp / "shims" / "curl")
        return str(d)

    def _run_action_download(self, label, binary, digest, path):
        action = ROOT / ".github" / "actions" / "open-fleet-verify" / "action.yml"
        script = action.read_text(encoding="utf-8").split("run: |\n", 1)[1]
        script = "\n".join(ln[8:] if ln.startswith("        ") else ln for ln in script.splitlines())
        inputs = {"OF_ACTION_PATH": str(action.parent), "OF_ROOT_INPUT": "", "OF_REPO": ".",
                  "OF_BASE_REF": "origin/main", "OF_SARIF_FILE": "", "OF_TEST_CMD": "", "OF_AUTO_NC": "false",
                  "OF_AUTO_DOWNLOAD": "true", "OF_ENGINE_VERSION": self.version, "OF_MANIFEST": "",
                  "OF_CONTRACT_SOURCE": "", "OF_CONTRACT_DIGEST": "", "OF_NC_COMMAND": "", "OF_UNIT_CLASS": "",
                  "OF_LIGHTING": "", "OF_LANE": "", "OF_PROVENANCE": "", "OF_GITHUB_REPO": "",
                  "OF_RUN_FLOOR_GUARD": "true", "OF_RUN_DIFF_SCOPE": "true", "OF_STRICT_SCOPE": "false",
                  "OF_FAIL_ON_RISK_LENSES": "false", "OF_EXECUTE_NC": "false", "OF_ALLOW_STATIC_NC": "false",
                  "OF_NO_GH": "false"}
        self.assertIsNone(shutil.which("open-fleet", path=path),
                          "an open-fleet on PATH would be used instead of the download")
        runner_temp = self.tmp / f"runner-temp-{label}"
        runner_temp.mkdir()
        # GitHub's runners start a `shell: bash` step as `bash --noprofile --norc -eo pipefail`.
        return self.run_tool(["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", script],
                             self.release(f"action-{label}", binary, digest),
                             PATH=path, RUNNER_TEMP=str(runner_temp), **inputs)

    def assert_action_refused(self, r):
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertNotIn("fake-engine-ran", r.stdout, "a refused download was executed")
        self.assertEqual(r.returncode, 2, r.stdout + r.stderr)
        self.assertIn("::error::open-fleet-verify: SHA-256 verification failed", r.stdout)

    def test_the_action_runs_only_a_binary_that_matches_its_digest(self):
        """#811 AR-133: the Action's auto-download is the unattended fourth install path, and no
        test ran its digest check. It compares the downloaded file's SHA-256 with the first field
        of the `.sha256`, as the three installers do, so a line that names another file, or a
        digest of another kind, cannot vouch for the asset."""
        path = self.env["PATH"]
        for label, (binary, digest) in self.cases().items():
            with self.subTest(case=label):
                r = self._run_action_download(label, binary, digest, path)
                if label == "correct":
                    self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                    self.assertIn("fake-engine-ran ci-check --base origin/main", r.stdout)
                else:
                    self.assert_action_refused(r)
        tampered = self.ENGINE + b"# swapped\n"
        other = self.tmp / "some-other-file"
        other.write_bytes(b"unrelated\n")
        with self.subTest(case="a valid line that names another existing file"):
            r = self._run_action_download("names-another-file", tampered,
                                          f"{hashlib.sha256(other.read_bytes()).hexdigest()}  {other}\n", path)
            self.assert_action_refused(r)
        shasum_only = self._action_path("shasum-only", "shasum")
        with self.subTest(case="a SHA-1 digest of the tampered binary, under shasum"):
            r = self._run_action_download("sha1-shasum", tampered,
                                          f"{hashlib.sha1(tampered).hexdigest()}  {self.asset}\n", shasum_only)
            if shutil.which("shasum", path=shasum_only):
                self.assert_action_refused(r)
            else:  # no shasum on this host: the step has no checksum tool and must not run anything
                self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
                self.assertNotIn("fake-engine-ran", r.stdout)
        with self.subTest(case="a correct download, under shasum"):
            r = self._run_action_download("correct-shasum", self.ENGINE,
                                          f"{hashlib.sha256(self.ENGINE).hexdigest()}  {self.asset}\n",
                                          shasum_only)
            if shutil.which("shasum", path=shasum_only):
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                self.assertIn("fake-engine-ran ci-check --base origin/main", r.stdout)
            else:
                self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
                self.assertNotIn("fake-engine-ran", r.stdout)


class TheOracleHarnessHasAFloorAndShowsSkipsAR68(unittest.TestCase):
    """#811 AR-68: `run_oracle` failed only on a failing test or an empty selection, so a
    selection that shrank or tests that skipped left an oracle green with fewer checks. It now
    prints `skipped=N` and fails on a skip the oracle did not declare, fails below the committed
    minimum selection, and `--self-check` lists the tests that pass with a do-nothing engine."""

    class Synthetic(unittest.TestCase):
        binary = None

        def test_runs_the_engine(self):
            r = subprocess.run([str(self.binary)], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0)

        def test_never_runs_the_engine(self):
            self.assertTrue(True)

    class Skipped(unittest.TestCase):
        """Reports itself skipped, as a test whose host lacks a tool does."""

        def runTest(self):
            pass

        def run(self, result=None):
            result.startTest(self)
            result.addSkip(self, "host lacks a tool")
            result.stopTest(self)

    @staticmethod
    def _load(path):
        spec = importlib.util.spec_from_file_location(path.stem, path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        return mod

    def setUp(self):
        self.helper = self._load(ROOT / "scripts" / "_rust_oracle.py")
        td = tempfile.TemporaryDirectory(prefix="of-ar68-")
        self.addCleanup(td.cleanup)
        self.stub = Path(td.name) / "open-fleet"
        self.stub.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        self.stub.chmod(0o755)

    def build(self, *names):
        def _build(binary, suite, args):
            self.Synthetic.binary = binary
            for n in names:
                suite.addTest(self.Skipped() if n == "skipped" else self.Synthetic(n))
            return len(names)
        return _build

    def run_oracle(self, build, argv, **kw):
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(buf):
            rc = self.helper.run_oracle("ar68_oracle", "desc", build, argv, **kw)
        return rc, buf.getvalue()

    def test_an_undeclared_skip_fails_and_is_counted(self):
        rc, out = self.run_oracle(self.build("test_runs_the_engine", "skipped"), ["--bin", str(self.stub)])
        self.assertEqual(rc, 1, out)
        self.assertIn("unexpected skip: Skipped.runTest", out)
        self.assertIn("skipped=1", out.splitlines()[-1])
        rc, out = self.run_oracle(self.build("test_runs_the_engine", "skipped"), ["--bin", str(self.stub)],
                                  expected_skips={"Skipped.runTest"})
        self.assertEqual(rc, 0, out)

    def test_a_selection_below_the_committed_minimum_fails(self):
        build = self.build("test_runs_the_engine")
        with mock.patch.dict(self.helper.MIN_SELECTED, {"ar68_oracle": 2}):
            rc, out = self.run_oracle(build, ["--bin", str(self.stub)])
            self.assertEqual(rc, 1, out)
            self.assertIn("below the committed minimum 2", out)
            rc, out = self.run_oracle(build, ["--bin", str(self.stub), "-k", "runs_the"])
            self.assertEqual(rc, 0, out)
        with mock.patch.dict(self.helper.MIN_SELECTED, {"ar68_oracle": 1}):
            self.assertEqual(self.run_oracle(build, ["--bin", str(self.stub)])[0], 0)

    def test_self_check_lists_a_test_that_never_reaches_the_engine(self):
        rc, out = self.run_oracle(self.build("test_runs_the_engine", "test_never_runs_the_engine"),
                                  ["--self-check"])
        self.assertEqual(rc, 1, out)
        self.assertIn("binary-independent: Synthetic.test_never_runs_the_engine", out)
        self.assertNotIn("binary-independent: Synthetic.test_runs_the_engine", out)
        rc, out = self.run_oracle(self.build("test_runs_the_engine"), ["--self-check"])
        self.assertEqual(rc, 0, out)

    def test_every_oracle_has_a_committed_minimum(self):
        names = set()
        for path in sorted((ROOT / "scripts").glob("rust_*_oracle.py")):
            names.add(path.stem)
        names |= {f"rust_deny_hook_oracle:{s}" for s in ("conformance", "deny_hook", "multi", "trajectory")}
        self.assertEqual(set(self.helper.MIN_SELECTED), names)
        for key, floor in self.helper.MIN_SELECTED.items():
            self.assertTrue(isinstance(floor, int) and floor > 0, key)

    def test_a_self_check_that_built_no_test_fails(self):
        """#811 AR-68 follow-up: a build that returned nothing, or an empty suite, left
        `--self-check` printing "0 selected tests pass" and exiting 0, having examined nothing."""
        rc, out = self.run_oracle(lambda binary, suite, args: None, ["--self-check"])
        self.assertEqual(rc, 2, out)
        self.assertIn("built no test against a stub engine", out)
        rc, out = self.run_oracle(self.build(), ["--self-check"])
        self.assertEqual(rc, 2, out)
        self.assertIn("built no test against a stub engine", out)
        with self.assertRaises(self.helper.SelfCheckBuiltNothing):
            self.helper.stub_survivors(lambda binary, suite, args: None, argparse.Namespace(pattern=None))

    def test_the_floor_oracle_builds_its_selection_against_a_stub_under_self_check(self):
        """#811 AR-68 follow-up: the floor oracle's build answered a failed `floor --help` probe
        with None, which every stub engine fails, so its self-check examined 0 of its tests."""
        oracle = self._load(ROOT / "scripts" / "rust_floor_oracle.py")
        self.addCleanup(setattr, subprocess, "Popen", subprocess.Popen)
        self.addCleanup(setattr, subprocess, "run", subprocess.run)
        suite = unittest.TestSuite()
        with contextlib.redirect_stderr(io.StringIO()):
            built = oracle._build(self.stub, suite, argparse.Namespace(pattern=None, self_check=True))
        self.assertIsNotNone(built)
        self.assertGreaterEqual(built, self.helper.MIN_SELECTED["rust_floor_oracle"])
        self.assertEqual(suite.countTestCases(), built)
        suite = unittest.TestSuite()
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertIsNone(oracle._build(self.stub, suite, argparse.Namespace(pattern=None, self_check=False)))
