#!/usr/bin/env python3
"""Shared runner helpers for scripts/rust_*_oracle.py adversarial parity oracles."""
import argparse
import ast
import contextlib
import importlib.util
import io
import os
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def default_binary():
    env_bin = os.environ.get("OPEN_FLEET_BIN")
    if env_bin:
        return Path(env_bin)
    ext = ".exe" if os.name == "nt" else ""
    return ROOT / "target" / "release" / f"open-fleet{ext}"


def declared_one_sided(suite):
    """The `ONE_SIDED` ids the oracle's build declared on this suite (#811 AR-65)."""
    if not hasattr(suite, "of_one_sided"):
        suite.of_one_sided = {}
    return suite.of_one_sided


def declared_binary_independent(suite):
    """The `BINARY_INDEPENDENT` ids the oracle's build declared on this suite (#811 AR-132)."""
    if not hasattr(suite, "of_binary_independent"):
        suite.of_binary_independent = {}
    return suite.of_binary_independent


def declared_reads_run_of(suite):
    """The `READS_RUN_OF` entries the oracle's build declared on this suite (#811 AR-132): a
    `ONE_SIDED` test that reads the engine run another named test makes."""
    if not hasattr(suite, "of_reads_run_of"):
        suite.of_reads_run_of = {}
    return suite.of_reads_run_of


def _module_of(suite):
    if not hasattr(suite, "of_module_of"):
        suite.of_module_of = {}
    return suite.of_module_of


def _test_qual(test):
    return ".".join(test.id().split(".")[-2:])


def collect_ast_methods(test_path, *, skip_classes=(), only_classes=None, predicate=None):
    source = Path(test_path).read_text(encoding="utf-8")
    tree = ast.parse(source)
    selected = set()
    for node in tree.body:
        if not isinstance(node, ast.ClassDef):
            continue
        if only_classes is not None and node.name not in only_classes:
            continue
        if node.name in skip_classes:
            continue
        for item in node.body:
            if not (isinstance(item, ast.FunctionDef) and item.name.startswith("test_")):
                continue
            qual = f"{node.name}.{item.name}"
            seg = ast.get_source_segment(source, item) or ""
            if predicate is None or predicate(node.name, item.name, qual, seg):
                selected.add(qual)
    return selected


def add_module_tests(
    suite,
    mod,
    *,
    only_classes=None,
    skip_classes=(),
    allowed_methods=None,
    skip_methods=(),
    pattern=None,
    one_sided=None,
    binary_independent=None,
    reads_run_of=None,
):
    """Add the selected tests of `mod` to `suite` and return how many it added.

    A selected test that passes against do-nothing engines (#811 AR-132) is no parity evidence
    unless it is named, in one of two kinds, each a {"Class.method": reason} dict:
    - `binary_independent`: it never starts the engine, so no engine's answer can reach it. Not
      added and not counted; the self-check runs it to prove it never starts the engine.
    - `one_sided`: it starts the engine but is a one-way check (something must be ABSENT or
      ALLOWED, which a silent engine satisfies and a wrong one does not) or a harness check.
      Added, run and counted like the rest.
    `reads_run_of` ({"Class.method": "Class.method"}) is the one exception to "a ONE_SIDED test
    starts the engine": it names the test of the same module whose engine run a ONE_SIDED test
    reads (a shared run that whichever test runs first pays for). The self-check holds it to that.
    The declarations are kept on the suite, where the self-check and the summary read them."""
    loader = unittest.TestLoader()
    declared_one_sided(suite).update(one_sided or {})
    declared_binary_independent(suite).update(binary_independent or {})
    declared_reads_run_of(suite).update(reads_run_of or {})
    module_of = _module_of(suite)
    not_run = getattr(suite, "of_not_run", None)
    if not_run is None:
        not_run = suite.of_not_run = set()
    added = 0
    names = only_classes if only_classes is not None else dir(mod)
    for attr_name in names:
        obj = getattr(mod, attr_name)
        if not (isinstance(obj, type) and issubclass(obj, unittest.TestCase)):
            continue
        if attr_name in skip_classes:
            continue
        for method_name in loader.getTestCaseNames(obj):
            qual = f"{attr_name}.{method_name}"
            if allowed_methods is not None and qual not in allowed_methods:
                continue
            if qual in skip_methods:
                continue
            if pattern and pattern not in qual:
                continue
            module_of[qual] = mod.__name__
            if binary_independent and qual in binary_independent:
                not_run.add(qual)
                if getattr(suite, "of_self_check", False):
                    suite.addTest(obj(method_name))
                continue
            suite.addTest(obj(method_name))
            added += 1
    return added


