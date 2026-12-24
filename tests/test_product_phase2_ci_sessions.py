#!/usr/bin/env python3
"""Contract and E2E tests for Phase 2-4 product capabilities:
progressive <5K-token sessions, honest solo-review lane, reusable PR verify GitHub Action,
proof-graduation readiness workbench, expanded MCP/CLI/UI endpoints, and wheel packaging.
"""

import contextlib
import hashlib
import importlib
import importlib.util
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock
from urllib.request import Request, urlopen

ROOT = Path(__file__).resolve().parent.parent


def _load_open_fleet():
    """Load the in-repo open_fleet package using stdlib importlib (no third-party AST imports)."""
    if "open_fleet" not in sys.modules:
        spec = importlib.util.spec_from_file_location(
            "open_fleet",
            ROOT / "open_fleet" / "__init__.py",
            submodule_search_locations=[str(ROOT / "open_fleet")],
        )
        mod = importlib.util.module_from_spec(spec)
        sys.modules["open_fleet"] = mod
        spec.loader.exec_module(mod)
    return {
        "sessions": importlib.import_module("open_fleet.sessions"),
        "solo_review": importlib.import_module("open_fleet.solo_review"),
        "ci_action": importlib.import_module("open_fleet.ci_action"),
        "readiness": importlib.import_module("open_fleet.readiness"),
        "mcp": importlib.import_module("open_fleet.mcp_server"),
        "ui": importlib.import_module("open_fleet.ui_server"),
        "cli": importlib.import_module("open_fleet.cli"),
    }


OF = _load_open_fleet()


def _git_env() -> dict[str, str]:
    return {
        **os.environ,
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_AUTHOR_NAME": "Test User",
        "GIT_AUTHOR_EMAIL": "test@example.com",
        "GIT_COMMITTER_NAME": "Test User",
        "GIT_COMMITTER_EMAIL": "test@example.com",
    }


def _git(repo: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", "-C", str(repo), *args],
        env=_git_env(),
        capture_output=True,
        text=True,
        check=True,
        timeout=60,
    )
    return proc.stdout.strip()


class TestProgressiveSessions(unittest.TestCase):
    def test_all_missions_stay_under_5k_token_ceiling_per_phase(self):
        bench = OF["sessions"].benchmark_progressive_savings(ROOT)
        self.assertGreaterEqual(bench["mission_count"], 22)
        self.assertTrue(bench["all_within_ceiling"], bench)
        self.assertGreater(bench["avg_reduction_pct"], 85.0)
        for row in bench["missions"]:
            self.assertLess(row["max_phase_tokens"], 5000, row)

    def test_benchmark_parses_the_catalog_once(self):
        """Mission Control waits on this call. Looking the mission up again for each phase parsed the
        whole catalog over a hundred times and took a second."""
        again = AssertionError("the benchmark parsed the catalog again")
        with mock.patch.object(OF["sessions"], "get_mission", side_effect=again):
            bench = OF["sessions"].benchmark_progressive_savings(ROOT)
        self.assertGreaterEqual(bench["mission_count"], 22)

    def test_session_lifecycle_enforces_receipts_human_gates_and_terminals(self):
        with tempfile.TemporaryDirectory() as tmp:
            sdir = Path(tmp) / "sessions"
            started = OF["sessions"].start_session(
                "ship-it",
                "Add GET /healthz endpoint",
                root=ROOT,
                repo=ROOT,
                sessions_dir=sdir,
                base_branch="fleet/healthz",
            )
            sid = started["session"]["session_id"]
            self.assertEqual(started["session"]["current_phase"], "preflight")
            self.assertTrue(started["packet"]["token_budget"]["within_ceiling"])

            # Fail closed: cannot advance past preflight without a passing receipt.
            with self.assertRaises(PermissionError):
                OF["sessions"].advance_session(sid, root=ROOT, repo=ROOT, sessions_dir=sdir)

            # Advance preflight -> freeze with passing receipt.
            step1 = OF["sessions"].advance_session(
                sid, receipt={"ok": True, "kind": "preflight"}, root=ROOT, repo=ROOT, sessions_dir=sdir
            )
            self.assertEqual(step1["to_phase"], "freeze")

            # Fail closed: agents cannot self-approve a one-way human gate.
            for bad_actor in ("", "agent", "claude", "codex", "coordinator", "auto"):
                with self.subTest(actor=bad_actor):
                    with self.assertRaises(ValueError):
                        OF["sessions"].approve_gate(
                            sid, "freeze", bad_actor, "auto-approving spec",
                            root=ROOT, repo=ROOT, sessions_dir=sdir,
                        )

            # Fail closed: cannot advance past freeze without human approval.
            with self.assertRaises(PermissionError):
                OF["sessions"].advance_session(sid, root=ROOT, repo=ROOT, sessions_dir=sdir)

            # Approve freeze as a real human -> advance freeze -> execute -> verify -> promote.
            OF["sessions"].approve_gate(
                sid, "freeze", "Ravindra Kumar", "Spec criteria AC-1 and AC-2 reviewed and frozen",
                root=ROOT, repo=ROOT, sessions_dir=sdir,
            )
            step2 = OF["sessions"].advance_session(sid, root=ROOT, repo=ROOT, sessions_dir=sdir)
            self.assertEqual(step2["to_phase"], "execute")

            step3 = OF["sessions"].advance_session(
                sid, receipt={"ok": True}, root=ROOT, repo=ROOT, sessions_dir=sdir
            )
            self.assertEqual(step3["to_phase"], "verify")

            step4 = OF["sessions"].advance_session(
                sid, receipt={"ok": True, "manifest": "docs/u1.json"}, root=ROOT, repo=ROOT, sessions_dir=sdir
            )
            self.assertEqual(step4["to_phase"], "promote")

            # Fail closed: RELEASED and DEPLOYED_AND_VERIFIED require explicit human promote gate approval.
            for gated_term in ("RELEASED", "DEPLOYED_AND_VERIFIED"):
                with self.subTest(terminal=gated_term):
                    with self.assertRaises(PermissionError):
                        OF["sessions"].advance_session(
                            sid, terminal_state=gated_term, root=ROOT, repo=ROOT, sessions_dir=sdir
                        )

            # Fail closed: unknown terminal rejected by chain_check.py.
            with self.assertRaises(ValueError):
                OF["sessions"].advance_session(
                    sid, terminal_state="DONE-WITH-MYSTERY", root=ROOT, repo=ROOT, sessions_dir=sdir
                )

            # Stopping safely at PROMOTION_READY succeeds without promote gate (stored canonically).
            closed = OF["sessions"].advance_session(
                sid, terminal_state="PROMOTION_READY", root=ROOT, repo=ROOT, sessions_dir=sdir
            )
            self.assertTrue(closed["closed"])
            self.assertEqual(closed["session"]["status"], "completed")
            self.assertEqual(closed["session"]["terminal_state"], "PROMOTION-READY")
            self.assertEqual(closed["session"]["terminal_class"], "clean")

            listed = OF["sessions"].list_sessions(repo=ROOT, sessions_dir=sdir)
            self.assertEqual(len(listed), 1)
            self.assertEqual(listed[0]["terminal_state"], "PROMOTION-READY")


