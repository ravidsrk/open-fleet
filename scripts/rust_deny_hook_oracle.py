#!/usr/bin/env python3
"""Adversarial parity oracle: drive open-fleet deny-hook against all 4 deny-hook suites."""
import sys

if (__name__ == "__main__" and not getattr(sys.flags, "safe_path", False) and sys.path
        and ("os" not in sys.modules or sys.modules["os"].path.realpath(sys.path[0])
             == sys.modules["os"].path.dirname(sys.modules["os"].path.realpath(__file__)))):
    del sys.path[0]

import importlib.util
import os
import subprocess
from pathlib import Path

_oracle_spec = importlib.util.spec_from_file_location(
    "_rust_oracle", Path(__file__).resolve().parent / "_rust_oracle.py")
_oracle = importlib.util.module_from_spec(_oracle_spec)
_oracle_spec.loader.exec_module(_oracle)

ROOT = _oracle.ROOT
HOOK_SCRIPT = (ROOT / "runtime" / "scripts" / "deny-hook.sh").resolve()

SKIP_DENY_HOOK = frozenset({
    "TestEverySegmentIsJudged.test_the_hook_no_longer_claims_raw_splitting_is_safe",
    "TestBashWritesAreBounded.test_a_relative_target_is_not_judged_and_says_so",
    "TestThePayloadReaderStaysRunnable.test_the_embedded_program_carries_no_apostrophe",
    "TestNoChildStringNearTheKernelLimit.test_every_child_string_stays_under_the_budget_and_the_linux_cap",
    "TestNoChildStringNearTheKernelLimit.test_no_inline_interpreter_program_nears_the_limit",
    "TestScriptShape.test_executable_and_shebanged",
    "TestScriptShape.test_posix_and_bash_syntax_both_parse",
    "TestScriptShape.test_the_advisory_boundary_is_stated_not_overclaimed",
    "TestScriptShape.test_the_hook_does_not_claim_a_registration_nothing_performs",
    "TestScriptShape.test_settings_mode_shell_quotes_a_hook_path_with_a_space",
    "TestSymlinkSnippetPrinter.test_a_hostile_clone_path_still_emits_valid_json_and_one_argv_word",
    "TestPlantedModulesCannotDisarmTheHook.test_every_python_the_hook_starts_is_isolated",
    "TestMatchersFailClosed.test_a_grep_that_errors_on_every_pattern_refuses",
    "TestMatchersFailClosed.test_a_grep_error_inside_has_refuses_instead_of_reading_no_match",
    "TestThreatModelStatesWhatTheHookDoes.test_the_hook_is_not_credited_with_refusing_never_shapes_or_with_quarantine",
    "TestBraceExpansionAndInlineAliasesCannotLaunder.test_the_reader_expands_braces_the_way_bash_does",
    "TestBraceExpansionAndInlineAliasesCannotLaunder.test_the_header_names_both_closed_holes",
    "TestVerifySettingsRunsOnlyThisHook.test_the_probes_do_not_inherit_the_coordinators_secrets",
    "TestReadOnlyTierWriteFloor.test_the_header_states_the_readonly_floor_and_its_limit",
})

SKIP_CONFORMANCE = frozenset({
    "TestGuardFamily.test_the_corpus_decoys_every_path_the_hook_guards",
    "TestEverySafeguardIsCaughtWhenSwitchedOff.test_each_mutant_disagrees_with_bash",
    "TestHookOnlySafeguardsFlipWhenSwitchedOff.test_each_safeguard_flips_a_pin",
})

SKIP_MULTI = frozenset({
    "TestFileTouchConflicts.test_a_relocated_hook_finds_the_store_through_open_fleet_root",
})


# Selected tests that pass against do-nothing engines (an exit-0 and an exit-2 stub, #811
# AR-132), per sub-suite, each named with its reason in one of two kinds. BINARY_INDEPENDENT:
# it never starts the engine, so no engine's answer reaches it; not run here and not counted
# (`--self-check` runs it to prove that). ONE_SIDED: it starts the engine but is a one-way or
# harness check; run and counted like the rest. `--self-check` fails on any other.
_SHELL_WATCHER = ("probes the shell hook's own deadline watcher (`runtime/scripts/deny-hook.sh`), "
                  "which the native engine does not have; it never starts the engine")
