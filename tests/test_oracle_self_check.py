#!/usr/bin/env python3
"""#811 AR-132: a number a parity oracle prints or commits counts only tests an engine's
behaviour can fail.

Each oracle (`scripts/rust_*_oracle.py`) names every selected test that passes against two
do-nothing engines (a stub that always exits 0 and one that always exits 2), in one of two
kinds: `BINARY_INDEPENDENT` (it never starts the engine; not run, not counted) or `ONE_SIDED`
(it starts the engine but is a one-way or harness check; run and counted). The self-check
re-derives both from the stubs, counting every engine start, and these tests hold each oracle
to exactly what it declares. They need no engine build: only the stubs run."""
import argparse
import contextlib
import importlib.util
import io
import os
import subprocess
import types
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def _load(path, name=None):
    spec = importlib.util.spec_from_file_location(name or path.stem, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class _OracleRow:
    """One oracle per class, so the sharder can spread them. For each oracle: the tests it runs
    that pass under both stubs are exactly its `ONE_SIDED` ids, each of them starts the engine,
    and each `BINARY_INDEPENDENT` id never does. A test that passes against do-nothing engines
    and is in neither dict fails here."""

    oracle_name = None

    def setUp(self):
        self.addCleanup(setattr, subprocess, "Popen", subprocess.Popen)
        self.addCleanup(setattr, subprocess, "run", subprocess.run)
        cwd = os.getcwd()
        self.addCleanup(os.chdir, cwd)

    def test_what_passes_against_do_nothing_engines_is_named(self):
        oracle_name = self.oracle_name
        path = ROOT / "scripts" / f"rust_{oracle_name}_oracle.py"
        oracle = _load(path)
        helper = getattr(oracle, "_oracle", None) or getattr(oracle, "_O")
        captured = {}

        def capture(name, description, build_suite, argv=None, *, extra_args=None, **_kw):
            captured.update(build=build_suite, extra_args=extra_args)
            return 0

        real_run_oracle = helper.run_oracle
        helper.run_oracle = capture
        try:
            oracle.main([])
        finally:
            helper.run_oracle = real_run_oracle
        ap = argparse.ArgumentParser()
        ap.add_argument("-k", dest="pattern", default=None)
        ap.add_argument("--self-check", action="store_true")
        if captured["extra_args"] is not None:
            captured["extra_args"](ap)
        args = ap.parse_args(["--self-check"])

        report = helper.self_check(captured["build"], args)
        one_sided = getattr(oracle, "ONE_SIDED", {})
        independent = getattr(oracle, "BINARY_INDEPENDENT", {})
        self.assertEqual(report["problems"], [], "name each in BINARY_INDEPENDENT (never starts the "
                         "engine) or ONE_SIDED (starts it), with its reason; see --self-check")
        self.assertEqual(report["passing"], sorted(one_sided))
        self.assertEqual(set(report["one_sided"]), set(one_sided))
        self.assertEqual(set(report["binary_independent"]), set(independent))
        self.assertEqual(set(one_sided) & set(independent), set())
        for qual, why in {**one_sided, **independent}.items():
            with self.subTest(test=qual):
                self.assertGreater(len(why.split()), 5)
        key = f"rust_{oracle_name}_oracle"
        self.assertGreaterEqual(len(report["built"]), helper.MIN_SELECTED[key])


class ChainCheckOracle(_OracleRow, unittest.TestCase):
    oracle_name = "chain_check"


class DecisionsOracle(_OracleRow, unittest.TestCase):
    oracle_name = "decisions"


class DenyHookOracle(_OracleRow, unittest.TestCase):
    oracle_name = "deny_hook"


class DiffScopeOracle(_OracleRow, unittest.TestCase):
    oracle_name = "diff_scope"


class DispatchSignOracle(_OracleRow, unittest.TestCase):
    oracle_name = "dispatch_sign"


class EgressOracle(_OracleRow, unittest.TestCase):
    oracle_name = "egress"


class EventsOracle(_OracleRow, unittest.TestCase):
    oracle_name = "events"


class FloorOracle(_OracleRow, unittest.TestCase):
    oracle_name = "floor"


class InventoryOracle(_OracleRow, unittest.TestCase):
    oracle_name = "inventory"


class PreflightOracle(_OracleRow, unittest.TestCase):
    oracle_name = "preflight"


class ProductOracle(_OracleRow, unittest.TestCase):
    oracle_name = "product"


class ProofStatusOracle(_OracleRow, unittest.TestCase):
    oracle_name = "proof_status"


class QuarantineOracle(_OracleRow, unittest.TestCase):
    oracle_name = "quarantine"


class RunReportOracle(_OracleRow, unittest.TestCase):
    oracle_name = "run_report"


class VerifyOracle(_OracleRow, unittest.TestCase):
    oracle_name = "verify"


class EveryOracleHasItsRow(unittest.TestCase):
    def test_every_oracle_has_its_row_here(self):
        rows = {cls.oracle_name for cls in _OracleRow.__subclasses__()}
        oracles = {p.stem[len("rust_"):-len("_oracle")] for p in (ROOT / "scripts").glob("rust_*_oracle.py")}
        self.assertEqual(rows, oracles)


class TheSelfCheckFailsOnEveryContradiction(unittest.TestCase):
    """The self-check can fail: an undeclared test that passes against the stubs, a declared
    id that is gone or that a stub fails, a `ONE_SIDED` id that never starts the engine, a
    `BINARY_INDEPENDENT` id that does, and a build that gives no test."""

    class Synthetic(unittest.TestCase):
        binary = None

        def _engine(self):
            return subprocess.run([str(self.binary)], capture_output=True, text=True)

        def test_two_sided(self):
            self.assertEqual(self._engine().returncode, 0)

        def test_one_way(self):
            self.assertNotIn("forbidden", self._engine().stdout)

        def test_in_process(self):
            self.assertTrue(True)

    def setUp(self):
        self.helper = _load(ROOT / "scripts" / "_rust_oracle.py", "_rust_oracle_ar132")
        self.module = types.ModuleType("synthetic_ar132")
        self.module.Synthetic = self.Synthetic

    def build(self, **declared):
        def _build(binary, suite, args):
            self.Synthetic.binary = binary
            return self.helper.add_module_tests(suite, self.module, pattern=args.pattern, **declared)
        return _build

    def run_oracle(self, build):
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(buf):
            rc = self.helper.run_oracle("ar132_oracle", "desc", build, ["--self-check"])
        return rc, buf.getvalue()

    ONE_WAY = {"Synthetic.test_one_way": "one-way check: the engine must not print the word"}
    IN_PROCESS = {"Synthetic.test_in_process": "asserts in process and never starts the engine"}

    def test_both_kinds_declared_is_clean_and_counts_only_what_runs(self):
        rc, out = self.run_oracle(self.build(one_sided=self.ONE_WAY, binary_independent=self.IN_PROCESS))
        self.assertEqual(rc, 0, out)
        self.assertIn("2 tests run, 1 of them pass against do-nothing engines", out)
        self.assertEqual(self.build(one_sided=self.ONE_WAY, binary_independent=self.IN_PROCESS)(
            Path("open-fleet"), unittest.TestSuite(), argparse.Namespace(pattern=None)), 2)

    def test_a_one_sided_id_taken_out_of_its_dict_fails(self):
        rc, out = self.run_oracle(self.build(binary_independent=self.IN_PROCESS))
        self.assertEqual(rc, 1, out)
        self.assertIn("one-sided: Synthetic.test_one_way: passes against do-nothing engines and "
                      "starts the engine 2 times", out)

    def test_an_undeclared_test_that_never_starts_the_engine_fails(self):
        rc, out = self.run_oracle(self.build(one_sided=self.ONE_WAY))
        self.assertEqual(rc, 1, out)
        self.assertIn("binary-independent: Synthetic.test_in_process: passes against do-nothing "
                      "engines and never starts the engine", out)

    def test_a_binary_independent_id_that_starts_the_engine_fails(self):
        rc, out = self.run_oracle(self.build(binary_independent={
            **self.IN_PROCESS, **self.ONE_WAY}))
        self.assertEqual(rc, 1, out)
        self.assertIn("starts the engine: Synthetic.test_one_way: declared in BINARY_INDEPENDENT", out)

    def test_a_one_sided_id_that_a_stub_fails_or_that_is_gone_fails(self):
        rc, out = self.run_oracle(self.build(
            one_sided={**self.ONE_WAY, "Synthetic.test_two_sided": "not one-sided at all, said wrongly",
                       "Synthetic.test_renamed_away": "a test that no longer exists anywhere"},
            binary_independent=self.IN_PROCESS))
        self.assertEqual(rc, 1, out)
        self.assertIn("not one-sided: Synthetic.test_two_sided", out)
        self.assertIn("not one-sided: Synthetic.test_renamed_away", out)

    def test_a_one_sided_id_that_never_starts_the_engine_fails(self):
        rc, out = self.run_oracle(self.build(one_sided={**self.ONE_WAY, **self.IN_PROCESS}))
        self.assertEqual(rc, 1, out)
        self.assertIn("never starts the engine: Synthetic.test_in_process: declared in ONE_SIDED", out)

    def test_a_build_that_gives_no_test_fails(self):
        rc, out = self.run_oracle(lambda binary, suite, args: None)
        self.assertEqual(rc, 2, out)
        rc, out = self.run_oracle(lambda binary, suite, args: 0)
        self.assertEqual(rc, 2, out)

    def test_a_class_fixture_start_is_charged_to_its_tests(self):
        class FixtureStarts(unittest.TestCase):
            binary = None

            @classmethod
            def setUpClass(cls):
                cls.answer = subprocess.run([str(cls.binary)], capture_output=True, text=True)

            def test_reads_the_fixture_answer(self):
                self.assertNotIn("forbidden", self.answer.stdout)

        self.module.FixtureStarts = FixtureStarts

        def build(binary, suite, args):
            FixtureStarts.binary = binary
            return self.helper.add_module_tests(
                suite, self.module, only_classes=["FixtureStarts"], pattern=args.pattern,
                one_sided={"FixtureStarts.test_reads_the_fixture_answer": "one-way check on a "
                           "class fixture's single engine run"})

        report = self.helper.self_check(build, argparse.Namespace(pattern=None))
        self.assertEqual(report["problems"], [])
        self.assertEqual(report["starts"]["FixtureStarts.test_reads_the_fixture_answer"], 2)



class AOneSidedTestThatReadsAnotherTestsRun(unittest.TestCase):
    """A ONE_SIDED test that makes no engine start of its own is a problem, unless a READS_RUN_OF
    entry names the test whose engine run it reads, and that test is run in the same suite, is
    not BINARY_INDEPENDENT and starts the engine itself in the oracle's order (#811 AR-132,
    the corpus time-budget check)."""

    class Shared(unittest.TestCase):
        binary = None
        state = {}

        def _shared(self):
            if not self.state:
                self.state["answer"] = subprocess.run([str(self.binary)], capture_output=True, text=True)
            return self.state

        def test_a_makes_the_run(self):
            self.assertEqual(self._shared()["answer"].returncode, 0)

        def test_b_reads_the_run(self):
            self.assertNotIn("forbidden", self._shared()["answer"].stdout)

        def test_c_in_process(self):
            self.assertTrue(True)

        def test_d_after_the_run(self):
            self.assertEqual(self._shared()["answer"].returncode, 0)

    READER = "Shared.test_b_reads_the_run"
    ONE_WAY = {READER: "one-way check on the class's one shared engine run, made by another test"}
    IN_PROCESS = {"Shared.test_c_in_process": "asserts in process and never starts the engine"}

    def setUp(self):
        self.helper = _load(ROOT / "scripts" / "_rust_oracle.py", "_rust_oracle_reads_run_of")
        self.module = types.ModuleType("synthetic_reads_run_of")
        self.module.Shared = self.Shared

    def check(self, *, skip=(), **declared):
        def build(binary, suite, args):
            self.Shared.binary = binary
            self.Shared.state.clear()
            return self.helper.add_module_tests(suite, self.module, pattern=args.pattern,
                                                skip_methods=skip, **declared)
        report = self.helper.self_check(build, argparse.Namespace(pattern=None))
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(buf):
            rc = self.helper.run_oracle("reads_run_of_oracle", "desc", build, ["--self-check"])
        return report, rc, buf.getvalue()

    def test_a_zero_start_one_sided_test_with_no_entry_is_a_problem(self):
        report, rc, out = self.check(one_sided=self.ONE_WAY, binary_independent=self.IN_PROCESS)
        self.assertEqual(report["starts"][self.READER], 0)
        self.assertEqual(report["problems"], [("one-sided-never-starts", self.READER)])
        self.assertEqual(rc, 1, out)
        self.assertIn(f"never starts the engine: {self.READER}: declared in ONE_SIDED", out)

    def test_a_valid_entry_is_accepted(self):
        report, rc, out = self.check(one_sided=self.ONE_WAY, binary_independent=self.IN_PROCESS,
                                     reads_run_of={self.READER: "Shared.test_a_makes_the_run"})
        self.assertEqual(report["problems"], [])
        self.assertEqual(report["passing"], [self.READER])
        self.assertEqual(report["starts"]["Shared.test_a_makes_the_run"], 2)
        self.assertEqual(rc, 0, out)

    def test_an_entry_naming_a_test_not_run_binary_independent_or_startless_is_a_problem(self):
        cases = (
            ("reads-run-of-not-selected", "Shared.test_a_makes_the_run", ("Shared.test_a_makes_the_run",),
             "which this oracle does not run"),
            ("reads-run-of-not-selected", "Shared.test_gone_away", (), "which this oracle does not run"),
            ("reads-run-of-binary-independent", "Shared.test_c_in_process", (),
             "which is declared BINARY_INDEPENDENT"),
            ("reads-run-of-no-start", "Shared.test_d_after_the_run", (),
             "which starts the engine 0 times in the oracle's order"),
        )
        for kind, payer, skip, words in cases:
            with self.subTest(kind=kind, payer=payer):
                report, rc, out = self.check(one_sided=self.ONE_WAY, binary_independent=self.IN_PROCESS,
                                             reads_run_of={self.READER: payer}, skip=skip)
                self.assertIn((kind, self.READER), report["problems"])
                self.assertEqual(rc, 1, out)
                self.assertIn(f"reads the run of: {self.READER}: READS_RUN_OF", out)
                self.assertIn(payer, out)
                self.assertIn(words, out)

    def test_an_entry_for_a_test_that_is_not_one_sided_is_a_problem(self):
        report, rc, out = self.check(one_sided={}, binary_independent=self.IN_PROCESS,
                                     reads_run_of={self.READER: "Shared.test_a_makes_the_run"})
        self.assertIn(("reads-run-of-not-one-sided", self.READER), report["problems"])
        self.assertEqual(rc, 1, out)


class TheCorpusTimeBudgetCheckRunsAgainstTheEngine(unittest.TestCase):
    """`TestBoundedCorpus.test_the_bounded_corpus_fits_its_time_budget` asserts the wall time of
    the bounded corpus run through the engine: an engine that is too slow fails it, so the
    conformance oracle runs it (ONE_SIDED, with the test that makes the run named)."""

    QUAL = "TestBoundedCorpus.test_the_bounded_corpus_fits_its_time_budget"

    def setUp(self):
        self.addCleanup(setattr, subprocess, "run", subprocess.run)

    def test_the_conformance_oracle_runs_it(self):
        oracle = _load(ROOT / "scripts" / "rust_deny_hook_oracle.py", "rust_deny_hook_oracle_budget")
        suite = unittest.TestSuite()
        oracle._build_suite(Path("open-fleet"), suite, argparse.Namespace(suite=["conformance"],
                                                                          pattern=None))
        run = {".".join(t.id().split(".")[-2:]) for t in oracle._oracle._flatten(suite)}
        self.assertIn(self.QUAL, run)
        self.assertNotIn(self.QUAL, oracle.BINARY_INDEPENDENT)
        self.assertIn(self.QUAL, oracle.ONE_SIDED)


if __name__ == "__main__":
    unittest.main()
