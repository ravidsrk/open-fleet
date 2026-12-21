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
):
    """Add the selected tests of `mod` to `suite`. `one_sided` ({"Class.method": reason}) names
    selected tests that pass against do-nothing engines although they start the engine: one-way
    checks (something must be ABSENT or ALLOWED, which a silent engine satisfies and a wrong one
    does not). They are added and run like the rest; the declaration is kept on the suite so the
    self-check can tell them from a test nobody looked at."""
    loader = unittest.TestLoader()
    declared_one_sided(suite).update(one_sided or {})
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
            suite.addTest(obj(method_name))
            added += 1
    return added


class _PassRecorder(unittest.TestResult):
    """A result that keeps the `Class.method` of every test that passed."""

    def __init__(self):
        super().__init__()
        self.passed = set()

    def addSuccess(self, test):
        super().addSuccess(test)
        self.passed.add(".".join(test.id().split(".")[-2:]))


class SelfCheckBuiltNothing(RuntimeError):
    """The oracle's build returned no suite, or an empty one, against a stub engine (#811 AR-68):
    a self-check that examined no test has nothing to report and is not a pass."""


def stub_survivors(build_suite, args):
    """The selected tests that pass against a binary that always exits 0 AND against one that
    always exits 2 (#811 AR-65), less those the oracle declared `ONE_SIDED`. Such a test is no
    parity evidence unless someone named why it passes: a one-way check is, an unexamined one
    is not.

    Each stub run builds the oracle's suite afresh and gives the process its `subprocess` back."""
    passed = []
    with tempfile.TemporaryDirectory(prefix="of-oracle-stub-") as tmp:
        for code in (0, 2):
            stub = Path(tmp) / f"open-fleet-exit-{code}"
            stub.write_text(f"#!/bin/sh\nexit {code}\n", encoding="utf-8")
            stub.chmod(0o755)
            saved_run, saved_popen = subprocess.run, subprocess.Popen
            try:
                result = _PassRecorder()
                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                    suite = unittest.TestSuite()
                    if build_suite(stub, suite, args) is None or suite.countTestCases() == 0:
                        raise SelfCheckBuiltNothing(
                            "the oracle built no test against a stub engine: a self-check that "
                            "examined nothing is not a pass")
                    suite.run(result)
            finally:
                subprocess.run, subprocess.Popen = saved_run, saved_popen
            passed.append(result.passed - set(declared_one_sided(suite)))
    return sorted(passed[0] & passed[1])


# The fewest tests each oracle must select (#811 AR-68), keyed by oracle name, plus `:<suite>`
# for a deny-hook suite run on its own. Measured at the commit that set them. RAISE-ONLY: a
# selection that shrinks (a renamed test, a predicate that stops matching) fails the oracle
# instead of passing with fewer checks; lower a number only in a commit that says why.
# Not applied under `-k`, which narrows the selection on purpose.
MIN_SELECTED = {
    "rust_chain_check_oracle": 11,
    "rust_decisions_oracle": 109,
    "rust_deny_hook_oracle": 407,
    "rust_deny_hook_oracle:conformance": 29,
    "rust_deny_hook_oracle:deny_hook": 265,
    "rust_deny_hook_oracle:multi": 52,
    "rust_deny_hook_oracle:trajectory": 61,
    "rust_diff_scope_oracle": 65,
    "rust_dispatch_sign_oracle": 23,
    "rust_egress_oracle": 60,
    "rust_events_oracle": 100,
    "rust_floor_oracle": 150,
    "rust_inventory_oracle": 55,
    "rust_preflight_oracle": 36,
    "rust_product_oracle": 15,
    "rust_proof_status_oracle": 8,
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
                    help="Run the selection against two do-nothing stub engines (exit 0, exit 2) "
                         "and list the tests that pass under both: they never reach the engine. "
                         "Exits 1 when there is any.")
    if extra_args is not None:
        extra_args(ap)
    args = ap.parse_args(argv)

    if args.self_check:
        try:
            survivors = stub_survivors(build_suite, args)
        except SelfCheckBuiltNothing as exc:
            print(f"{name}: self-check: {exc}")
            return 2
        for qual in survivors:
            print(f"  binary-independent: {qual}")
        print(f"{name}: self-check: {len(survivors)} selected tests pass against a binary that "
              "does nothing")
        return 1 if survivors else 0

    binary = Path(args.binary).resolve()
    if not binary.is_file():
        print(f"{name}: binary not found at {binary}", file=sys.stderr)
        return 2

    suite = unittest.TestSuite()
    selected = build_suite(binary, suite, args)
    if selected is None:
        return 1

    print(f"{name}: running {selected} end-to-end CLI tests against {binary}")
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