class _StubRecorder(unittest.TestResult):
    """A result that keeps the `Class.method` of every test that passed, and how many times each
    test started the stub engine (#811 AR-132). Every start appends one byte to `counter`; a
    start between two tests (a class fixture) is charged to every test of the next test's class."""

    def __init__(self, counter):
        super().__init__()
        self.counter = counter
        self.passed = set()
        self.starts = {}
        self._fixture = {}
        self._mark = 0

    def _now(self):
        try:
            return self.counter.stat().st_size
        except FileNotFoundError:
            return 0

    def startTest(self, test):
        super().startTest(test)
        now = self._now()
        cls = type(test).__name__
        self._fixture[cls] = self._fixture.get(cls, 0) + now - self._mark
        self._mark = now

    def stopTest(self, test):
        now = self._now()
        qual = _test_qual(test)
        self.starts[qual] = (self.starts.get(qual, 0) + now - self._mark
                             + self._fixture.get(type(test).__name__, 0))
        self._mark = now
        super().stopTest(test)

    def addSuccess(self, test):
        super().addSuccess(test)
        self.passed.add(_test_qual(test))


class SelfCheckBuiltNothing(RuntimeError):
    """The oracle's build returned no suite, or an empty one, against a stub engine (#811 AR-68):
    a self-check that examined no test has nothing to report and is not a pass."""


def self_check(build_suite, args):
    """Run the oracle's selection against two do-nothing stub engines, one that always exits 0
    and one that always exits 2, counting each test's engine starts (#811 AR-65, AR-68, AR-132).

    Returns a dict: `passing`, the run tests that pass under both stubs; `one_sided` and
    `binary_independent`, what the build declared; `starts`, engine starts per test over both
    runs; `built`, the tests the build selected to run; and `problems`, (kind, Class.method)
    pairs, each a declaration that the stubs contradict:
    - `undeclared`: passes under both stubs and is in neither dict;
    - `not-one-sided`: declared ONE_SIDED, but a do-nothing engine fails it (or it is gone);
    - `one-sided-never-starts`: declared ONE_SIDED, passes, yet never starts the engine;
    - `starts-the-engine`: declared BINARY_INDEPENDENT, yet starts the engine.
    A ONE_SIDED test that makes no start is accepted only with a `READS_RUN_OF` entry whose named
    test this suite runs, from the same module, not BINARY_INDEPENDENT, and that starts the engine
    itself in the oracle's order. Every entry is checked, and a broken one is a problem naming
    both ids: `reads-run-of-not-one-sided` (the reader is not a run ONE_SIDED test),
    `reads-run-of-not-selected`, `reads-run-of-binary-independent`, `reads-run-of-no-start`.
    The `BINARY_INDEPENDENT` tests are run here only, to count their starts.

    Each stub run builds the oracle's suite afresh and gives the process its `subprocess` back."""
    passed, starts, built = [], {}, set()
    one_sided, independent, reads, module_of = {}, {}, {}, {}
    with tempfile.TemporaryDirectory(prefix="of-oracle-stub-") as tmp:
        for code in (0, 2):
            counter = Path(tmp) / f"starts-{code}"
            stub = Path(tmp) / f"open-fleet-exit-{code}"
            stub.write_text(f"#!/bin/sh\nprintf x >> '{counter}'\nexit {code}\n", encoding="utf-8")
            stub.chmod(0o755)
            saved_run, saved_popen = subprocess.run, subprocess.Popen
            try:
                result = _StubRecorder(counter)
                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                    suite = unittest.TestSuite()
                    suite.of_self_check = True
                    if build_suite(stub, suite, args) is None or suite.countTestCases() == 0:
                        raise SelfCheckBuiltNothing(
                            "the oracle built no test against a stub engine: a self-check that "
                            "examined nothing is not a pass")
                    one_sided = dict(declared_one_sided(suite))
                    independent = dict(declared_binary_independent(suite))
                    reads = dict(declared_reads_run_of(suite))
                    module_of = dict(_module_of(suite))
                    built = {_test_qual(t) for t in _flatten(suite)} - set(independent)
                    suite.run(result)
            finally:
                subprocess.run, subprocess.Popen = saved_run, saved_popen
            passed.append(result.passed)
            for qual, n in result.starts.items():
                starts[qual] = starts.get(qual, 0) + n
    passing = (passed[0] & passed[1]) & built
    problems = []
    for qual in sorted(passing - set(one_sided)):
        problems.append(("undeclared", qual))
    for qual in sorted(set(one_sided) - passing):
        if qual in built or getattr(args, "pattern", None) is None:
            problems.append(("not-one-sided", qual))
    for qual in sorted(passing & set(one_sided)):
        if not starts.get(qual) and qual not in reads:
            problems.append(("one-sided-never-starts", qual))
    for qual, payer in sorted(reads.items()):
        if getattr(args, "pattern", None) is not None and (qual not in built or starts.get(qual)):
            continue  # a -k selection: the reader is out of it, or made the run itself
        if qual not in one_sided or qual not in built:
            problems.append(("reads-run-of-not-one-sided", qual))
        elif payer in independent:
            problems.append(("reads-run-of-binary-independent", qual))
        elif payer not in built or module_of.get(payer) != module_of.get(qual):
            problems.append(("reads-run-of-not-selected", qual))
        elif not starts.get(payer):
            problems.append(("reads-run-of-no-start", qual))
    for qual in sorted(independent):
        if starts.get(qual):
            problems.append(("starts-the-engine", qual))
    return {"passing": sorted(passing), "one_sided": one_sided, "binary_independent": independent,
            "reads_run_of": reads, "starts": starts, "built": sorted(built), "problems": problems}


