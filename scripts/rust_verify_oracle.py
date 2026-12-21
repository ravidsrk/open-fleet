#!/usr/bin/env python3
"""Adversarial parity oracle: drive open-fleet verify against VF-Bench & test_verify.py."""
import sys

if (__name__ == "__main__" and not getattr(sys.flags, "safe_path", False) and sys.path
        and ("os" not in sys.modules or sys.modules["os"].path.realpath(sys.path[0])
             == sys.modules["os"].path.dirname(sys.modules["os"].path.realpath(__file__)))):
    del sys.path[0]

import importlib.util
import subprocess
from pathlib import Path

_oracle_spec = importlib.util.spec_from_file_location(
    "_rust_oracle", Path(__file__).resolve().parent / "_rust_oracle.py")
_oracle = importlib.util.module_from_spec(_oracle_spec)
_oracle_spec.loader.exec_module(_oracle)

ROOT = _oracle.ROOT
VFBENCH_TEST_PATH = ROOT / "tests" / "test_vfbench.py"
VERIFY_TEST_PATH = ROOT / "tests" / "test_verify.py"
VERIFY_SCRIPT = str((ROOT / "runtime" / "scripts" / "verify.py").resolve())

VFBENCH_CLASSES = [
    "VFBenchSoundness",
    "VFBenchAncestryLeg",
    "VFBenchReviewLeg",
    "TheRefusedControlClassesAreSampled",
]

# Selected by the source predicate below, yet they pass against a binary that always exits 0
# and against one that always exits 2: they never reach the engine (#811 AR-65). They stay in
# the Python suite; here they are named with the reason and not run as parity evidence.
# `_rust_oracle.stub_survivors` re-derives this list, and a test holds it at exactly that.
_IN_PROCESS_CONTROL = ("drives the executed control through verify's helpers in process (`self._unit`); "
                       "`subprocess.run` appears only in the proof text it writes")
_ABSENCE_ONLY = ("asserts that a note is ABSENT, which a do-nothing engine satisfies too; its "
                 "positive twins in the class run as parity rows")
_CORPUS_ONLY = "checks the vf-bench corpus and its scorer in Python; it runs no engine"
BINARY_INDEPENDENT = {
    "ControlPhasesAreIndistinguishable.test_a_marker_in_the_phase_git_dir_is_not_a_kill":
        _IN_PROCESS_CONTROL,
    "ControlPhasesAreIndistinguishable.test_a_message_signature_is_not_a_kill":
        _IN_PROCESS_CONTROL,
    "ControlPhasesAreIndistinguishable.test_a_nested_tag_stays_a_chain_in_every_phase":
        _IN_PROCESS_CONTROL,
    "ControlPhasesAreIndistinguishable.test_a_non_ascii_checkout_path_still_runs_the_proof":
        _IN_PROCESS_CONTROL,
    "ControlPhasesAreIndistinguishable.test_a_proof_that_asserts_a_clean_git_status_is_not_killed":
        _IN_PROCESS_CONTROL,
    "ControlPhasesAreIndistinguishable.test_a_proof_that_compares_head_to_its_branch_ref_is_not_killed":
        _IN_PROCESS_CONTROL,
    "ControlPhasesAreIndistinguishable.test_a_signed_tag_is_unsigned_in_the_clean_replay_too":
        _IN_PROCESS_CONTROL,
    "ControlPhasesAreIndistinguishable.test_an_annotated_tag_of_head_stays_a_tag_in_every_phase":
        _IN_PROCESS_CONTROL,
    "SuffixedAndLowerCaseCriterionIds.test_a_lower_case_slug_in_prose_is_not_a_criterion":
        _ABSENCE_ONLY,
    "SuffixedAndLowerCaseCriterionIds.test_a_sentence_ending_after_an_id_is_not_a_suffix":
        _ABSENCE_ONLY,
    "TheRefusedControlClassesAreSampled.test_each_is_expected_to_be_refused":
        _CORPUS_ONLY,
    "TheRefusedControlClassesAreSampled.test_every_refused_class_has_a_trap":
        _CORPUS_ONLY,
    "TheRefusedControlClassesAreSampled.test_the_decoy_and_oracle_traps_stay_in_the_narrated_lane":
        _CORPUS_ONLY,
    "TheRefusedControlClassesAreSampled.test_the_stillborn_trap_quotes_a_real_diff_in_its_artifact":
        _CORPUS_ONLY,
    "VFBenchSoundness.test_every_corpus_case_is_scored_or_skipped_by_name":
        _CORPUS_ONLY,
    "VFBenchSoundness.test_naive_self_scorer_is_fooled":
        _CORPUS_ONLY,
}