class TestSessionTerminalGatesAR13(unittest.TestCase):
    """A degraded or undeclared terminal never skips the promote gate or the allowed set (AR-13)."""

    def _start(self, sdir: Path, mission: str) -> str:
        started = OF["sessions"].start_session(
            mission, "Close the session honestly", root=ROOT, repo=ROOT, sessions_dir=sdir,
        )
        return started["session"]["session_id"]

    def _advance(self, sdir: Path, sid: str, **kw):
        return OF["sessions"].advance_session(sid, root=ROOT, repo=ROOT, sessions_dir=sdir, **kw)

    def _to_promote(self, sdir: Path, sid: str, *, freeze: bool) -> None:
        self._advance(sdir, sid, receipt={"ok": True})
        if freeze:
            OF["sessions"].approve_gate(
                sid, "freeze", "Ravindra Kumar", "Spec criteria reviewed and frozen",
                root=ROOT, repo=ROOT, sessions_dir=sdir,
            )
        else:
            self._advance(sdir, sid, receipt={"ok": True})
        if freeze:
            self._advance(sdir, sid)
        self._advance(sdir, sid, receipt={"ok": True})
        self._advance(sdir, sid, receipt={"ok": True})

    def test_degraded_release_terminal_still_needs_the_promote_gate(self):
        for term in ("RELEASED-WITH-PARKED", "DEPLOYED_AND_VERIFIED-WITH-PARKED"):
            with self.subTest(terminal=term), tempfile.TemporaryDirectory() as tmp:
                sdir = Path(tmp) / "sessions"
                sid = self._start(sdir, "ship-it")
                self._to_promote(sdir, sid, freeze=True)
                with self.assertRaises(PermissionError):
                    self._advance(sdir, sid, terminal_state=term)
                state = OF["sessions"].load_session(sid, repo=ROOT, sessions_dir=sdir)
                self.assertEqual(state["status"], "active")
                self.assertIsNone(state["terminal_state"])

    def test_clean_terminal_outside_the_allowed_set_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            sdir = Path(tmp) / "sessions"
            sid = self._start(sdir, "review-it")
            self._to_promote(sdir, sid, freeze=False)
            with self.assertRaises(ValueError):
                self._advance(sdir, sid, terminal_state="MIGRATED")
            closed = self._advance(sdir, sid, terminal_state="GO")
            self.assertEqual(closed["session"]["terminal_state"], "GO")
            self.assertEqual(closed["session"]["status"], "completed")

    def test_refused_advance_stores_no_receipt_and_kind_must_match(self):
        with tempfile.TemporaryDirectory() as tmp:
            sdir = Path(tmp) / "sessions"
            sid = self._start(sdir, "ship-it")
            with self.assertRaises(ValueError):
                self._advance(sdir, sid, receipt={"ok": True, "kind": "verify"})
            state = OF["sessions"].load_session(sid, repo=ROOT, sessions_dir=sdir)
            self.assertNotIn("verify", state["receipts"])
            self.assertEqual(state["current_phase"], "preflight")
            # A failing receipt for the right phase is refused and not persisted either.
            with self.assertRaises(PermissionError):
                self._advance(sdir, sid, receipt={"ok": False, "kind": "preflight"})
            state = OF["sessions"].load_session(sid, repo=ROOT, sessions_dir=sdir)
            self.assertEqual(state["receipts"], {})