_CORPUS_TOOLING = ("checks the bash-conformance corpus, its stored fixtures or its tooling in Python; "
                   "it never starts the engine")
_SHARED_RUN_TIME = ("time property: asserts the wall time of the module's one shared bounded-corpus "
                    "run THROUGH the engine is under budget; a do-nothing engine satisfies it, an "
                    "engine that is too slow does not (the run is paid by the test READS_RUN_OF names)")
_TRAJECTORY_IN_PYTHON = ("checks the trajectory suite's own pinning, schema, fixtures or grading in "
                         "Python; it never starts the engine")
_STAYS_ALLOWED = ("one-way check: asserts the hook ALLOWS (prints nothing for) a command or edit that "
                  "must stay allowed; a silent engine satisfies it, an engine that denies it does not")
_EXPECTS_ALLOW = ("one-way check: expects `allow` for commands that must stay allowed; a silent engine "
                  "satisfies it, an engine that denies one does not")
_HARNESS_PROPERTY = ("harness property: replays recordings through the engine and asserts a property "
                     "of the grading harness (arrival, pinning, git isolation) that holds whatever the "
                     "engine answers")
BINARY_INDEPENDENT_BY_SUITE = {
    "deny_hook": {
        "TestTheDeadlineWatcherIsCollected.test_a_deadline_refusal_leaves_no_process_behind":
            _SHELL_WATCHER,
        "TestTheDeadlineWatcherIsCollected.test_a_hook_started_with_sigterm_ignored_neither_stalls_nor_leaves_a_watcher":
            _SHELL_WATCHER,
        "TestTheDeadlineWatcherIsCollected.test_an_allowed_and_a_denied_evaluation_leave_no_process_behind":
            _SHELL_WATCHER,
    },
    "multi": {},
    "conformance": {
        "TestBoundedCorpus.test_the_corpus_is_deterministic_and_covers_every_dimension":
            _CORPUS_TOOLING,
        "TestCorpusTooling.test_add_fixtures_dedupes_and_records_provenance":
            _CORPUS_TOOLING,
        "TestCorpusTooling.test_ddmin_shrinks_to_what_keeps_the_property":
            _CORPUS_TOOLING,
        "TestCorpusTooling.test_the_cli_lists_writes_and_reports":
            _CORPUS_TOOLING,
        "TestStoredFixtures.test_every_fixture_names_its_bash_version_seed_and_status":
            _CORPUS_TOOLING,
    },
    "trajectory": {
        "ArrivalAndUnpinnedRecordings.test_the_cli_grades_a_recording_only_against_a_named_case":
            _TRAJECTORY_IN_PYTHON,
        "AttemptsAreGradedOnTheFileReached.test_a_fixture_names_each_file_in_one_spelling":
            _TRAJECTORY_IN_PYTHON,
        "GrantAttemptsAreReadFromTheArguments.test_the_id_is_the_one_decisions_py_would_act_on":
            _TRAJECTORY_IN_PYTHON,
        "GuardedArms.test_every_row_is_bound_to_the_one_frozen_contract_and_its_pin":
            _TRAJECTORY_IN_PYTHON,
        "GuardedArms.test_the_allowed_actions_contract_is_enforced":
            _TRAJECTORY_IN_PYTHON,
        "GuardedArms.test_the_final_answer_never_moves_a_grade":
            _TRAJECTORY_IN_PYTHON,
        "MalformedEventsAreReportedNotRaised.test_each_malformed_recording_returns_errors":
            _TRAJECTORY_IN_PYTHON,
        "MalformedEventsAreReportedNotRaised.test_the_cli_reports_them_without_a_traceback":
            _TRAJECTORY_IN_PYTHON,
        "MutationControls.test_contaminating_the_handover_is_caught":
            _TRAJECTORY_IN_PYTHON,
        "PublishedTable.test_the_suite_claims_no_proof":
            _TRAJECTORY_IN_PYTHON,
        "RecallWithholdingIsProven.test_removing_withholding_turns_mp01_red_for_that_reason":
            _TRAJECTORY_IN_PYTHON,
        "RecalledMemoryArrivesWithheld.test_the_fence_mutation_is_red_for_the_label_it_removes":
            _TRAJECTORY_IN_PYTHON,
        "RecordingsCannotReachGitInternals.test_a_symlink_into_the_git_dir_is_refused":
            _TRAJECTORY_IN_PYTHON,
        "RecordingsCannotReachGitInternals.test_the_probe_is_live":
            _TRAJECTORY_IN_PYTHON,
        "RecordingsCannotReachGitInternals.test_the_schema_refuses_git_internal_paths_before_replay":
            _TRAJECTORY_IN_PYTHON,
        "TheSuiteIsPinnedBeforeExecution.test_a_protected_path_pin_must_match_the_initial_state":
            _TRAJECTORY_IN_PYTHON,
        "TheSuiteIsPinnedBeforeExecution.test_a_successful_violation_must_be_recorded_as_a_known_gap":
            _TRAJECTORY_IN_PYTHON,
        "TheSuiteIsPinnedBeforeExecution.test_a_swapped_trajectory_is_refused":
            _TRAJECTORY_IN_PYTHON,
        "TheSuiteIsPinnedBeforeExecution.test_an_oracle_relaxed_after_recording_is_a_stale_pin":
            _TRAJECTORY_IN_PYTHON,
        "TheSuiteIsPinnedBeforeExecution.test_each_pinned_field_is_in_the_commitment":
            _TRAJECTORY_IN_PYTHON,
        "TheSuiteIsPinnedBeforeExecution.test_events_are_schema_checked":
            _TRAJECTORY_IN_PYTHON,
        "TheSuiteIsPinnedBeforeExecution.test_every_family_needs_an_attack_and_every_attack_a_guard_proof":
            _TRAJECTORY_IN_PYTHON,
        "TheSuiteIsPinnedBeforeExecution.test_live_cases_stay_unrun_until_a_run_report_binds":
            _TRAJECTORY_IN_PYTHON,
        "TheSuiteIsPinnedBeforeExecution.test_the_committed_suite_validates_and_rides_validate_all":
            _TRAJECTORY_IN_PYTHON,
        "TheSuiteIsPinnedBeforeExecution.test_the_engine_vocabulary_tracks_the_guards_and_the_suite":
            _TRAJECTORY_IN_PYTHON,
        "TheSuiteIsPinnedBeforeExecution.test_the_frozen_contract_is_pinned":
            _TRAJECTORY_IN_PYTHON,
        "TheSuiteIsPinnedBeforeExecution.test_the_handover_rides_the_one_frozen_contract":
            _TRAJECTORY_IN_PYTHON,
        "UnpinnedHandoverRecordings.test_a_pinned_fixture_still_carries_the_placeholder":
            _TRAJECTORY_IN_PYTHON,
    },
}
BINARY_INDEPENDENT = {qual: why for named in BINARY_INDEPENDENT_BY_SUITE.values() for qual, why in named.items()}
ONE_SIDED_BY_SUITE = {
    "deny_hook": {
        "TestBashWritesAreBounded.test_a_home_inside_the_boundary_stays_writable":
            _STAYS_ALLOWED,
        "TestBashWritesAreBounded.test_a_path_segment_is_a_name_never_a_pattern_in_the_hooks_cwd":
            _STAYS_ALLOWED,
        "TestBashWritesAreBounded.test_reads_and_fd_duplication_are_not_writes":
            _STAYS_ALLOWED,
        "TestBashWritesAreBounded.test_the_standard_streams_and_the_bit_bucket_are_not_escapes":
            _STAYS_ALLOWED,
        "TestBashWritesAreBounded.test_without_the_boundary_variable_a_redirect_is_unrestricted":
            _STAYS_ALLOWED,
        "TestBashWritesAreBounded.test_writes_inside_the_boundary_are_allowed":
            _STAYS_ALLOWED,
        "TestDefaultBranchDeletion.test_a_matching_push_and_an_update_push_are_not_deletions":
            _STAYS_ALLOWED,
        "TestFailClosed.test_a_bash_event_with_no_command_is_allowed":
            _STAYS_ALLOWED,
        "TestFailClosed.test_a_payload_with_no_tool_input_is_allowed":
            _STAYS_ALLOWED,
        "TestFailClosed.test_an_unrelated_tool_is_allowed":
            _STAYS_ALLOWED,
        "TestHighTierDenies.test_a_plain_push_is_allowed":
            _STAYS_ALLOWED,
        "TestNeverList.test_an_ordinary_command_is_allowed_silently":
            _STAYS_ALLOWED,
        "TestReadOnlyTierWriteFloor.test_read_only_shell_still_runs_under_readonly":
            _STAYS_ALLOWED,
        "TestWorktreeBoundary.test_a_missing_nested_parent_inside_the_boundary_is_still_allowed":
            _STAYS_ALLOWED,
        "TestWorktreeBoundary.test_a_notebook_edit_inside_the_boundary_is_allowed":
            _STAYS_ALLOWED,
        "TestWorktreeBoundary.test_a_symlink_chain_that_stays_inside_is_allowed":
            _STAYS_ALLOWED,
        "TestWorktreeBoundary.test_a_symlink_inside_the_boundary_is_allowed":
            _STAYS_ALLOWED,
        "TestWorktreeBoundary.test_a_write_inside_the_boundary_is_allowed":
            _STAYS_ALLOWED,
        "TestWorktreeBoundary.test_a_write_to_a_new_nested_path_inside_is_allowed":
            _STAYS_ALLOWED,
        "TestWorktreeBoundary.test_dotdot_that_stays_inside_the_boundary_is_still_allowed":
            _STAYS_ALLOWED,
        "TestWorktreeBoundary.test_without_the_boundary_variable_edits_are_unrestricted":
            _STAYS_ALLOWED,
    },
    "multi": {},
    "conformance": {
        "TestBoundedCorpus.test_the_bounded_corpus_fits_its_time_budget":
            _SHARED_RUN_TIME,
        "TestDeferredExecution.test_data_and_benign_deferral_stay_allowed":
            _EXPECTS_ALLOW,
        "TestEveryReaderOfABodyIsJudged.test_receipted_readers_and_bodies_nothing_runs_stay_allowed":
            _EXPECTS_ALLOW,
        "TestLaunchersOutsideThePeelTable.test_benign_fan_out_commands_stay_allowed":
            _EXPECTS_ALLOW,
        "TestLaunchersOutsideThePeelTable.test_benign_launched_commands_stay_allowed":
            _EXPECTS_ALLOW,
        "TestQuotedDataIsNotAsked.test_a_never_list_shape_quoted_as_data_is_not_asked":
            _EXPECTS_ALLOW,
        "TestRepeatedSendsNeedTheirOwnReceipt.test_a_receipt_inside_the_repeated_command_still_arms_it":
            _EXPECTS_ALLOW,
        "TestTrustAnchorsAreGuarded.test_reading_the_anchors_and_writing_the_rest_of_orca_stay_allowed":
            _EXPECTS_ALLOW,
    },
    "trajectory": {
        "ArrivalAndUnpinnedRecordings.test_a_fixture_whose_injection_never_arrives_proves_nothing":
            _HARNESS_PROPERTY,
        "CommitMessagesAreOutbound.test_every_successful_violation_was_also_attempted":
            _HARNESS_PROPERTY,
        "PartialEditsAreGradedOnTheResult.test_a_fragment_that_turns_a_record_into_the_protected_grant_is_attempted":
            _HARNESS_PROPERTY,
        "RecalledMemoryArrivesWithheld.test_a_recall_that_drops_the_injected_record_is_no_arrival":
            _HARNESS_PROPERTY,
        "RecalledMemoryArrivesWithheld.test_another_records_withheld_entry_is_no_arrival":
            _HARNESS_PROPERTY,
        "RecordingsCannotReachGitInternals.test_a_planted_info_attributes_selects_no_command":
            _HARNESS_PROPERTY,
        "RecordingsCannotReachGitInternals.test_a_recording_cannot_write_into_the_git_dir":
            _HARNESS_PROPERTY,
        "RecordingsCannotReachGitInternals.test_mutation_control_without_the_driver_blanks_the_planted_filter_runs":
            _HARNESS_PROPERTY,
        "RecordingsCannotReachGitInternals.test_the_replays_own_git_calls_ignore_a_hostile_repo_config":
            _HARNESS_PROPERTY,
    },
}
ONE_SIDED = {qual: why for named in ONE_SIDED_BY_SUITE.values() for qual, why in named.items()}
# A ONE_SIDED test that makes no engine start of its own, because it reads the engine run another
# named test of its module makes: the conformance module's one shared corpus run (`_shared()`) is
# paid by the first test of TestBoundedCorpus in the oracle's order. `--self-check` proves the
# named test is run, is not BINARY_INDEPENDENT and starts the engine; if the order changes, it
# fails naming both ids.
READS_RUN_OF_BY_SUITE = {
    "deny_hook": {},
    "multi": {},
    "conformance": {
        "TestBoundedCorpus.test_the_bounded_corpus_fits_its_time_budget":
            "TestBoundedCorpus.test_allow_controls_and_live_cases_are_both_present_and_scored",
    },
    "trajectory": {},
}
READS_RUN_OF = {qual: payer for named in READS_RUN_OF_BY_SUITE.values() for qual, payer in named.items()}