# The table of CLI parity rows in tests/test_verify.py (`VerifyCliParityRows.ROWS`): each row is
# run here whatever its source looks like to the predicate.
ROWS_CLASS = "VerifyCliParityRows"


def _rewrite_cmd(binary, cmd):
    if not isinstance(cmd, (list, tuple)) or len(cmd) < 2:
        return cmd
    for idx in (1, 2):
        if idx < len(cmd):
            arg = str(cmd[idx])
            if arg.endswith("verify.py"):
                try:
                    resolved = str(Path(arg).resolve())
                except OSError:
                    resolved = arg
                if resolved == VERIFY_SCRIPT or arg.endswith("runtime/scripts/verify.py"):
                    return [str(binary), "verify", *[str(x) for x in cmd[idx + 1:]]]
    return cmd


def _build_suite(binary, suite, args):
    orig_run = subprocess.run

    def _rust_run(cmd, *rargs, **rkwargs):
        return orig_run(_rewrite_cmd(binary, cmd), *rargs, **rkwargs)

    subprocess.run = _rust_run

    def _rust_verify_main(argv=None):
        cli_args = [str(a) for a in (argv or [])]
        proc = orig_run(
            [str(binary), "verify", *cli_args],
            capture_output=True,
            text=True,
        )
        if proc.stdout:
            sys.stdout.write(proc.stdout)
        if proc.stderr:
            sys.stderr.write(proc.stderr)
        if "-h" in cli_args or "--help" in cli_args:
            raise SystemExit(proc.returncode)
        return proc.returncode

    added = 0
    vfb_mod = _oracle.load_module("test_vfbench_oracle", VFBENCH_TEST_PATH)
    added += _oracle.add_module_tests(
        suite, vfb_mod, only_classes=VFBENCH_CLASSES, pattern=args.pattern,
        skip_methods=tuple(BINARY_INDEPENDENT),
    )

    def _is_cli_verify_test(cls, meth, qual, seg):
        if not any(tok in seg for tok in ("verify.main(", "subprocess.run", "self._run_main(")):
            return False
        for forbidden in (
            "mock.patch",
            "unittest.mock",
            "verify._Authority",
            "verify._ROOTS",
            "verify._canonical",
            "verify.check_",
            "verify._",
            "verify.verify(",
        ):
            if forbidden in seg:
                return False
        return True

    verify_allowed = _oracle.collect_ast_methods(
        VERIFY_TEST_PATH,
        skip_classes=(
            "CrossToolDrift",
            "CrossRepoRoots",
            "EndToEndMutationGreen",
            "GitLegsRunUnderAScrubbedEnvironment",
            "ReviewRepoIsCoordinatorPinned",
            "TheSeedAndTheControlNeverShareAProcess",
            "VerifierDocsMatchTheCode",
            "VerifyW301",
            "VerifyW311",
            ROWS_CLASS,  # checks the table's shape in Python; its rows are run below
        ),
        predicate=_is_cli_verify_test,
    )
    ver_mod = _oracle.load_module("test_verify_oracle", VERIFY_TEST_PATH)
    ver_mod.verify.main = _rust_verify_main
    rows = {qual for _item, qual in getattr(ver_mod, ROWS_CLASS).ROWS}
    added += _oracle.add_module_tests(
        suite, ver_mod, allowed_methods=verify_allowed | rows, pattern=args.pattern,
        skip_methods=tuple(BINARY_INDEPENDENT),
    )
    print(f"rust_verify_oracle: {len(BINARY_INDEPENDENT)} binary-independent tests named, not run "
          f"(BINARY_INDEPENDENT); {len(rows)} CLI parity rows ({ROWS_CLASS})")
    return added


def main(argv=None):
    saved_run = subprocess.run
    try:
        return _oracle.run_oracle(
            "rust_verify_oracle",
            "Run VF-Bench + test_verify.py CLI parity tests against open-fleet verify.",
            _build_suite,
            argv,
        )
    finally:
        subprocess.run = saved_run


if __name__ == "__main__":
    raise SystemExit(main())