def _flatten(suite):
    for test in suite:
        if isinstance(test, unittest.TestSuite):
            yield from _flatten(test)
        else:
            yield test


def stub_survivors(build_suite, args):
    """The selected tests that pass against a binary that always exits 0 AND against one that
    always exits 2 (#811 AR-65), less those the oracle declared `ONE_SIDED`. Such a test is no
    parity evidence unless someone named why it passes: a one-way check is, an unexamined one
    is not. `self_check` holds the whole report."""
    return [qual for kind, qual in self_check(build_suite, args)["problems"] if kind == "undeclared"]


# The fewest tests each oracle must select (#811 AR-68), keyed by oracle name, plus `:<suite>`
# for a deny-hook suite run on its own. Measured at the commit that set them. RAISE-ONLY: a
# selection that shrinks (a renamed test, a predicate that stops matching) fails the oracle
# instead of passing with fewer checks; lower a number only in a commit that says why.
# Not applied under `-k`, which narrows the selection on purpose. A number counts the tests the
# oracle RUNS (#811 AR-132): its ONE_SIDED checks are in it, its BINARY_INDEPENDENT tests (which
# never start the engine) are not.
MIN_SELECTED = {
    "rust_chain_check_oracle": 11,
    "rust_decisions_oracle": 109,
    "rust_deny_hook_oracle": 379,
    "rust_deny_hook_oracle:conformance": 24,
    "rust_deny_hook_oracle:deny_hook": 270,
    "rust_deny_hook_oracle:multi": 52,
    "rust_deny_hook_oracle:trajectory": 33,
    "rust_diff_scope_oracle": 66,
    "rust_dispatch_sign_oracle": 20,
    "rust_egress_oracle": 59,
    "rust_events_oracle": 100,
    "rust_floor_oracle": 140,
    "rust_inventory_oracle": 55,
    "rust_preflight_oracle": 36,
    "rust_product_oracle": 15,
    "rust_proof_status_oracle": 7,
    "rust_quarantine_oracle": 23,
    "rust_run_report_oracle": 85,
    "rust_verify_oracle": 49,
}


def _floor_key(name, args):
    suites = getattr(args, "suite", None)
    return f"{name}:{'+'.join(sorted(suites))}" if suites else name