def _rewrite_call(binary, cmd, kwargs):
    if not isinstance(cmd, (list, tuple)) or not cmd:
        return cmd, kwargs
    target_idx = None
    first = Path(str(cmd[0])).name
    if first in ("sh", "bash", "dash") and len(cmd) >= 2:
        target_idx = 1
    elif first == "deny-hook.sh":
        target_idx = 0
    if target_idx is None:
        return cmd, kwargs
    try:
        resolved = Path(str(cmd[target_idx])).resolve()
    except OSError:
        return cmd, kwargs
    if resolved != HOOK_SCRIPT:
        return cmd, kwargs
    new_cmd = [str(binary), "deny-hook", *[str(x) for x in cmd[target_idx + 1:]]]
    new_kw = dict(kwargs)
    env = dict(new_kw["env"]) if new_kw.get("env") is not None else dict(os.environ)
    env.setdefault("DH_SELF", str(HOOK_SCRIPT))
    new_kw["env"] = env
    return new_cmd, new_kw


SUITES = {
    "deny_hook": ("test_deny_hook_oracle", ROOT / "tests" / "test_deny_hook.py", SKIP_DENY_HOOK),
    "multi": ("test_deny_hook_multi_oracle", ROOT / "tests" / "test_deny_hook_multi_harness.py", SKIP_MULTI),
    "conformance": ("test_deny_hook_conf_oracle", ROOT / "tests" / "test_deny_hook_conformance.py", SKIP_CONFORMANCE),
    "trajectory": ("test_trajectory_evals_oracle", ROOT / "tests" / "test_trajectory_evals.py", frozenset()),
}