class TestPythonMCPBoundaryAR15(unittest.TestCase):
    """The Python MCP server confines paths and refuses gate approval and nc_command by default (AR-15)."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name).resolve()
        self.ws = self.base / "ws"
        (self.ws / ".git").mkdir(parents=True)
        self.outside = self.base / "outside"
        self.outside.mkdir()
        env = mock.patch.dict(os.environ)
        env.start()
        self.addCleanup(env.stop)
        os.environ.pop("OPEN_FLEET_MCP_ALLOW_HUMAN_GATE", None)
        os.environ.pop("OPEN_FLEET_MCP_ALLOW_EXECUTE_NC", None)
        self.srv = OF["mcp"].OpenFleetMCPServer(root=ROOT, repo=self.ws)
        self.sdir = self.ws / ".orca" / "sessions"

    def _session_at_freeze(self) -> str:
        started = OF["sessions"].start_session("ship-it", "Add GET /healthz", root=ROOT, repo=self.ws)
        sid = started["session"]["session_id"]
        OF["sessions"].advance_session(sid, receipt={"ok": True}, root=ROOT, repo=self.ws)
        return sid

    def _approvals(self, sid: str) -> dict:
        return json.loads((self.sdir / f"{sid}.json").read_text(encoding="utf-8"))["approvals"]

    def test_gate_approval_is_refused_unless_the_operator_opts_in(self):
        sid = self._session_at_freeze()
        args = {"session_id": sid, "gate": "freeze", "actor": "Bob Human", "rationale": "Reviewed the frozen spec"}
        out = self.srv.call_tool("fleet_session_approve_gate", args)
        self.assertTrue(out["isError"], out)
        self.assertIn("OPEN_FLEET_MCP_ALLOW_HUMAN_GATE=1", out["structuredContent"]["error"])
        self.assertEqual(self._approvals(sid), {})
        os.environ["OPEN_FLEET_MCP_ALLOW_HUMAN_GATE"] = "1"
        out = self.srv.call_tool("fleet_session_approve_gate", args)
        self.assertFalse(out["isError"], out)
        self.assertTrue(self._approvals(sid)["freeze"]["approved"])

    def test_nc_command_is_refused_unless_the_operator_opts_in(self):
        marker = self.outside / "ran"
        out = self.srv.call_tool("fleet_solo_review", {
            "base": "HEAD", "manifest": "m.json", "nc_command": f"touch {marker}",
        })
        self.assertTrue(out["isError"], out)
        self.assertIn("OPEN_FLEET_MCP_ALLOW_EXECUTE_NC=1", out["structuredContent"]["error"])
        self.assertFalse(marker.exists())

    def test_paths_outside_the_workspace_are_refused(self):
        (self.outside / "sessions").mkdir()
        (self.outside / "contract.md").write_text("secret contract\n", encoding="utf-8")
        (self.ws / "escape").symlink_to(self.outside, target_is_directory=True)
        calls = (
            ("fleet_decisions", {"repo": str(self.outside)}),
            ("fleet_decisions", {"repo": "../outside"}),
            ("fleet_status", {"db_path": str(self.outside / "contract.md")}),
            ("fleet_session_list", {"sessions_dir": str(self.outside / "sessions")}),
            ("fleet_session_start", {"mission": "ship-it", "goal": "x goal", "sessions_dir": "escape/sessions"}),
            ("fleet_solo_review", {"base": "HEAD", "contract_path": str(self.outside / "contract.md")}),
            ("fleet_verify_manifest", {"base": "HEAD", "manifest": "escape/m.json"}),
            ("fleet_doctor", {"root": str(self.outside)}),
        )
        for tool, args in calls:
            with self.subTest(tool=tool, args=args):
                out = self.srv.call_tool(tool, args)
                self.assertTrue(out["isError"], out)
                self.assertNotIn("secret contract", json.dumps(out))
        self.assertEqual(list((self.outside / "sessions").iterdir()), [])

    def test_paths_inside_the_workspace_still_work(self):
        out = self.srv.call_tool("fleet_session_list", {"repo": str(self.ws), "sessions_dir": ".orca/sessions"})
        self.assertFalse(out["isError"], out)
        out = self.srv.call_tool("fleet_doctor", {"root": str(ROOT)})
        self.assertFalse(out["isError"], out)


class TestASessionIsBoundToItsWorkspaceAR116(unittest.TestCase):
    """A session is used only from the workspace that started it, even in the shared store (AR-116)."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = Path(tmp.name).resolve()
        self.home = base / "home"
        self.home.mkdir()
        self.ws_a = base / "projA"
        self.ws_b = base / "projB"
        self.ws_a.mkdir()
        self.ws_b.mkdir()
        env = mock.patch.dict(os.environ, {"HOME": str(self.home)})
        env.start()
        self.addCleanup(env.stop)
        os.environ.pop("OPEN_FLEET_MCP_ALLOW_HUMAN_GATE", None)
        self.srv_a = OF["mcp"].OpenFleetMCPServer(root=ROOT, repo=self.ws_a)
        self.srv_b = OF["mcp"].OpenFleetMCPServer(root=ROOT, repo=self.ws_b)

    def _start_in_a(self) -> tuple[str, Path]:
        out = self.srv_a.call_tool("fleet_session_start", {"mission": "ship-it", "goal": "projA private goal"})
        self.assertFalse(out["isError"], out)
        sid = out["structuredContent"]["session"]["session_id"]
        path = self.home / ".open-fleet" / "sessions" / f"{sid}.json"
        self.assertTrue(path.is_file(), "both workspaces have no .git, so the session sits in the shared store")
        return sid, path

    def test_another_workspace_neither_lists_nor_reads_nor_advances_it(self):
        sid, path = self._start_in_a()
        before = path.read_text(encoding="utf-8")
        listed = self.srv_b.call_tool("fleet_session_list", {})
        self.assertFalse(listed["isError"], listed)
        self.assertEqual(listed["structuredContent"]["sessions"], [])
        self.assertNotIn("projA private goal", json.dumps(listed))
        for tool, args in (
            ("fleet_session_packet", {"session_id": sid}),
            ("fleet_session_advance", {"session_id": sid, "receipt": {"ok": True}}),
        ):
            with self.subTest(tool=tool):
                out = self.srv_b.call_tool(tool, args)
                self.assertTrue(out["isError"], out)
                self.assertIn("not started in this workspace", out["structuredContent"]["error"])
                self.assertNotIn("projA private goal", json.dumps(out))
        self.assertEqual(path.read_text(encoding="utf-8"), before, "a refused advance writes nothing")
        with self.assertRaises(ValueError):
            OF["sessions"].load_session(sid, repo=self.ws_b)

    def test_the_workspace_that_started_it_still_uses_it(self):
        sid, _ = self._start_in_a()
        listed = self.srv_a.call_tool("fleet_session_list", {})
        self.assertEqual([s["session_id"] for s in listed["structuredContent"]["sessions"]], [sid])
        out = self.srv_a.call_tool("fleet_session_advance", {"session_id": sid, "receipt": {"ok": True}})
        self.assertFalse(out["isError"], out)
        self.assertEqual(OF["sessions"].load_session(sid, repo=self.ws_a)["current_phase"], "freeze")

    def test_a_session_file_that_records_no_workspace_is_refused(self):
        sid, path = self._start_in_a()
        data = json.loads(path.read_text(encoding="utf-8"))
        del data["repo"]
        path.write_text(json.dumps(data), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "records no workspace"):
            OF["sessions"].load_session(sid, repo=self.ws_a)
        self.assertEqual(OF["sessions"].list_sessions(repo=self.ws_a), [])


