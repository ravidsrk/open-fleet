#!/usr/bin/env python3
"""Contract tests for scripts/rust_floor_oracle.py.

The oracle is the floor guard's parity check: it reloads tests/test_floor_guard.py and points
the module's helpers at the native binary. A helper it leaves alone runs the reference engine
in-process, so every test through that helper passes whatever the native engine does (#811
AR-20: `run_main` stayed on the reference engine for 54 of the oracle's tests).
"""
import argparse
import importlib.util
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
ORACLE = ROOT / "scripts" / "rust_floor_oracle.py"


def _load_oracle():
    spec = importlib.util.spec_from_file_location("rust_floor_oracle_under_test", ORACLE)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class TestEveryHelperRunsTheBinary(unittest.TestCase):
    def setUp(self):
        self.oracle = _load_oracle()
        self.calls = []
        self.real_run = subprocess.run

    def _fake_run(self, cmd, *_a, **_kw):
        argv = [str(c) for c in cmd]
        self.calls.append(argv)
        out = "usage: open-fleet floor --base REF\n" if argv[-1] == "--help" else "floor-guard: clean\n"
        return subprocess.CompletedProcess(argv, 0, stdout=out, stderr="")

    def _loaded_module_globals(self, suite):
        for test in suite:
            return getattr(type(test), test._testMethodName).__globals__
        self.fail("the oracle loaded no tests")

    def test_run_guard_and_run_main_both_invoke_the_binary(self):
        binary = Path(tempfile.gettempdir()) / "stub-open-fleet"
        suite = unittest.TestSuite()
        with mock.patch.object(self.oracle, "subprocess", mock.Mock(run=self._fake_run)):
            selected = self.oracle._build(binary, suite, argparse.Namespace(pattern=None))
            self.assertGreater(selected, 0)
            helpers = self._loaded_module_globals(suite)
            self.calls.clear()
            guard = helpers["run_guard"]("/repo", "--base", "main")
            self.assertEqual(guard.returncode, 0)
            code, out, err = helpers["run_main"]("/repo", "--base", "main")
        self.assertEqual((code, out, err), (0, "floor-guard: clean\n", ""))
        expected = [str(binary), "floor", "--repo", "/repo", "--base", "main"]
        self.assertEqual(self.calls, [expected, expected],
                         "every floor helper must run the native binary, not the reference engine")
        self.assertIs(subprocess.run, self.real_run, "the test leaked a subprocess patch")

    def test_only_the_mock_inspecting_tests_are_skipped_by_name(self):
        for qual in ("TestDiffRenderingPinsP24.test_both_diffs_pin_the_rendering_keys_at_command_line_precedence",
                     "TestTextDiffP16.test_every_diff_the_guard_takes_passes_text",
                     "TestTheBaseIsResolvedByExactNameW307."
                     "test_waivers_and_the_diff_are_read_at_the_resolved_commit"):
            with self.subTest(test=qual):
                self.assertIn(qual, self.oracle.SKIP_METHODS)


if __name__ == "__main__":
    unittest.main(verbosity=2)