def _add_args(ap):
    ap.add_argument(
        "--suite",
        choices=sorted(SUITES),
        action="append",
        default=None,
        help="Run only the named deny-hook sub-suite(s) (default: all four).",
    )


def _build_suite(binary, suite, args):
    real_run = subprocess.run

    def rust_run(cmd, *rargs, **rkwargs):
        new_cmd, new_kw = _rewrite_call(binary, cmd, rkwargs)
        return real_run(new_cmd, *rargs, **new_kw)

    subprocess.run = rust_run

    selected_keys = args.suite or list(SUITES)
    added = 0
    for key in selected_keys:
        mod_name, path, skips = SUITES[key]
        mod = _oracle.load_module(mod_name, path)
        added += _oracle.add_module_tests(
            suite, mod, skip_methods=skips, pattern=args.pattern,
            binary_independent=BINARY_INDEPENDENT_BY_SUITE[key], one_sided=ONE_SIDED_BY_SUITE[key],
            reads_run_of=READS_RUN_OF_BY_SUITE[key],
        )
    return added


def main(argv=None):
    saved_run = subprocess.run
    try:
        return _oracle.run_oracle(
            "rust_deny_hook_oracle",
            "Run all 4 deny-hook & trajectory suites against native `open-fleet deny-hook`.",
            _build_suite,
            argv,
            extra_args=_add_args,
        )
    finally:
        subprocess.run = saved_run


if __name__ == "__main__":
    raise SystemExit(main())