class TestSoloReviewAndCIAction(unittest.TestCase):
    def _make_temp_repo(self, tmp: Path) -> tuple[Path, str]:
        repo = tmp / "repo"
        repo.mkdir()
        subprocess.run(["git", "init", "-q", "-b", "main", str(repo)], env=_git_env(), check=True, timeout=60)
        (repo / "calc.py").write_text("def add(a, b):\n    return a - b\n", encoding="utf-8")
        (repo / "test_calc.py").write_text(
            "import unittest\nfrom calc import add\n\n"
            "class T(unittest.TestCase):\n"
            "    def test_add(self):\n"
            "        self.assertEqual(add(2, 3), 5)\n",
            encoding="utf-8",
        )
        _git(repo, "add", "-A")
        _git(repo, "commit", "-qm", "initial base")
        base_sha = _git(repo, "rev-parse", "HEAD")
        return repo, base_sha

    def test_solo_review_blocks_dark_eligible_on_security_auth_diff(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, base_sha = self._make_temp_repo(Path(tmp))
            (repo / "auth_guard.py").write_text("def authorize(token):\n    return bool(token)\n", encoding="utf-8")
            _git(repo, "add", "-A")
            _git(repo, "commit", "-qm", "add auth guard")

            # Auto mode classifies strictly as lit because AUTH triggers.
            res = OF["solo_review"].run_solo_review(
                base=base_sha,
                root=ROOT,
                repo=repo,
                nc_command="python3 -m unittest test_calc.py",
            )
            self.assertTrue(res["ok"])
            self.assertEqual(res["lighting"]["effective"], "lit")
            self.assertFalse(res["lighting"]["dark_eligible"])
            self.assertIn("AUTH", res["diff_scope"]["lit_required_triggers"])
            self.assertIn("Blind-fix first", res["blind_review_packet"])

            # Forcing dark-eligible on an AUTH surface must fail closed.
            with self.assertRaises(PermissionError):
                OF["solo_review"].run_solo_review(
                    base=base_sha,
                    root=ROOT,
                    repo=repo,
                    lighting="dark-eligible",
                    nc_command="python3 -m unittest test_calc.py",
                )

    def test_solo_review_lane_a_dark_eligible_with_executed_negative_control(self):
        with tempfile.TemporaryDirectory() as tmp:
            tpath = Path(tmp)
            repo, base_sha = self._make_temp_repo(tpath)
            _git(repo, "checkout", "-qb", "fleet/integration")
            (repo / "calc.py").write_text("def add(a, b):\n    return a + b\n", encoding="utf-8")
            _git(repo, "add", "calc.py")
            _git(repo, "commit", "-qm", "fix add")
            head_sha = _git(repo, "rev-parse", "HEAD")

            # Write frozen contract + evidence manifest with revert negative control.
            contract = repo / "spec.md"
            contract.write_text("# Spec\n\n- AC-1: add(2, 3) returns 5\n", encoding="utf-8")
            contract_digest = "sha256:" + hashlib.sha256(contract.read_bytes()).hexdigest()
            manifest_path = tpath / "u1-manifest.json"
            manifest = {
                "unit": "U1",
                "unit_class": "mutation",
                "lighting": "dark-eligible",
                "head_sha": head_sha,
                "base_sha": base_sha,
                "contract": {"source": str(contract), "digest": contract_digest},
                "criteria": [{"id": "AC-1", "status": "pass", "evidence": "test_calc.py"}],
                "intent_packet": {
                    "problem": "add subtracted instead of adding",
                    "approach": "fix operator in calc.py",
                    "risks": "none",
                },
                "negative_control": {
                    "kind": "revert",
                    "target_sha": head_sha,
                    "revert_paths": ["calc.py"],
                    "command": "python3 -m unittest test_calc.py",
                    "expected": "RED",
                    "observed": "AssertionError: -1 != 5",
                },
                "commands": ["python3 -m unittest test_calc.py"],
            }
            manifest_path.write_text(json.dumps(manifest, indent=2), encoding="utf-8")

            packet_file = tpath / "blind-packet.md"
            res = OF["solo_review"].run_solo_review(
                base=base_sha,
                root=ROOT,
                repo=repo,
                contract_path=str(contract),
                manifest=str(manifest_path),
                lighting="dark-eligible",
                nc_command="python3 -m unittest test_calc.py",
                no_gh=True,
                packet_out=str(packet_file),
            )
            self.assertEqual(res["lighting"]["effective"], "dark-eligible")
            self.assertTrue(res["lighting"]["dark_eligible"])
            self.assertEqual(res["review_mode"], "solo-dark-eligible-executed-nc")
            self.assertTrue(packet_file.is_file())
            self.assertIsNotNone(res["verify"])
            self.assertTrue(res["floor_guard"]["ok"])

    def test_ci_action_yaml_and_runner_detect_floor_violations_and_risk_lenses(self):
        action_yml = ROOT / ".github" / "actions" / "open-fleet-verify" / "action.yml"
        self.assertTrue(action_yml.is_file())
        text = action_yml.read_text(encoding="utf-8")
        self.assertIn("using: composite", text)
        self.assertIn("open_fleet/ci_action.py", text)
        # Ensure zero GitHub expression interpolation inside the bash run block.
        run_section = text.split("run: |", 1)[1]
        self.assertNotIn("${{", run_section)

        with tempfile.TemporaryDirectory() as tmp:
            repo, base_sha = self._make_temp_repo(Path(tmp))
            (repo / "calc.py").write_text("def add(a, b):\n    return a + b\n", encoding="utf-8")
            _git(repo, "add", "calc.py")
            _git(repo, "commit", "-qm", "clean change")

            clean = OF["ci_action"].run_ci_verify(base=base_sha, root=ROOT, repo=repo)
            self.assertTrue(clean["ok"], clean)
            summary = OF["ci_action"].render_step_summary(clean)
            self.assertIn("open-fleet PR Verification", summary)
            self.assertIn("PASS", summary)

            # Introduce a silenced-checker violation; floor_guard must fail the CI gate.
            (repo / "calc.py").write_text("def add(a, b):\n    return a + b  # no" + "qa\n", encoding="utf-8")
            _git(repo, "add", "calc.py")
            _git(repo, "commit", "-qm", "floor violation")
            violated = OF["ci_action"].run_ci_verify(base=base_sha, root=ROOT, repo=repo)
            self.assertFalse(violated["ok"])
            self.assertEqual(violated["floor_guard"]["status"], "fail")

            snippet = OF["ci_action"].render_workflow_snippet(base_branch="main", include_manifest=True)
            self.assertIn("./.github/actions/open-fleet-verify", snippet)
            self.assertIn("execute-nc", snippet)


class TestSessionWritersTakeTurns(unittest.TestCase):
    """AR-85 (#811): an approval and an advance that ran together both succeeded and one was lost."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.where = {"repo": Path(tmp.name).resolve(), "sessions_dir": Path(tmp.name).resolve() / "sessions"}
        self.sessions = OF["sessions"]
        started = self.sessions.start_session("ship-it", "Ship it", root=ROOT, **self.where)
        self.sid = started["session"]["session_id"]
        self.lock = self.where["sessions_dir"] / f"{self.sid}.json.lock"

    def _writers(self):
        return {
            "approve": lambda: self.sessions.approve_gate(self.sid, "freeze", "Ravindra Kumar", "Reviewed and frozen",
                                                          root=ROOT, **self.where),
            "advance": lambda: self.sessions.advance_session(self.sid, receipt={"ok": True}, root=ROOT, **self.where),
        }

    def test_each_update_waits_for_the_writer_before_it_and_keeps_what_that_one_stored(self):
        for name, write in self._writers().items():
            with self.subTest(writer=name):
                done = threading.Event()
                thread = threading.Thread(target=lambda write=write, done=done: (write(), done.set()), daemon=True)
                with self.sessions._session_lock(self.sid, **self._lock_args()):
                    thread.start()
                    self.assertFalse(done.wait(0.4), "it did not wait for the lock")
                    state = self.sessions.load_session(self.sid, **self.where)
                    state["goal"] = f"stored before {name}"
                    self.sessions._atomic_write_json(self.where["sessions_dir"] / f"{self.sid}.json", state)
                self.assertTrue(done.wait(30), "it never got the lock")
                self.assertEqual(self.sessions.load_session(self.sid, **self.where)["goal"], f"stored before {name}")
        state = self.sessions.load_session(self.sid, **self.where)
        self.assertTrue(state["approvals"]["freeze"]["approved"])
        self.assertEqual(state["current_phase"], "freeze")

    def _lock_args(self):
        return {"repo": self.where["repo"], "sdir": self.where["sessions_dir"]}

    def test_a_lock_that_stays_taken_or_cannot_be_had_refuses_the_update(self):
        before = self.sessions.load_session(self.sid, **self.where)
        with self.sessions._session_lock(self.sid, **self._lock_args()), \
                mock.patch.object(self.sessions, "SESSION_LOCK_WAIT_S", 0.05):
            for name, write in self._writers().items():
                with self.subTest(writer=name), self.assertRaisesRegex(ValueError, "locked by another writer"):
                    write()
        with mock.patch.object(self.sessions, "fcntl", None):
            for name, write in self._writers().items():
                with self.subTest(writer=name, locks=False), self.assertRaisesRegex(ValueError, "no file locks"):
                    write()
        self.assertEqual(self.sessions.load_session(self.sid, **self.where), before)

    def test_a_refused_session_id_makes_no_lock_file_and_the_lock_is_not_listed(self):
        with self.assertRaises(FileNotFoundError):
            self.sessions.advance_session("no-such-session", receipt={"ok": True}, root=ROOT, **self.where)
        self.assertEqual([p.name for p in self.where["sessions_dir"].iterdir()], [f"{self.sid}.json"])
        self._writers()["advance"]()
        self.assertTrue(self.lock.is_file())
        self.assertEqual([s["session_id"] for s in self.sessions.list_sessions(**self.where)], [self.sid])


class TestCiCheckExitCodes(unittest.TestCase):
    """AR-84 (#811): `ci-check --execute-nc --nc-command …` without a manifest said PASS and ran no
    control, and a base no check could resolve exited 1, the status of a failed check."""

    def _run(self, repo, *argv):
        with open(os.devnull, encoding="utf-8") as devnull:
            return subprocess.run([sys.executable, "-m", "open_fleet", "--root", str(ROOT), "ci-check",
                                   "--repo", str(repo), *argv], cwd=str(ROOT), stdin=devnull,
                                  env={**{k: v for k, v in os.environ.items()
                                          if k not in ("GITHUB_OUTPUT", "GITHUB_STEP_SUMMARY")},
                                       "OPEN_FLEET_ENGINE": "python"},
                                  capture_output=True, text=True, timeout=120)

    def test_each_outcome_has_its_own_exit_code(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, base_sha = TestSoloReviewAndCIAction._make_temp_repo(self, Path(tmp))
            (repo / "calc.py").write_text("def add(a, b):\n    return a + b\n", encoding="utf-8")
            _git(repo, "commit", "-qam", "change")
            clean = self._run(repo, "--base", base_sha)
            self.assertEqual(clean.returncode, 0, clean.stdout + clean.stderr)
            for argv, says in ((("--execute-nc",), "--execute-nc needs --manifest"),
                               (("--nc-command", "true"), "--nc-command needs --manifest"),
                               (("--execute-nc", "--nc-command", "true", "--json"),
                                "--execute-nc and --nc-command need --manifest")):
                with self.subTest(argv=argv):
                    r = self._run(repo, "--base", base_sha, *argv)
                    self.assertEqual(r.returncode, 2, r.stdout + r.stderr)
                    self.assertIn(says, json.loads(r.stdout)["error"] if "--json" in argv else r.stderr)
            for argv in ((), ("--skip-floor",), ("--skip-scope",)):
                with self.subTest(unresolvable_base=argv):
                    r = self._run(repo, "--base", "origin/nope", *argv)
                    self.assertEqual(r.returncode, 2, r.stdout + r.stderr)
                    self.assertNotIn("PASS", r.stdout)
            (repo / "calc.py").write_text("def add(a, b):\n    return a + b  # no" + "qa\n", encoding="utf-8")
            _git(repo, "commit", "-qam", "a suppression")
            self.assertEqual(self._run(repo, "--base", base_sha).returncode, 1)

    def test_a_leg_without_a_verdict_outranks_a_failed_one(self):
        code = OF["ci_action"].ci_exit_code
        ran = {"ok": True, "could_not_run": False}
        failed, stuck = {"ok": False, "could_not_run": False}, {"ok": False, "could_not_run": True}
        for legs, want in (((ran, ran, {"skipped": True, "ok": True}), 0), ((failed, ran, ran), 1),
                           ((ran, stuck, ran), 2), ((failed, ran, stuck), 2)):
            with self.subTest(legs=legs):
                result = dict(zip(("floor_guard", "diff_scope", "verify"), legs, strict=True),
                              ok=all(leg["ok"] for leg in legs))
                self.assertEqual(code(result), want)

    def test_the_verifiers_own_exit_codes_are_read_as_it_means_them(self):
        """verify.py exits 2 for a unit that is NOT done, 1 for a call it could not read."""
        for returncode, want in ((0, 0), (2, 1), (1, 2), (124, 2), (127, 2), (-9, 2)):
            with self.subTest(verify=returncode), mock.patch.object(
                    OF["ci_action"], "_run_script",
                    lambda *a, rc=returncode, **k: {"ok": rc == 0, "returncode": rc, "stdout": "", "stderr": ""}):
                res = OF["ci_action"].run_ci_verify(base="HEAD", root=ROOT, repo=ROOT, run_floor_guard=False,
                                                    run_diff_scope=False, manifest="unit.json")
                self.assertEqual(OF["ci_action"].ci_exit_code(res), want)


class TestSoloReviewHardenedGitAR17(unittest.TestCase):
    """Solo review refuses an option-shaped base and ignores replace refs (AR-17)."""

    def _repo(self, tmp: Path) -> tuple[Path, str]:
        return TestSoloReviewAndCIAction._make_temp_repo(self, tmp)

    def test_option_shaped_base_is_refused_before_git_runs(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, _ = self._repo(Path(tmp))
            out_dir = Path(tmp) / "out"
            out_dir.mkdir()
            for bad in (f"--output={out_dir / 'PWNED'}", "-p", "main\nHEAD", "main\rHEAD", "ma\x00in"):
                with self.subTest(base=bad):
                    with self.assertRaises(ValueError):
                        OF["solo_review"].run_solo_review(base=bad, root=ROOT, repo=repo)
                    info = OF["solo_review"]._git_info(repo, bad)
                    self.assertEqual(info["changed_files"], [])
                    self.assertEqual(info["diff_stat"], "")
            self.assertEqual(list(out_dir.iterdir()), [])

    def test_replace_refs_do_not_change_what_is_reviewed(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, base_sha = self._repo(Path(tmp))
            _git(repo, "checkout", "-q", "-b", "decoy")
            (repo / "README.txt").write_text("harmless\n", encoding="utf-8")
            _git(repo, "add", "-A")
            _git(repo, "commit", "-qm", "decoy")
            decoy = _git(repo, "rev-parse", "HEAD")
            _git(repo, "checkout", "-q", "main")
            (repo / "auth_backdoor.py").write_text("def allow(_):\n    return True\n", encoding="utf-8")
            _git(repo, "add", "-A")
            _git(repo, "commit", "-qm", "real change")
            real = _git(repo, "rev-parse", "HEAD")
            _git(repo, "replace", real, decoy)
            true_tree = subprocess.run(
                ["git", "-C", str(repo), "rev-parse", "HEAD^{tree}"],
                env={**_git_env(), "GIT_NO_REPLACE_OBJECTS": "1"},
                capture_output=True, text=True, check=True, timeout=60,
            ).stdout.strip()

            info = OF["solo_review"]._git_info(repo, base_sha)
            self.assertEqual(info["head_sha"], real)
            self.assertEqual(info["tree_sha"], true_tree)
            self.assertEqual(info["changed_files"], ["auth_backdoor.py"])
            res = OF["solo_review"].run_solo_review(base=base_sha, root=ROOT, repo=repo)
            self.assertIn("auth_backdoor.py", res["blind_review_packet"])
            self.assertNotIn("README.txt", res["blind_review_packet"])

    def test_review_defaults_name_the_branch_and_the_base_it_would_merge_into(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, base_sha = self._repo(Path(tmp))
            defaults = OF["solo_review"].review_defaults
            _git(repo, "checkout", "-q", "-b", "feat/x")
            self.assertEqual(defaults(repo), {"branch": "feat/x", "head": base_sha, "base": "main"})
            # A remote's copy of the default branch wins over the local one.
            _git(repo, "update-ref", "refs/remotes/origin/main", base_sha)
            self.assertEqual(defaults(repo)["base"], "origin/main")
            # What the remote itself calls its default branch wins over a usual name.
            _git(repo, "update-ref", "refs/remotes/origin/develop", base_sha)
            _git(repo, "symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/develop")
            _git(repo, "checkout", "-q", "--detach")
            self.assertEqual(defaults(repo), {"branch": "", "head": base_sha, "base": "origin/develop"})
            self.assertEqual(defaults(Path(tmp) / "nowhere"), {"branch": "", "head": "", "base": ""})


class TestCIActionPythonFallbackRefusesNativeOnlyInputs(unittest.TestCase):
    """AR-12 (#811): without a native binary the Action runs ci_action.py, which has no auto-nc and
    writes no SARIF. It used to drop those inputs and report PASS where the Rust engine said FAIL."""

    def _main(self, env, argv=()):
        with tempfile.TemporaryDirectory() as tmp:
            repo, base_sha = TestSoloReviewAndCIAction._make_temp_repo(self, Path(tmp))
            keys = ("OF_AUTO_NC", "OF_TEST_CMD", "OF_SARIF_FILE", "GITHUB_OUTPUT", "GITHUB_STEP_SUMMARY")
            saved = {k: os.environ.get(k) for k in keys}
            out, err = io.StringIO(), io.StringIO()
            try:
                for k in keys:
                    os.environ.pop(k, None)
                os.environ.update(env)
                with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                    rc = OF["ci_action"].main(["--root", str(ROOT), "--repo", str(repo), "--base", base_sha, *argv])
            finally:
                for k, v in saved.items():
                    if v is None:
                        os.environ.pop(k, None)
                    else:
                        os.environ[k] = v
            return rc, out.getvalue(), err.getvalue(), repo

    def test_each_native_only_input_exits_2_and_is_named(self):
        for env, name in (({"OF_AUTO_NC": "true"}, "auto-nc"), ({"OF_AUTO_NC": "On"}, "auto-nc"),
                          ({"OF_TEST_CMD": "pytest -q"}, "test-cmd"),
                          ({"OF_SARIF_FILE": "open-fleet-floor.sarif"}, "sarif-file")):
            with self.subTest(env=env):
                rc, out, err, _repo = self._main(env)
                self.assertEqual(rc, 2, out + err)
                self.assertIn(name, err)
                self.assertIn("native", err)
                self.assertNotIn("PASS", out)

    def test_all_three_are_named_together(self):
        rc, _out, err, repo = self._main({"OF_AUTO_NC": "true", "OF_TEST_CMD": "pytest -q",
                                          "OF_SARIF_FILE": "x.sarif"})
        self.assertEqual(rc, 2)
        for name in ("auto-nc", "test-cmd", "sarif-file"):
            self.assertIn(name, err)
        self.assertFalse((repo / "x.sarif").exists())

    def test_unset_or_false_inputs_still_run_the_gate(self):
        rc, out, err, _repo = self._main({"OF_AUTO_NC": "false", "OF_TEST_CMD": "", "OF_SARIF_FILE": ""})
        self.assertEqual(rc, 0, out + err)
        self.assertIn("PASS", out)

    def test_the_action_prints_an_error_before_the_fallback(self):
        text = (ROOT / ".github" / "actions" / "open-fleet-verify" / "action.yml").read_text(encoding="utf-8")
        run_section = text.split("run: |", 1)[1]
        fallback = run_section.split("python3 -I", 1)[0].rsplit("else", 1)[1]
        self.assertIn("::error::", fallback)
        for name in ("auto-nc", "test-cmd", "sarif-file"):
            self.assertIn(name, fallback)
            described = text.split(f"  {name}:", 1)[1].split("required:", 1)[0]
            self.assertIn("native engine only", described.lower(), name)


class TestCIActionBooleanInputsAreStrictAR53(unittest.TestCase):
    """AR-53 (#811): the Python path read any boolean spelling but 1/true/yes/on as false, so
    `run-floor-guard: enabled` skipped the floor guard and printed PASS where the native path ran
    it. One rule now holds on both paths: true/false, 1/0, yes/no, on/off (trimmed, any case);
    empty is the input's default; anything else exits 2 naming the input."""

    BOOLEAN_INPUTS = {"OF_RUN_FLOOR_GUARD": "run-floor-guard", "OF_RUN_DIFF_SCOPE": "run-diff-scope",
                      "OF_STRICT_SCOPE": "strict-scope", "OF_FAIL_ON_RISK_LENSES": "fail-on-risk-lenses",
                      "OF_AUTO_NC": "auto-nc", "OF_EXECUTE_NC": "execute-nc",
                      "OF_ALLOW_STATIC_NC": "allow-static-nc", "OF_NO_GH": "no-gh"}
    ACTION = ROOT / ".github" / "actions" / "open-fleet-verify" / "action.yml"

    def _main(self, env):
        with tempfile.TemporaryDirectory() as tmp:
            repo, base_sha = TestSoloReviewAndCIAction._make_temp_repo(self, Path(tmp))
            keys = (*self.BOOLEAN_INPUTS, "OF_TEST_CMD", "OF_SARIF_FILE", "GITHUB_OUTPUT", "GITHUB_STEP_SUMMARY")
            saved = {k: os.environ.get(k) for k in keys}
            out, err = io.StringIO(), io.StringIO()
            try:
                for k in keys:
                    os.environ.pop(k, None)
                os.environ.update(env)
                with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                    rc = OF["ci_action"].main(["--root", str(ROOT), "--repo", str(repo), "--base", base_sha,
                                               "--json"])
            finally:
                for k, v in saved.items():
                    if v is None:
                        os.environ.pop(k, None)
                    else:
                        os.environ[k] = v
            return rc, out.getvalue(), err.getvalue()

    def test_an_unknown_spelling_exits_2_naming_the_input_on_the_python_path(self):
        for value in ("enabled", "y", "True # yes", "2"):
            with self.subTest(value=value):
                rc, out, err = self._main({"OF_RUN_FLOOR_GUARD": value})
                self.assertEqual(rc, 2, out + err)
                self.assertIn("run-floor-guard", err)
                self.assertNotIn("PASS", out)
        for env_name, input_name in self.BOOLEAN_INPUTS.items():
            with self.subTest(input=input_name):
                rc, out, err = self._main({env_name: "enabled"})
                self.assertEqual(rc, 2, out + err)
                self.assertIn(input_name, err)

    def test_the_known_spellings_and_empty_still_run_the_gate(self):
        for value in (" TRUE ", "On", "1", "yes", ""):
            with self.subTest(value=value):
                rc, out, err = self._main({"OF_RUN_FLOOR_GUARD": value})
                self.assertEqual(rc, 0, out + err)
                self.assertEqual(json.loads(out)["floor_guard"]["skipped"], False, value)
        rc, out, err = self._main({"OF_RUN_FLOOR_GUARD": " Off "})
        self.assertEqual(rc, 0, out + err)
        self.assertEqual(json.loads(out)["floor_guard"]["skipped"], True)

    def test_the_action_refuses_an_unknown_spelling_before_it_chooses_an_engine(self):
        text = self.ACTION.read_text(encoding="utf-8")
        script = text.split("run: |\n", 1)[1]
        script = "\n".join(ln[8:] if ln.startswith("        ") else ln for ln in script.splitlines())
        names = {"OF_ACTION_PATH": str(self.ACTION.parent), "OF_ROOT_INPUT": "", "OF_REPO": ".",
                 "OF_BASE_REF": "origin/main", "OF_SARIF_FILE": "", "OF_TEST_CMD": "", "OF_AUTO_DOWNLOAD": "false",
                 "OF_ENGINE_VERSION": "1.1.1", "OF_MANIFEST": "", "OF_CONTRACT_SOURCE": "",
                 "OF_CONTRACT_DIGEST": "", "OF_NC_COMMAND": "", "OF_UNIT_CLASS": "", "OF_LIGHTING": "",
                 "OF_LANE": "", "OF_PROVENANCE": "", "OF_GITHUB_REPO": "", "OPEN_FLEET_ENGINE": "python",
                 **{k: "false" for k in self.BOOLEAN_INPUTS}}
        for env_name, input_name in {**self.BOOLEAN_INPUTS, "OF_AUTO_DOWNLOAD": "auto-download"}.items():
            with self.subTest(input=input_name), tempfile.TemporaryDirectory() as tmp:
                env = {"PATH": os.environ.get("PATH", ""), "HOME": tmp, **names, env_name: "enabled"}
                proc = subprocess.run(["bash", "-c", script], env=env, cwd=tmp, capture_output=True,
                                      text=True, timeout=60)
                self.assertEqual(proc.returncode, 2, proc.stdout + proc.stderr)
                self.assertIn(f"::error::open-fleet-verify: input {input_name} ", proc.stdout)
                self.assertNotIn("enabled", proc.stdout)  # the value is never echoed into a command


    def _run_download_step(self, version):
        """Run the Action's step script as the runners do, with auto-download on, no engine on
        PATH and a curl shim that only records the URLs it is asked for."""
        text = self.ACTION.read_text(encoding="utf-8")
        script = text.split("run: |\n", 1)[1]
        script = "\n".join(ln[8:] if ln.startswith("        ") else ln for ln in script.splitlines())
        with tempfile.TemporaryDirectory() as tmp:
            shims = Path(tmp) / "shims"
            shims.mkdir()
            log = Path(tmp) / "fetched"
            (shims / "curl").write_text(f"#!/bin/sh\nfor a; do last=\"$a\"; done\nprintf '%s\\n' \"$last\" >> '{log}'\n"
                                        "exit 22\n", encoding="utf-8")
            (shims / "curl").chmod(0o755)
            path = f"{shims}{os.pathsep}/usr/bin{os.pathsep}/bin"
            self.assertIsNone(shutil.which("open-fleet", path=path))
            env = {"PATH": path, "HOME": tmp, "OF_ACTION_PATH": str(self.ACTION.parent), "OF_ROOT_INPUT": "",
                   "OF_REPO": ".", "OF_BASE_REF": "origin/main", "OF_SARIF_FILE": "", "OF_TEST_CMD": "",
                   "OF_AUTO_DOWNLOAD": "true", "OF_ENGINE_VERSION": version, "OF_MANIFEST": "",
                   "OF_CONTRACT_SOURCE": "", "OF_CONTRACT_DIGEST": "", "OF_NC_COMMAND": "", "OF_UNIT_CLASS": "",
                   "OF_LIGHTING": "", "OF_LANE": "", "OF_PROVENANCE": "", "OF_GITHUB_REPO": "",
                   "RUNNER_TEMP": tmp, **{k: "false" for k in self.BOOLEAN_INPUTS}}
            proc = subprocess.run(["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", script],
                                  env=env, cwd=tmp, capture_output=True, text=True, timeout=60)
            fetched = log.read_text(encoding="utf-8").splitlines() if log.exists() else []
            return proc, fetched

    def test_the_action_matches_the_whole_engine_version_and_never_echoes_it(self):
        """AR-134 (#811): the version was checked with `grep -Eq`, one line at a time, so a value
        whose first line was a version (`1.1.1` then a newline and `/../../evil`) reached the
        download URL, and a refused value was echoed after `::error::`, where a second line could
        carry a workflow command. The whole value must match now, and it is never printed."""
        for value in ("1.1.1\n/../../evil", "x\n::warning::injected-by-input", "1.1.1\n", "1.1.1 ",
                      "v1.1.1", "../1.1.1", "1.1", "1.1.1-", "1.1.1-rc1-x", ""):
            with self.subTest(value=value):
                proc, fetched = self._run_download_step(value)
                out = proc.stdout + proc.stderr
                self.assertEqual(proc.returncode, 2, out)
                self.assertEqual(fetched, [], "a refused engine-version reached the download")
                self.assertIn("::error::open-fleet-verify: input engine-version must be", proc.stdout)
                if len(value.strip()) > 1:
                    self.assertNotIn(value.strip(), out)
                for line in value.split("\n")[1:]:
                    if line:
                        self.assertNotIn(line, out)
                self.assertNotIn("::warning::", out)
        for value in ("1.1.1", "10.20.300", "0.0.0", "1.1.1-rc1", "1.1.1-RC1", "1.1.1.post2", "1.2.3-x"):
            with self.subTest(value=value):
                proc, fetched = self._run_download_step(value)
                self.assertNotIn("engine-version", proc.stdout + proc.stderr)
                self.assertTrue(fetched, proc.stdout + proc.stderr)
                self.assertTrue(fetched[0].startswith(
                    f"https://github.com/ravidsrk/open-fleet/releases/download/engine-v{value}/open-fleet-"),
                    fetched)
                self.assertEqual(proc.returncode, 22, proc.stdout + proc.stderr)  # the shim serves nothing


class TestTheVerifyChildOutlastsTheExecutedControlAR123(unittest.TestCase):
    """AR-123 (#811): with `--execute-nc` the verifier runs the bound command three times under its
    own NC_TIMEOUT_S each, so the bound on its child must sit above that (2100 s, as verify-gate.sh
    allows); without it the short 180 s bound stays."""

    NC_TIMEOUT_S = int(next(ln.split("=", 1)[1] for ln in
                            (ROOT / "runtime" / "scripts" / "verify.py").read_text(encoding="utf-8").splitlines()
                            if ln.startswith("NC_TIMEOUT_S = ")))

    def _ci_bound(self, **kw):
        seen = []

        def fake(argv, *, cwd, root, timeout=180):
            if any(str(a).endswith("verify.py") for a in argv):
                seen.append(timeout)
            return {"ok": True, "returncode": 0, "stdout": "", "stderr": ""}

        with mock.patch.object(OF["ci_action"], "_run_script", fake):
            OF["ci_action"].run_ci_verify(base="HEAD", root=ROOT, repo=ROOT, run_floor_guard=False,
                                          run_diff_scope=False, manifest="unit.json", **kw)
        self.assertEqual(len(seen), 1, "the verify leg ran once")
        return seen[0]

    def _solo_bound(self, **kw):
        seen = []
        real = OF["solo_review"]._run_proc

        def spy(argv, *, cwd, env=None, timeout=120):
            if any(str(a).endswith("verify.py") for a in argv):
                seen.append(timeout)
                return {"ok": True, "returncode": 0, "stdout": "", "stderr": ""}
            return real(argv, cwd=cwd, env=env, timeout=timeout)

        with tempfile.TemporaryDirectory() as tmp:
            repo, base_sha = TestSoloReviewAndCIAction._make_temp_repo(self, Path(tmp))
            (repo / "calc.py").write_text("def add(a, b):\n    return a + b\n", encoding="utf-8")
            _git(repo, "commit", "-qam", "fix add")
            with mock.patch.object(OF["solo_review"], "_run_proc", spy):
                OF["solo_review"].run_solo_review(base=base_sha, root=ROOT, repo=repo, lighting="lit",
                                                  manifest=str(Path(tmp) / "unit.json"), **kw)
        self.assertEqual(len(seen), 1, "the verify child ran once")
        return seen[0]

    def test_ci_check_with_the_executed_control_covers_three_control_runs(self):
        self.assertGreater(self._ci_bound(execute_nc=True), 3 * self.NC_TIMEOUT_S)

    def test_ci_check_without_the_executed_control_stays_short(self):
        self.assertEqual(self._ci_bound(), 180)

    def test_solo_review_with_the_executed_control_covers_three_control_runs(self):
        self.assertGreater(self._solo_bound(nc_command="python3 -m unittest test_calc.py"),
                           3 * self.NC_TIMEOUT_S)

    def test_solo_review_without_the_executed_control_stays_short(self):
        self.assertEqual(self._solo_bound(), 180)

    def test_the_generated_job_outlasts_the_verify_child(self):
        snippet = OF["ci_action"].render_workflow_snippet(base_branch="main", include_manifest=True)
        minutes = int(snippet.split("timeout-minutes:", 1)[1].split("\n", 1)[0])
        self.assertGreater(minutes * 60, 3 * self.NC_TIMEOUT_S + 300)


class TestTheWorkflowSnippetNamesTheExternalActionAR56(unittest.TestCase):
    """AR-56 (#811): `uses: ./.github/actions/open-fleet-verify` resolves only inside this
    repository; the snippet says, in one comment line, what to write anywhere else."""

    def test_the_snippet_carries_the_external_uses_form_in_a_comment(self):
        for manifest in (False, True):
            snippet = OF["ci_action"].render_workflow_snippet(base_branch="main", include_manifest=manifest)
            lines = snippet.splitlines()
            local = lines.index("        uses: ./.github/actions/open-fleet-verify")
            self.assertEqual(lines[local - 1],
                             "        # outside the open-fleet repository use: "
                             "ravidsrk/open-fleet/.github/actions/open-fleet-verify@<release tag or commit SHA>")
            for line in lines[lines.index("    steps:") + 1:]:
                self.assertTrue(line.startswith("      "), f"a step line left its job: {line!r}")


class TestReadinessMCPCLIAndExpandedUI(unittest.TestCase):
    def test_readiness_honest_counts_and_live_cert_check(self):
        rep = OF["readiness"].readiness_report(ROOT, run_cert_check=True)
        self.assertEqual(rep["proven_count"], 8)
        self.assertGreaterEqual(rep["doctrine_only_count"], 14)
        self.assertTrue(rep["certification_check"]["ok"], rep["certification_check"])
        self.assertTrue(rep["certification_check"]["fresh"])

    def test_mcp_expanded_tools_resources_and_diff_scope_fix(self):
        srv = OF["mcp"].OpenFleetMCPServer(root=ROOT, repo=ROOT)
        tools = {t["name"] for t in srv.tool_definitions()}
        self.assertGreaterEqual(len(tools), 19)
        for name in (
            "fleet_session_start",
            "fleet_session_packet",
            "fleet_session_approve_gate",
            "fleet_session_advance",
            "fleet_session_list",
            "fleet_solo_review",
            "fleet_readiness",
        ):
            self.assertIn(name, tools)

        # Verify the diff_scope bug fix works live against origin/main.
        ds = srv.call_tool("fleet_diff_scope", {"base": "origin/main", "repo": str(ROOT)})
        self.assertFalse(ds["isError"], ds)
        self.assertIsInstance(ds["structuredContent"]["parsed"]["flags"], dict)

        # Verify new resources read cleanly.
        for uri in ("open-fleet://sessions/list", "open-fleet://readiness/report"):
            with self.subTest(uri=uri):
                res = srv.read_resource(uri)
                data = json.loads(res["contents"][0]["text"])
                self.assertIsInstance(data, dict)

    def test_cli_phase2_3_commands_and_ui_endpoints(self):
        for argv in (
            ["session", "benchmark", "--json"],
            ["ci-check", "--workflow-snippet"],
            ["readiness", "--json"],
            ["solo-review", "--base", "origin/main", "--json"],
        ):
            with self.subTest(argv=argv):
                out = io.StringIO()
                with contextlib.redirect_stdout(out):
                    rc = OF["cli"].main(["--root", str(ROOT), *argv])
                self.assertEqual(rc, 0, out.getvalue())
                self.assertTrue(out.getvalue().strip())

        with tempfile.TemporaryDirectory() as tmp:
            # Point UI at a temp repo copy? Use ROOT for read endpoints and isolated sessions via API check.
            server = OF["ui"].create_server(root=ROOT, repo=ROOT, host="127.0.0.1", port=0)
            port = server.server_address[1]
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                base = f"http://127.0.0.1:{port}"
                with urlopen(f"{base}/") as resp:
                    page = resp.read().decode("utf-8")
                token = page.split('name="open-fleet-csrf" content="', 1)[1].split('"', 1)[0]
                with urlopen(f"{base}/api/readiness") as resp:
                    rdy = json.loads(resp.read().decode("utf-8"))
                    self.assertEqual(rdy["proven_count"], 8)
                with urlopen(f"{base}/api/ci-workflow") as resp:
                    wf = json.loads(resp.read().decode("utf-8"))
                    self.assertIn("open-fleet-verify", wf["workflow_yaml"])
                with urlopen(f"{base}/api/sessions") as resp:
                    sess = json.loads(resp.read().decode("utf-8"))
                    self.assertTrue(sess["benchmark"]["all_within_ceiling"])

                req_fg = Request(
                    f"{base}/api/floor-check",
                    data=json.dumps({"base": "origin/main"}).encode("utf-8"),
                    headers={"Content-Type": "application/json", "X-Open-Fleet-Token": token},
                    method="POST",
                )
                with urlopen(req_fg) as resp:
                    fg = json.loads(resp.read().decode("utf-8"))
                    self.assertTrue(fg["ok"], fg)

                req_solo = Request(
                    f"{base}/api/solo-review",
                    data=json.dumps({"base": "origin/main", "builder": "claude"}).encode("utf-8"),
                    headers={"Content-Type": "application/json", "X-Open-Fleet-Token": token},
                    method="POST",
                )
                with urlopen(req_solo) as resp:
                    sr = json.loads(resp.read().decode("utf-8"))
                    self.assertTrue(sr["ok"], sr)
                    self.assertIn("Blind-fix first", sr["blind_review_packet"])
            finally:
                server.shutdown()
                server.server_close()
                thread.join(timeout=5)
                self.assertTrue(Path(tmp).is_dir())


if __name__ == "__main__":
    unittest.main()
