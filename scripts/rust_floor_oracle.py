#!/usr/bin/env python3
"""Adversarial parity oracle: runs tests/test_floor_guard.py end-to-end against `open-fleet floor`."""
import sys

if (__name__ == "__main__" and not getattr(sys.flags, "safe_path", False) and sys.path
        and ("os" not in sys.modules or sys.modules["os"].path.realpath(sys.path[0])
             == sys.modules["os"].path.dirname(sys.modules["os"].path.realpath(__file__)))):
    del sys.path[0]

import importlib.util
import subprocess
from pathlib import Path

_SPEC = importlib.util.spec_from_file_location("_rust_oracle", Path(__file__).resolve().with_name("_rust_oracle.py"))
_O = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(_O)

SKIP_CLASSES = frozenset({
    "FloorGuardBase", "ReviewRepo", "TestScriptShape", "TestScanUnits",
    "TestDiffParsingUnits", "TestWaiverUnits", "TestMainInProc",
    "TestThresholdRowsP25", "TestGuardSurfaceHit", "TestGuardSurfaceCarveOuts",
    "TestThresholdEvasions",
})
SKIP_METHODS = frozenset({
    "TestCleanAndExitCodes.test_help_exits_zero",
    "TestCleanAndExitCodes.test_exit_codes_are_documented_in_the_docstring",
    "TestDiffAcquisition.test_disappearing_untracked_file_is_exit_2",
    # These inspect the reference engine's internals through mocks (#811 AR-20): with
    # `run_main` on the binary there is nothing of the native engine for them to compare.
    "TestDiffRenderingPinsP24.test_both_diffs_pin_the_rendering_keys_at_command_line_precedence",
    "TestTextDiffP16.test_every_diff_the_guard_takes_passes_text",
    "TestTheBaseIsResolvedByExactNameW307.test_waivers_and_the_diff_are_read_at_the_resolved_commit",
})


# Selected tests that pass against do-nothing engines (an exit-0 and an exit-2 stub, #811
# AR-132), each named with its reason in one of two kinds. BINARY_INDEPENDENT: it never
# starts the engine, so no engine's answer reaches it; not run here and not counted
# (`--self-check` runs it to prove that). ONE_SIDED: it starts the engine but is a one-way or
# harness check; run and counted like the rest. `--self-check` fails on any other.
_IN_PROCESS = ("calls the reference engine's functions in process (`floor_guard.scan`, `parse_diff`, "
               "`strip_prefix`, `unquote_c`, `guard_surface_hit`, `lowering`, or `main` under a mock); "
               "it never starts the engine")
BINARY_INDEPENDENT = {
    "TestDiffAcquisition.test_each_failed_required_read_is_exit_2":
        _IN_PROCESS,
    "TestImperativeSkipsSection5.test_a_rename_that_stays_discoverable_or_a_move_stays_silent":
        _IN_PROCESS,
    "TestImperativeSkipsSection5.test_a_test_renamed_out_of_discovery_flags":
        _IN_PROCESS,
    "TestImperativeSkipsSection5.test_each_call_form_is_test_made_easier":
        _IN_PROCESS,
    "TestMovedAndQuotedTestFilesP26.test_a_malformed_quoted_header_cannot_run":
        _IN_PROCESS,
    "TestMovedAndQuotedTestFilesP26.test_c_quoted_headers_decode":
        _IN_PROCESS,
    "TestOddTestFileNamesAR38.test_a_header_path_keeps_its_spaces_and_refuses_bytes_that_are_not_utf8":
        _IN_PROCESS,
    "TestSecurityHardening769.test_coveragerc_colon_delimiters_and_section_headers":
        _IN_PROCESS,
    "TestSecurityHardening769.test_human_grant_pubkey_is_guard_surface":
        _IN_PROCESS,
    "TestSecurityHardening769.test_lowering_catches_comparator_flips_removals_and_retained_old_numbers":
        _IN_PROCESS,
    "TestSecurityHardening769.test_ruff_config_shadowing_and_expanded_keys":
        _IN_PROCESS,
}
ONE_SIDED = {}


def _build(binary, suite, args):
    # The help probe is for a real binary. Under --self-check the engine is a stub that prints no
    # help, and failing the probe there built no test at all (#811 AR-68).
    if not getattr(args, "self_check", False):
        help_run = subprocess.run([str(binary), "floor", "--help"], capture_output=True, text=True)
        if help_run.returncode != 0 or "--base" not in help_run.stdout:
            print("rust_floor_oracle: `open-fleet floor --help` failed contract", file=sys.stderr)
            return None
    mod = _O.load_module("test_floor_guard_oracle", _O.ROOT / "tests" / "test_floor_guard.py")
    mod.run_guard = lambda repo, *a: subprocess.run(
        [str(binary), "floor", "--repo", str(repo), *a], capture_output=True, text=True)

    def run_main(repo, *a):
        # The module's in-process `floor_guard.main()` helper: left alone it ran the reference
        # engine, so every test through it passed whatever the binary did (#811 AR-20).
        done = mod.run_guard(repo, *a)
        return done.returncode, done.stdout, done.stderr

    mod.run_main = run_main
    return _O.add_module_tests(
        suite, mod, skip_classes=SKIP_CLASSES, skip_methods=SKIP_METHODS, pattern=args.pattern,
        binary_independent=BINARY_INDEPENDENT)


def main(argv=None):
    return _O.run_oracle("rust_floor_oracle", __doc__, _build, argv)


if __name__ == "__main__":
    raise SystemExit(main())