def _run_oracle(name, description, build_suite, argv=None, *, require_nonempty=True, extra_args=None,
                expected_skips=()):
    ap = argparse.ArgumentParser(description=description)
    ap.add_argument("--bin", dest="binary", default=str(default_binary()),
                    help="Path to the compiled open-fleet binary.")
    ap.add_argument("-v", "--verbose", action="store_true")
    ap.add_argument("-k", dest="pattern", default=None,
                    help="Only run tests whose Class.method contains this substring.")
    ap.add_argument("--self-check", action="store_true",
                    help="Run the selection against two do-nothing stub engines (exit 0, exit 2), "
                         "counting each test's engine starts, and check that every test that "
                         "passes under both is named: in BINARY_INDEPENDENT if it never starts "
                         "the engine, in ONE_SIDED if it does. Exits 1 on any contradiction, 2 "
                         "when the build gives no test.")
    if extra_args is not None:
        extra_args(ap)
    args = ap.parse_args(argv)

    if args.self_check:
        try:
            report = self_check(build_suite, args)
        except SelfCheckBuiltNothing as exc:
            print(f"{name}: self-check: {exc}")
            return 2
        starts = report["starts"]
        advice = {
            "undeclared": lambda q: (
                f"  binary-independent: {q}: passes against do-nothing engines and never starts the "
                "engine; name it in BINARY_INDEPENDENT with its reason" if not starts.get(q) else
                f"  one-sided: {q}: passes against do-nothing engines and starts the engine "
                f"{starts[q]} times; name it in ONE_SIDED with its reason"),
            "not-one-sided": lambda q: (
                f"  not one-sided: {q}: declared in ONE_SIDED, but a do-nothing engine fails it "
                "or it is not selected; take it out of ONE_SIDED"),
            "one-sided-never-starts": lambda q: (
                f"  never starts the engine: {q}: declared in ONE_SIDED; move it to "
                "BINARY_INDEPENDENT"),
            "starts-the-engine": lambda q: (
                f"  starts the engine: {q}: declared in BINARY_INDEPENDENT, but starts the engine "
                f"{starts[q]} times; run it (in ONE_SIDED if a do-nothing engine passes it)"),
            "reads-run-of-not-one-sided": lambda q: (
                f"  reads the run of: {q}: READS_RUN_OF says it reads the engine run of "
                f"{reads[q]}, but {q} is not a ONE_SIDED test this oracle runs"),
            "reads-run-of-not-selected": lambda q: (
                f"  reads the run of: {q}: READS_RUN_OF names {reads[q]}, which this oracle does "
                f"not run in the same suite as {q}"),
            "reads-run-of-binary-independent": lambda q: (
                f"  reads the run of: {q}: READS_RUN_OF names {reads[q]}, which is declared "
                "BINARY_INDEPENDENT and is not run"),
            "reads-run-of-no-start": lambda q: (
                f"  reads the run of: {q}: READS_RUN_OF names {reads[q]}, which starts the engine "
                f"0 times in the oracle's order; name the test that makes the run {q} reads"),
        }
        reads = report["reads_run_of"]
        for kind, qual in report["problems"]:
            print(advice[kind](qual))
        print(f"{name}: self-check: {len(report['built'])} tests run, "
              f"{len(report['passing'])} of them pass against do-nothing engines "
              f"({len(report['one_sided'])} named in ONE_SIDED); "
              f"{len(report['binary_independent'])} named in BINARY_INDEPENDENT; "
              f"{len(report['problems'])} contradictions")
        return 1 if report["problems"] else 0

    binary = Path(args.binary).resolve()
    if not binary.is_file():
        print(f"{name}: binary not found at {binary}", file=sys.stderr)
        return 2

    suite = unittest.TestSuite()
    selected = build_suite(binary, suite, args)
    if selected is None:
        return 1

    one_sided = set(declared_one_sided(suite)) & {_test_qual(t) for t in _flatten(suite)}
    print(f"{name}: running {selected} end-to-end CLI tests against {binary}; {len(one_sided)} of "
          "them are ONE_SIDED (one-way or harness checks that pass against do-nothing engines); "
          f"{len(getattr(suite, 'of_not_run', ()))} BINARY_INDEPENDENT tests never start the engine "
          "and are not run")
    floor = MIN_SELECTED.get(_floor_key(name, args))
    if args.pattern is None and floor is not None and selected < floor:
        print(f"{name}: selected {selected} tests, below the committed minimum {floor} "
              "(MIN_SELECTED in scripts/_rust_oracle.py)")
        return 1
    t0 = time.monotonic()
    runner = unittest.TextTestRunner(verbosity=2 if args.verbose else 1)
    result = runner.run(suite)
    dt = time.monotonic() - t0
    unexpected = sorted(".".join(t.id().split(".")[-2:]) for t, _why in result.skipped
                        if ".".join(t.id().split(".")[-2:]) not in expected_skips)
    for qual in unexpected:
        print(f"{name}: unexpected skip: {qual}")
    print(f"{name}: {result.testsRun} run, {len(result.failures)} failed, "
          f"{len(result.errors)} errors, skipped={len(result.skipped)} in {dt:.2f}s")
    if not result.wasSuccessful() or unexpected:
        return 1
    if require_nonempty and selected == 0:
        return 1
    return 0


def run_oracle(name, description, build_suite, argv=None, *, require_nonempty=True, extra_args=None,
               expected_skips=()):
    """Run one oracle and give the caller its own `subprocess` back.

    A build_suite points `subprocess.run` (and `Popen`) at the binary for the test modules it
    loads. `subprocess` is one module for the whole process, so that patch ends with this call:
    an in-process caller (tests/test_rust_engine_packaging.py) must never keep an oracle's
    rewrite, least of all one that names a binary which is gone by then."""
    saved_run, saved_popen = subprocess.run, subprocess.Popen
    try:
        return _run_oracle(name, description, build_suite, argv,
                           require_nonempty=require_nonempty, extra_args=extra_args,
                           expected_skips=frozenset(expected_skips))
    finally:
        subprocess.run, subprocess.Popen = saved_run, saved_popen
