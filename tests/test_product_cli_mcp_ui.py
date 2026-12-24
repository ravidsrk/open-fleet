#!/usr/bin/env python3
"""Contract and integration tests for the open_fleet product layer (CLI, MCP, Setup, UI)."""

import contextlib
import importlib
import importlib.util
import io
import json
import os
import re
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from urllib.error import HTTPError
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
        "pkg": importlib.import_module("open_fleet"),
        "catalog": importlib.import_module("open_fleet.catalog"),
        "state": importlib.import_module("open_fleet.state"),
        "setup": importlib.import_module("open_fleet.setup"),
        "mcp": importlib.import_module("open_fleet.mcp_server"),
        "ui": importlib.import_module("open_fleet.ui_server"),
        "sessions": importlib.import_module("open_fleet.sessions"),
        "cli": importlib.import_module("open_fleet.cli"),
    }


OF = _load_open_fleet()


class TestCatalogAndIntentRouter(unittest.TestCase):
    def test_catalog_overview_and_mission_listing(self):
        ov = OF["catalog"].catalog_overview(ROOT)
        self.assertGreaterEqual(ov["mission_count"], 22)
        self.assertEqual(ov["proof_counts"]["external-run"], 2)
        self.assertEqual(ov["proof_counts"]["self-run"], 6)
        self.assertTrue(ov["quarantine"]["valid"])
        self.assertIn("orca", ov["pins"])

        missions = OF["catalog"].list_missions(ROOT)
        names = {m["name"] for m in missions}
        for expected in ("ship-it", "review-it", "clean-sweep", "harden-it", "prove-it"):
            self.assertIn(expected, names)

        ext_only = OF["catalog"].list_missions(ROOT, proof="external-run")
        self.assertEqual({m["name"] for m in ext_only}, {"review-it", "ship-it"})

    def test_get_mission_has_identity_and_prompt(self):
        m = OF["catalog"].get_mission("ship-it", ROOT)
        self.assertIsNotNone(m)
        self.assertEqual(m["proof"], "external-run")
        self.assertTrue(m["identity"]["oracle"])
        self.assertIn("ship-it", m["launch_prompt"])
        self.assertIsNone(OF["catalog"].get_mission("does-not-exist", ROOT))

    def test_intent_router_matches_core_workflows(self):
        cases = (
            ("Review this PR and return a read-only GO/NO-GO verdict", "review-it"),
            ("Build and ship this feature from spec to promotion PR", "ship-it"),
            ("Harden this service against SQL injection and auth bypass", "harden-it"),
            ("Kill the intermittent flaky tests in CI", "deflake-it"),
            ("Close every open issue in the backlog until zero", "clean-sweep"),
        )
        for query, want in cases:
            with self.subTest(query=query):
                res = OF["catalog"].route_intent(query, ROOT, top_k=3)
                self.assertTrue(res["matches"])
                self.assertEqual(res["matches"][0]["mission"], want, res)
                self.assertTrue(res["above_floor"])

    def test_certification_summary_matches_live_cells(self):
        cert = OF["catalog"].certification_summary(ROOT)
        by_name = {p["name"]: p for p in cert["providers"]}
        self.assertIn("posix", by_name)
        self.assertIn("orca", by_name)
        self.assertEqual(by_name["posix"]["cell_counts"]["live-witnessed"], 2)
        self.assertEqual(by_name["orca"]["cell_counts"]["live-witnessed"], 1)


class TestSetupAndDoctor(unittest.TestCase):
    def test_doctor_runs_cleanly_in_isolated_home(self):
        with tempfile.TemporaryDirectory() as tmp:
            rep = OF["setup"].doctor(ROOT, home=Path(tmp), runtime="auto")
            self.assertIn(rep["overall"], ("ok", "warn", "fail"))
            ids = {c["id"] for c in rep["checks"]}
            self.assertTrue({"python", "git", "runtime", "verify-gate-script", "quarantine", "claude-install"}.issubset(ids))

    def test_setup_install_wire_hooks_mcp_and_uninstall_preserve_user_settings(self):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            claude_dir = home / ".claude"
            claude_dir.mkdir(parents=True)
            settings_path = claude_dir / "settings.json"
            settings_path.write_text(
                json.dumps({
                    "theme": "dark",
                    "hooks": {
                        "Stop": [{"hooks": [{"type": "command", "command": "/usr/local/bin/custom-hook"}]}]
                    },
                }),
                encoding="utf-8",
            )
            res = OF["setup"].setup_host(
                "claude",
                root=ROOT,
                home=home,
                runtime="auto",
                wire_hooks=True,
                wire_mcp=True,
            )
            self.assertGreaterEqual(res["missions_affected"], 22)
            self.assertTrue((home / ".claude" / "skills" / "ship-it").is_symlink())
            self.assertTrue(res["mcp"]["written"])

            updated = json.loads(settings_path.read_text(encoding="utf-8"))
            self.assertEqual(updated["theme"], "dark")
            stop_cmds = [h["command"] for e in updated["hooks"]["Stop"] for h in e["hooks"]]
            self.assertIn("/usr/local/bin/custom-hook", stop_cmds)
            self.assertTrue(any("verify-gate.sh --event stop" in c for c in stop_cmds))

            mcp_file = json.loads((home / ".claude.json").read_text(encoding="utf-8"))
            self.assertIn("open-fleet", mcp_file["mcpServers"])

            # Uninstall must remove open-fleet hooks & symlinks while preserving custom hooks.
            un = OF["setup"].setup_host("claude", root=ROOT, home=home, uninstall=True)
            self.assertEqual(un["mode"], "uninstall")
            self.assertFalse((home / ".claude" / "skills" / "ship-it").exists())
            after = json.loads(settings_path.read_text(encoding="utf-8"))
            stop_after = [h["command"] for e in after["hooks"]["Stop"] for h in e["hooks"]]
            self.assertEqual(stop_after, ["/usr/local/bin/custom-hook"])

    def test_setup_keeps_a_user_hook_that_shares_the_gate_entry(self):
        # AR-62 (#811): a user command added to the Stop entry open-fleet created was deleted
        # with the whole entry by the next `setup --wire-hooks` and by `--uninstall`.
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            settings_path = home / ".claude" / "settings.json"
            settings_path.parent.mkdir(parents=True)
            settings_path.write_text("{}", encoding="utf-8")
            OF["setup"].setup_host("claude", root=ROOT, home=home, wire_hooks=True)
            doc = json.loads(settings_path.read_text(encoding="utf-8"))
            doc["hooks"]["Stop"][0]["matcher"] = "mine"
            doc["hooks"]["Stop"][0]["hooks"].append({"type": "command", "command": "my-notify.sh done"})
            settings_path.write_text(json.dumps(doc), encoding="utf-8")

            OF["setup"].setup_host("claude", root=ROOT, home=home, wire_hooks=True)
            again = json.loads(settings_path.read_text(encoding="utf-8"))
            stop = [h["command"] for e in again["hooks"]["Stop"] for h in e["hooks"]]
            self.assertIn("my-notify.sh done", stop)
            self.assertEqual(sum("verify-gate.sh --event stop" in c for c in stop), 1)
            mine = [e for e in again["hooks"]["Stop"] if any(h["command"] == "my-notify.sh done" for h in e["hooks"])]
            self.assertEqual(mine[0].get("matcher"), "mine")
            before = settings_path.read_bytes()
            OF["setup"].setup_host("claude", root=ROOT, home=home, wire_hooks=True)
            self.assertEqual(settings_path.read_bytes(), before, "a second run changes nothing")

            OF["setup"].setup_host("claude", root=ROOT, home=home, uninstall=True)
            after = json.loads(settings_path.read_text(encoding="utf-8"))
            stop_after = [h["command"] for e in after["hooks"]["Stop"] for h in e["hooks"]]
            self.assertEqual(stop_after, ["my-notify.sh done"])
            self.assertNotIn("TaskCompleted", after["hooks"])

    def test_setup_refuses_a_settings_file_of_the_wrong_shape(self):
        # AR-62 (#811): a list at the top level, a list `hooks` or an object `hooks.Stop` was
        # silently replaced (exit 0); it is refused and the file is left byte for byte.
        shapes = {
            "top-level list": [{"hooks": {}}],
            "hooks list": {"hooks": [{"type": "command", "command": "x"}]},
            "Stop object": {"hooks": {"Stop": {"hooks": [{"type": "command", "command": "x"}]}}},
        }
        for label, shape in shapes.items():
            for mode in ("wire", "uninstall"):
                with self.subTest(shape=label, mode=mode), tempfile.TemporaryDirectory() as tmp:
                    home = Path(tmp)
                    settings_path = home / ".claude" / "settings.json"
                    settings_path.parent.mkdir(parents=True)
                    raw = json.dumps(shape).encode("utf-8")
                    settings_path.write_bytes(raw)
                    kwargs = {"wire_hooks": True} if mode == "wire" else {"uninstall": True}
                    with self.assertRaises(RuntimeError):
                        OF["setup"].setup_host("claude", root=ROOT, home=home, **kwargs)
                    self.assertEqual(settings_path.read_bytes(), raw)
                    self.assertFalse((home / ".claude" / "skills" / "ship-it").exists(),
                                     "refused before anything else changed")

    def test_setup_writes_through_symlinked_settings_and_keeps_their_mode(self):
        # AR-63 (#811): a settings.json or .claude.json kept as a symlink (a dotfiles repo) was
        # replaced by a regular 0600 file; the dotfiles copy got nothing and the two diverged.
        import stat as stat_mod
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp) / "home"
            dotfiles = Path(tmp) / "dotfiles"
            (home / ".claude").mkdir(parents=True)
            dotfiles.mkdir()
            real_settings = dotfiles / "settings.json"
            real_settings.write_text(json.dumps({"theme": "dark"}), encoding="utf-8")
            real_settings.chmod(0o644)
            real_mcp = dotfiles / "claude.json"
            real_mcp.write_text(json.dumps({"keep": 1}), encoding="utf-8")
            real_mcp.chmod(0o640)
            (home / ".claude" / "settings.json").symlink_to(real_settings)
            (home / ".claude.json").symlink_to(real_mcp)

            OF["setup"].setup_host("claude", root=ROOT, home=home, wire_hooks=True, wire_mcp=True)

            self.assertTrue((home / ".claude" / "settings.json").is_symlink())
            self.assertTrue((home / ".claude.json").is_symlink())
            settings = json.loads(real_settings.read_text(encoding="utf-8"))
            self.assertEqual(settings["theme"], "dark")
            self.assertTrue(any("verify-gate.sh --event stop" in h["command"]
                                for e in settings["hooks"]["Stop"] for h in e["hooks"]))
            mcp = json.loads(real_mcp.read_text(encoding="utf-8"))
            self.assertEqual(mcp["keep"], 1)
            self.assertIn("open-fleet", mcp["mcpServers"])
            self.assertEqual(stat_mod.S_IMODE(real_settings.stat().st_mode), 0o644)
            self.assertEqual(stat_mod.S_IMODE(real_mcp.stat().st_mode), 0o640)
            self.assertEqual(sorted(p.name for p in dotfiles.iterdir()), ["claude.json", "settings.json"])

    def test_setup_refuses_a_dangling_settings_symlink(self):
        # AR-63 (#811): a link whose target is gone is refused, not replaced by a regular file.
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            (home / ".claude").mkdir(parents=True)
            link = home / ".claude.json"
            link.symlink_to(home / "gone" / "claude.json")
            with self.assertRaises(RuntimeError):
                OF["setup"].setup_host("claude", root=ROOT, home=home, wire_mcp=True)
            self.assertTrue(link.is_symlink())

    def test_doctor_does_not_count_a_gate_script_that_is_gone(self):
        # AR-61 (#811): a hook naming a verify-gate.sh that no longer exists never runs, so
        # it is not wired; the real gate path is (positive control).
        with tempfile.TemporaryDirectory() as tmp:
            sp = Path(tmp) / "settings.json"

            def write(gate):
                sp.write_text(json.dumps({"hooks": {
                    "Stop": [{"hooks": [{"type": "command", "command": f"{gate} --event stop"}]}],
                    "TaskCompleted": [{"hooks": [{"type": "command", "command": f"{gate} --event task"}]}],
                }}), encoding="utf-8")

            write(Path(tmp) / "moved" / "runtime" / "scripts" / "verify-gate.sh")
            gone = OF["setup"]._check_claude_hooks(sp, ROOT)
            self.assertFalse(gone["wired"], gone)
            self.assertFalse(gone["stop_wired"], gone)
            write((ROOT / "runtime" / "scripts" / "verify-gate.sh").resolve())
            self.assertTrue(OF["setup"]._check_claude_hooks(sp, ROOT)["wired"])

    def test_wired_gate_hooks_outlast_the_gates_own_deadline_and_quote_the_path(self):
        # AR-05 (#811): `setup --wire-hooks` gave the gate 120 s against its 2100 s deadline, so
        # the host cancelled a long verification and the stop went through; a spaced path split.
        import re
        import shlex
        gate_src = (ROOT / "runtime" / "scripts" / "verify-gate.sh").read_text(encoding="utf-8")
        gate_default = int(re.search(r"GATE_TIMEOUT=(\d+)\n", gate_src).group(1))
        plugin = json.loads((ROOT / "hooks" / "hooks.json").read_text(encoding="utf-8"))
        plugin_timeouts = {h["timeout"] for es in plugin["hooks"].values() for e in es for h in e["hooks"]}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "my root dir" / "open-fleet"
            (root / "runtime" / "scripts").mkdir(parents=True)
            gate = (root / "runtime" / "scripts" / "verify-gate.sh").resolve()
            gate.write_text("#!/bin/sh\n", encoding="utf-8")
            doc, changed = OF["setup"].merge_claude_hooks({}, root)
            self.assertTrue(changed)
            for event, flag in (("Stop", "stop"), ("TaskCompleted", "task")):
                hooks = [h for e in doc["hooks"][event] for h in e["hooks"]]
                self.assertEqual(len(hooks), 1, event)
                self.assertGreater(hooks[0]["timeout"], gate_default, event)
                self.assertEqual({hooks[0]["timeout"]}, plugin_timeouts, event)
                self.assertEqual(shlex.split(hooks[0]["command"]), [str(gate), "--event", flag])
            sp = Path(tmp) / "settings.json"
            sp.write_text(json.dumps(doc), encoding="utf-8")
            self.assertTrue(OF["setup"]._check_claude_hooks(sp, root)["wired"])
            undone, removed = OF["setup"].merge_claude_hooks(doc, root, remove=True)
            self.assertTrue(removed)
            self.assertNotIn("hooks", undone)

    def test_setup_refuses_stacked_claude_plugin(self):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            (home / ".claude").mkdir(parents=True)
            (home / ".claude" / "settings.json").write_text(
                json.dumps({"enabledPlugins": {"open-fleet@open-fleet": True}}),
                encoding="utf-8",
            )
            with self.assertRaises(RuntimeError):
                OF["setup"].setup_host("claude", root=ROOT, home=home, wire_hooks=True)

    def test_mcp_config_generation_across_hosts(self):
        for host in ("claude", "codex", "gemini", "opencode", "antigravity", "cursor"):
            with self.subTest(host=host):
                cfg = OF["setup"].build_mcp_config(host, ROOT, runtime="posix")
                self.assertIn("open-fleet", cfg["content"])
                self.assertIn("open_fleet.mcp_server", cfg["content"])


class TestStateReader(unittest.TestCase):
    def test_reads_sqlite_runtime_and_merge_queue_tables(self):
        with tempfile.TemporaryDirectory() as tmp:
            db = Path(tmp) / "runtime.db"
            conn = sqlite3.connect(db)
            conn.executescript("""
                CREATE TABLE runs (id TEXT, status TEXT);
                CREATE TABLE tasks (id TEXT, status TEXT, title TEXT);
                CREATE TABLE dispatches (dispatch_id TEXT, state TEXT, profile TEXT);
                CREATE TABLE gates (id TEXT, status TEXT);
                CREATE TABLE mq_entries (id TEXT, state TEXT);
                INSERT INTO runs VALUES ('run_1', 'active');
                INSERT INTO tasks VALUES ('t_1', 'completed', 'Add healthz');
                INSERT INTO tasks VALUES ('t_2', 'ready', 'Add docs');
                INSERT INTO dispatches VALUES ('d_1', 'running', 'rw');
                INSERT INTO gates VALUES ('g_1', 'open');
                INSERT INTO mq_entries VALUES ('mq_1', 'QUEUED');
            """)
            conn.commit()
            conn.close()

            snap = OF["state"].read_runtime_state(ROOT, db_override=db)
            self.assertTrue(snap["db_exists"])
            self.assertEqual(snap["summary"]["runs"], 1)
            self.assertEqual(snap["summary"]["tasks_total"], 2)
            self.assertEqual(snap["summary"]["active_dispatches"], 1)
            self.assertEqual(snap["summary"]["open_gates"], 1)
            self.assertEqual(snap["summary"]["queued_merges"], 1)

    def test_reads_repo_decisions_ledger(self):
        dec = OF["state"].read_decisions(ROOT, limit=10)
        self.assertTrue(dec["exists"])
        self.assertGreater(dec["total"], 10)
        self.assertTrue(dec["entries"])


_EDGE_SPEC = importlib.util.spec_from_file_location("mcp_stdio_edge_cases",
                                                    ROOT / "tests" / "fixtures" / "mcp_stdio_edge_cases.py")
MCP_EDGE = importlib.util.module_from_spec(_EDGE_SPEC)
_EDGE_SPEC.loader.exec_module(MCP_EDGE)


class TestMCPStdioMalformedInputNotificationsAndBatchesAR54(unittest.TestCase):
    """AR-54 (#811): one line `[1,2]` or `123` ended the Python server with a traceback and `null`
    ended it silently (exit 0): the client lost every tool. Both servers answered notifications,
    which JSON-RPC forbids, and neither handled a batch although protocol 2025-03-26 has them."""

    def test_the_python_server_survives_and_answers_by_the_rules(self):
        proc = subprocess.run([sys.executable, "-m", "open_fleet.mcp_server", "--root", str(ROOT),
                               "--repo", str(ROOT)], cwd=str(ROOT),
                              input="\n".join(MCP_EDGE.MCP_STDIO_EDGE_LINES) + "\n", capture_output=True, text=True,
                              timeout=60)
        MCP_EDGE.check_mcp_stdio_edge_answers(self, proc)

    def test_an_oversized_content_length_is_refused_not_read(self):
        wire = "Content-Length: 16777217\r\n\r\n{}\n" + '{"jsonrpc":"2.0","id":31,"method":"ping"}\n'
        proc = subprocess.run([sys.executable, "-m", "open_fleet.mcp_server", "--root", str(ROOT),
                               "--repo", str(ROOT)], cwd=str(ROOT),
                              input=wire, capture_output=True, text=True, timeout=60)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        answers = [json.loads(line) for line in proc.stdout.splitlines() if line.strip()]
        self.assertEqual(answers[0]["error"]["code"], -32700, answers)
        self.assertIn("exceeds", answers[0]["error"]["message"])
        self.assertEqual(answers[-1], {"jsonrpc": "2.0", "id": 31, "result": {}})


class TestMCPServer(unittest.TestCase):
    def setUp(self):
        self.server = OF["mcp"].OpenFleetMCPServer(root=ROOT, repo=ROOT)

    def test_initialize_tools_resources_and_prompts_protocol(self):
        init = self.server.handle_message({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2025-03-26"},
        })
        self.assertEqual(init["result"]["serverInfo"]["name"], "open-fleet")
        self.assertEqual(init["result"]["protocolVersion"], "2025-03-26")

        notif = self.server.handle_message({"jsonrpc": "2.0", "method": "notifications/initialized"})
        self.assertIsNone(notif)

        tools = self.server.handle_message({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
        tool_names = {t["name"] for t in tools["result"]["tools"]}
        self.assertTrue({"fleet_doctor", "fleet_route_mission", "fleet_preflight", "fleet_verify_manifest", "fleet_run_demo"}.issubset(tool_names))

        res_list = self.server.handle_message({"jsonrpc": "2.0", "id": 3, "method": "resources/list"})
        uris = {r["uri"] for r in res_list["result"]["resources"]}
        self.assertIn("open-fleet://catalog/overview", uris)
        read_ov = self.server.handle_message({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "resources/read",
            "params": {"uri": "open-fleet://catalog/overview"},
        })
        parsed = json.loads(read_ov["result"]["contents"][0]["text"])
        self.assertGreaterEqual(parsed["mission_count"], 22)

        prompts = self.server.handle_message({"jsonrpc": "2.0", "id": 5, "method": "prompts/list"})
        self.assertGreaterEqual(len(prompts["result"]["prompts"]), 22)
        got_prompt = self.server.handle_message({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "prompts/get",
            "params": {"name": "mission/review-it", "arguments": {"goal": "PR #12"}},
        })
        self.assertIn("PR #12", got_prompt["result"]["messages"][0]["content"]["text"])

    def test_mcp_tool_calls_route_and_preflight_and_demo(self):
        routed = self.server.handle_message({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {"name": "fleet_route_mission", "arguments": {"goal": "review PR #55"}},
        })
        self.assertFalse(routed["result"]["isError"])
        self.assertEqual(routed["result"]["structuredContent"]["matches"][0]["mission"], "review-it")

        pf_ok = self.server.handle_message({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {"name": "fleet_preflight", "arguments": {"mission": "review-it", "runtime": "posix"}},
        })
        self.assertFalse(pf_ok["result"]["isError"])

        # pin-it requires cap:orca-self-audit and must fail closed on posix
        pf_refuse = self.server.handle_message({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {"name": "fleet_preflight", "arguments": {"mission": "pin-it", "runtime": "posix"}},
        })
        self.assertTrue(pf_refuse["result"]["isError"])

        demo = self.server.handle_message({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {"name": "fleet_run_demo", "arguments": {"kind": "negative-control"}},
        })
        self.assertFalse(demo["result"]["isError"])
        self.assertTrue(demo["result"]["structuredContent"]["verifier_caught_gamed_manifest"])

    def test_a_call_without_a_required_argument_is_an_error_for_every_tool(self):
        """AR-81 (#811): fleet_preflight answered ok for a mission nobody named."""
        checked = 0
        for tool in self.server.tool_definitions():
            required = tool["inputSchema"].get("required", [])
            for missing in required:
                with self.subTest(tool=tool["name"], missing=missing):
                    out = self.server.call_tool(tool["name"], {k: "x" for k in required if k != missing})
                    self.assertTrue(out["isError"], out)
                    checked += 1
        self.assertGreaterEqual(checked, 14)
        for mission in ({}, {"mission": " "}, {"mission": None}):
            with self.subTest(arguments=mission):
                out = self.server.call_tool("fleet_preflight", mission)
                self.assertEqual(out["structuredContent"]["error"], "mission is required")

    def test_an_unknown_demo_kind_is_refused_not_replaced(self):
        """AR-81 (#811): any unknown kind ran the negative-control demo and said ok."""
        out = self.server.call_tool("fleet_run_demo", {"kind": "bogus"})
        self.assertTrue(out["isError"], out)
        self.assertIn("unsupported demo kind 'bogus'", out["structuredContent"]["error"])

    def test_framing_supports_jsonl_and_content_length(self):
        payload = {"jsonrpc": "2.0", "id": 1, "method": "ping"}
        buf_jsonl = io.BytesIO((json.dumps(payload) + "\n").encode("utf-8"))
        msg1, mode1 = OF["mcp"]._read_framed_message(buf_jsonl)
        self.assertEqual(msg1, payload)
        self.assertEqual(mode1, "jsonl")

        raw = json.dumps(payload).encode("utf-8")
        buf_lsp = io.BytesIO(f"Content-Length: {len(raw)}\r\n\r\n".encode("ascii") + raw)
        msg2, mode2 = OF["mcp"]._read_framed_message(buf_lsp)
        self.assertEqual(msg2, payload)
        self.assertEqual(mode2, "lsp")


class TestCLIAndMissionControlUI(unittest.TestCase):
    def test_cli_json_subcommands(self):
        for argv in (
            ["--version"],
            ["doctor", "--json"],
            ["missions", "list", "--json"],
            ["missions", "show", "review-it", "--json"],
            ["route", "harden", "this", "API", "--json"],
            ["status", "--json"],
            ["certify", "--json"],
            ["mcp", "--print-config", "claude"],
        ):
            with self.subTest(argv=argv):
                out = io.StringIO()
                with contextlib.redirect_stdout(out):
                    rc = OF["cli"].main(["--root", str(ROOT), *argv])
                self.assertEqual(rc, 0, out.getvalue())
                self.assertTrue(out.getvalue().strip())

    def _ui_page(self):
        return (ROOT / "open_fleet" / "ui_assets" / "index.html").read_text(encoding="utf-8")

    def test_ui_examples_lead_to_the_mission_they_hint_at(self):
        """The home page offers goals to try. Each has to find its mission, whatever the catalog says today."""
        html = self._ui_page()
        examples = re.findall(r"'([^']+)'", re.search(r"const EXAMPLES = \[([^\]]*)\]", html).group(1))
        placeholder = re.search(r'<textarea id="goal"[^>]* placeholder="([^"]+)"', html).group(1)
        missions = ["clean-sweep", "speed-it", "review-it", "prove-it", "root-cause"]
        for goal, mission in [*zip(examples, missions, strict=True), (placeholder, "clean-sweep")]:
            with self.subTest(goal=goal):
                routed = OF["catalog"].route_intent(goal, root=ROOT)
                self.assertTrue(routed["above_floor"])
                self.assertEqual(routed["recommended"]["mission"], mission)

    def test_ui_asks_for_an_integration_branch_unless_the_mission_needs_none(self):
        """None is needed when the engine runs the mission read-only and its protocol names no BASE."""
        listed = re.search(r"const NO_BRANCH = \[([^\]]*)\]", self._ui_page()).group(1)
        needs_none = [
            mission for mission in OF["sessions"].READONLY_MISSIONS
            if "--base <BASE>" not in (ROOT / "skills" / mission / "SKILL.md").read_text(encoding="utf-8")
        ]
        self.assertEqual(sorted(re.findall(r"'([^']+)'", listed)), sorted(needs_none))

    def test_ui_page_is_self_contained_and_calls_only_what_both_engines_serve(self):
        html = self._ui_page()
        outside = r"""(?:src|href|action)\s*=\s*["'](?:https?:)?//|url\((?!["']?data:)|@import"""
        self.assertEqual(re.findall(outside, html), [])
        called = set(re.findall(r"""["'`](/api/[a-z0-9/-]+)""", html))
        self.assertGreaterEqual(len(called), 15)
        for engine in ("open_fleet/ui_server.py", "crates/of-cli/src/ui.rs"):
            served = (ROOT / engine).read_text(encoding="utf-8")
            self.assertEqual(sorted(path for path in called if path not in served), [], engine)

    def test_ui_server_reports_faults_but_not_a_closed_tab(self):
        server = OF["ui"].create_server(root=ROOT, repo=ROOT, host="127.0.0.1", port=0)
        self.addCleanup(server.server_close)
        for error, reported in ((BrokenPipeError(), False), (ConnectionResetError(), False), (ValueError("boom"), True)):
            err = io.StringIO()
            with self.subTest(error=type(error).__name__), contextlib.redirect_stderr(err):
                try:
                    raise error
                except Exception:
                    server.handle_error(None, ("127.0.0.1", 0))
                self.assertEqual("Traceback" in err.getvalue(), reported)

    def test_ui_server_bounds_idle_and_concurrent_connections(self):
        """AR-86 (#811): silent connections held one thread each, for good and without a limit."""
        ui = OF["ui"]
        native = (ROOT / "crates" / "of-cli" / "src" / "ui.rs").read_text(encoding="utf-8")
        self.assertIn(f"const MAX_CONCURRENT_CONNECTIONS: usize = {ui.MAX_CONCURRENT_CONNECTIONS};", native)
        self.assertIn(f"set_read_timeout(Some(Duration::from_secs({ui.SOCKET_TIMEOUT_S})))", native)
        server = ui.create_server(root=ROOT, repo=ROOT, host="127.0.0.1", port=0)
        self.assertEqual(server.RequestHandlerClass.timeout, ui.SOCKET_TIMEOUT_S)
        server.RequestHandlerClass.timeout = 120  # no idle connection gives its slot back meanwhile
        address = server.server_address[:2]
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        idle = []
        try:
            idle = [socket.create_connection(address, timeout=30) for _ in range(ui.MAX_CONCURRENT_CONNECTIONS)]
            with socket.create_connection(address, timeout=30) as extra:
                refused = b"".join(iter(lambda: extra.recv(4096), b""))
            self.assertTrue(refused.startswith(b"HTTP/1.0 503 "), refused)
            self.assertEqual(json.loads(refused.split(b"\r\n\r\n", 1)[1]),
                             {"error": "too many concurrent connections"})
            for sock in idle:
                sock.close()
            for attempt in range(300):
                try:
                    with urlopen(f"http://{address[0]}:{address[1]}/", timeout=30) as resp:
                        self.assertEqual(resp.status, 200)
                    break
                except HTTPError as busy:
                    self.assertEqual(busy.code, 503)
                    self.assertLess(attempt, 299, "the slots were never given back")
                    time.sleep(0.1)
            server.RequestHandlerClass.timeout = 1
            with socket.create_connection(address, timeout=60) as silent:
                self.assertEqual(silent.recv(1), b"", "a silent connection is closed, not held")
        finally:
            for sock in idle:
                sock.close()
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)

    def test_ui_http_server_serves_html_and_live_apis(self):
        server = OF["ui"].create_server(root=ROOT, repo=ROOT, host="127.0.0.1", port=0)
        port = server.server_address[1]
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            base = f"http://127.0.0.1:{port}"
            with urlopen(f"{base}/") as resp:
                self.assertEqual(resp.status, 200)
                html = resp.read().decode("utf-8")
                self.assertIn("open-fleet Mission Control", html)
            token = re.search(r'name="open-fleet-csrf" content="([0-9a-f]+)"', html).group(1)

            with urlopen(f"{base}/api/overview") as resp:
                ov = json.loads(resp.read().decode("utf-8"))
                self.assertGreaterEqual(ov["catalog"]["mission_count"], 22)
                self.assertGreaterEqual(len(ov["mcp_tools"]), 12)
                self.assertEqual(set(ov["git"]), {"branch", "head", "base"})

            with urlopen(f"{base}/api/setup/preview?host=codex&runtime=auto") as resp:
                setup_data = json.loads(resp.read().decode("utf-8"))
                self.assertEqual(setup_data["host"], "codex")
                self.assertIn("mcp_servers.open-fleet", setup_data["mcp"]["content"])

            req = Request(
                f"{base}/api/route",
                data=json.dumps({"goal": "review PR #99"}).encode("utf-8"),
                headers={"Content-Type": "application/json", "X-Open-Fleet-Token": token},
                method="POST",
            )
            with urlopen(req) as resp:
                routed = json.loads(resp.read().decode("utf-8"))
                self.assertEqual(routed["matches"][0]["mission"], "review-it")

            req_nc = Request(
                f"{base}/api/demo/negative-control",
                data=b"{}",
                headers={"Content-Type": "application/json", "X-Open-Fleet-Token": token},
                method="POST",
            )
            with urlopen(req_nc) as resp:
                nc = json.loads(resp.read().decode("utf-8"))
                self.assertTrue(nc["verifier_caught_gamed_manifest"])
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)


class TestMissionControlRefusesCrossSiteRequests(unittest.TestCase):
    """The Python UI server applies the native Host / Origin / CSRF rules (AR-14)."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.sdir = Path(self.tmp.name) / ".orca" / "sessions"
        repo = Path(self.tmp.name)
        (repo / ".git").mkdir()
        self.server = OF["ui"].create_server(root=ROOT, repo=repo, host="127.0.0.1", port=0)
        self.port = self.server.server_address[1]
        self.base = f"http://127.0.0.1:{self.port}"
        thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        thread.start()

        def _stop():
            self.server.shutdown()
            self.server.server_close()
            thread.join(timeout=5)

        self.addCleanup(_stop)
        with urlopen(f"{self.base}/") as resp:
            html = resp.read().decode("utf-8")
        found = re.search(r'name="open-fleet-csrf" content="([0-9a-f]{64})"', html)
        self.token = found.group(1) if found else ""

    def test_page_carries_a_per_process_token(self):
        self.assertEqual(len(self.token), 64)

    def _status(self, req: Request) -> tuple[int, dict]:
        try:
            with urlopen(req) as resp:
                return resp.status, json.loads(resp.read().decode("utf-8"))
        except HTTPError as exc:
            return exc.code, json.loads(exc.read().decode("utf-8"))

    def _post(self, path: str, payload: dict, headers: dict) -> tuple[int, dict]:
        req = Request(f"{self.base}{path}", data=json.dumps(payload).encode("utf-8"),
                      headers=headers, method="POST")
        return self._status(req)

    def _session_at_freeze(self) -> str:
        ok_headers = {"Content-Type": "application/json", "X-Open-Fleet-Token": self.token}
        code, started = self._post("/api/sessions", {"mission": "ship-it", "goal": "Add GET /healthz"}, ok_headers)
        self.assertEqual(code, 200, started)
        sid = started["session"]["session_id"]
        code, adv = self._post("/api/sessions/advance", {"session_id": sid, "receipt": {"ok": True}}, ok_headers)
        self.assertEqual(code, 200, adv)
        return sid

    def _approvals(self, sid: str) -> dict:
        data = json.loads((self.sdir / f"{sid}.json").read_text(encoding="utf-8"))
        return data["approvals"]

    def test_foreign_host_is_refused_on_get(self):
        code, body = self._status(Request(f"{self.base}/api/sessions", headers={"Host": "evil.example"}))
        self.assertEqual(code, 403, body)
        code, body = self._status(Request(f"{self.base}/", headers={"Host": f"evil.example:{self.port}"}))
        self.assertEqual(code, 403, body)
        code, body = self._status(Request(f"{self.base}/api/health", headers={"Host": f"localhost:{self.port}"}))
        self.assertEqual(code, 200, body)

    def test_gate_approval_needs_json_same_origin_and_the_token(self):
        sid = self._session_at_freeze()
        approval = {"session_id": sid, "gate": "freeze", "actor": "Alice Human", "rationale": "Reviewed the spec"}
        refused = (
            (415, {"Content-Type": "text/plain", "X-Open-Fleet-Token": self.token}),
            (403, {"Content-Type": "application/json", "X-Open-Fleet-Token": self.token,
                   "Origin": "https://evil.example"}),
            (403, {"Content-Type": "application/json", "X-Open-Fleet-Token": self.token,
                   "Origin": f"http://127.0.0.1:{self.port + 1 if self.port < 65535 else 1}"}),
            (403, {"Content-Type": "application/json", "X-Open-Fleet-Token": self.token,
                   "Sec-Fetch-Site": "cross-site"}),
            (403, {"Content-Type": "application/json"}),
            (403, {"Content-Type": "application/json", "X-Open-Fleet-Token": "0" * 64}),
            (403, {"Content-Type": "application/json", "X-Open-Fleet-Token": self.token,
                   "Host": "evil.example"}),
        )
        for expected, headers in refused:
            with self.subTest(headers=headers):
                code, body = self._post("/api/sessions/approve", approval, headers)
                self.assertEqual(code, expected, body)
                self.assertNotIn("freeze", self._approvals(sid))

        good = {"Content-Type": "application/json", "X-Open-Fleet-Token": self.token,
                "Origin": f"http://127.0.0.1:{self.port}", "Sec-Fetch-Site": "same-origin"}
        code, body = self._post("/api/sessions/approve", approval, good)
        self.assertEqual(code, 200, body)
        self.assertTrue(self._approvals(sid)["freeze"]["approved"])

    def test_session_start_without_the_token_writes_nothing(self):
        code, body = self._post("/api/sessions", {"mission": "ship-it", "goal": "Add GET /healthz"},
                                {"Content-Type": "application/json"})
        self.assertEqual(code, 403, body)
        self.assertFalse(self.sdir.exists())


class TestTheInstalledEntryPointHandsOverAndPassesThroughAR57(unittest.TestCase):
    """AR-57: the console script tries the native engine; pass-through verbs forward everything."""

    def _forwarded(self, argv):
        cli = OF["cli"]
        seen = []
        real = cli._passthrough

        def fake(script, extra, root, default_auto=False):
            seen.append((Path(script).name, list(extra)))
            return 7

        cli._passthrough = fake
        try:
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                try:
                    rc = cli.main(argv)
                except SystemExit as exc:
                    rc = ("argparse-exit", exc.code, err.getvalue())
        finally:
            cli._passthrough = real
        return rc, seen

    def test_pass_through_verbs_forward_their_flags_without_a_separator(self):
        cases = [
            (["floor", "--base", "origin/main"], "floor_guard.py", ["--base", "origin/main"]),
            (["verify", "--help"], "verify.py", ["--help"]),
            (["preflight", "--mission", "ship-it", "-v"], "preflight.py", ["--mission", "ship-it", "-v"]),
            (["--root", str(ROOT), "floor", "--base", "HEAD"], "floor_guard.py", ["--base", "HEAD"]),
            ([f"--root={ROOT}", "verify", "--manifest", "m.json"], "verify.py", ["--manifest", "m.json"]),
            (["floor", "--", "--base", "HEAD"], "floor_guard.py", ["--base", "HEAD"]),
            (["floor"], "floor_guard.py", []),
        ]
        for argv, script, extra in cases:
            with self.subTest(argv=argv):
                rc, seen = self._forwarded(argv)
                self.assertEqual(rc, 7, rc)
                self.assertEqual(seen, [(script, extra)])

    def test_a_flag_before_the_verb_is_still_the_cli_own(self):
        rc, seen = self._forwarded(["--bogus", "floor", "--base", "HEAD"])
        self.assertEqual(rc[:2], ("argparse-exit", 2), rc)
        self.assertEqual(seen, [])

    def _stub_engine(self, tmp):
        log = Path(tmp) / "argv.txt"
        stub = Path(tmp) / "open-fleet"
        stub.write_text(f'#!/bin/sh\nprintf "%s\\n" "$@" > "{log}"\nexit 5\n', encoding="utf-8")
        stub.chmod(0o755)
        return stub, log

    def _console(self, argv, env):
        cli = OF["cli"]
        saved_argv, saved_main = sys.argv, cli.main
        calls = []
        cli.main = lambda a=None: calls.append(a) or 0
        sys.argv = ["open-fleet", *argv]
        old = {k: os.environ.get(k) for k in env}
        try:
            os.environ.update({k: v for k, v in env.items() if v is not None})
            for k, v in env.items():
                if v is None:
                    os.environ.pop(k, None)
            rc = cli.console_main()
        finally:
            sys.argv, cli.main = saved_argv, saved_main
            for k, v in old.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v
        return rc, calls

    def test_the_console_script_hands_a_native_verb_to_the_engine(self):
        with tempfile.TemporaryDirectory() as tmp:
            stub, log = self._stub_engine(tmp)
            rc, calls = self._console(["floor", "--base", "HEAD"],
                                      {"OPEN_FLEET_BIN": str(stub), "OPEN_FLEET_ENGINE": None})
            self.assertEqual(rc, 5)
            self.assertEqual(calls, [])
            self.assertEqual(log.read_text(encoding="utf-8").split(), ["floor", "--base", "HEAD"])

    def test_the_console_script_stays_in_python_when_asked_or_for_a_python_verb(self):
        with tempfile.TemporaryDirectory() as tmp:
            stub, log = self._stub_engine(tmp)
            for argv, env in (
                (["floor", "--base", "HEAD"], {"OPEN_FLEET_BIN": str(stub), "OPEN_FLEET_ENGINE": "python"}),
                (["doctor", "--json"], {"OPEN_FLEET_BIN": str(stub), "OPEN_FLEET_ENGINE": None}),
                (["demo", "--include-first-run"], {"OPEN_FLEET_BIN": str(stub), "OPEN_FLEET_ENGINE": None}),
                (["demo", "--profile=posix"], {"OPEN_FLEET_BIN": str(stub), "OPEN_FLEET_ENGINE": None}),
            ):
                with self.subTest(argv=argv, engine=env["OPEN_FLEET_ENGINE"]):
                    rc, calls = self._console(argv, env)
                    self.assertEqual(rc, 0)
                    self.assertEqual(calls, [None])
                    self.assertFalse(log.exists())

    def test_an_engine_that_a_signal_ended_is_not_a_verdict(self):
        """AR-91 (#811): its negative return code left as an arbitrary exit status."""
        with tempfile.TemporaryDirectory() as tmp:
            stub, _ = self._stub_engine(tmp)
            stub.write_text("#!/bin/sh\nkill -9 $$\n", encoding="utf-8")
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                rc, calls = self._console(["floor", "--base", "HEAD"],
                                          {"OPEN_FLEET_BIN": str(stub), "OPEN_FLEET_ENGINE": None})
            self.assertEqual((rc, calls), (2, []))
            self.assertIn("was ended by signal 9 before it finished", err.getvalue())

    def test_the_installed_script_and_module_run_use_the_console_entry(self):
        pyproject = (ROOT / "pyproject.toml").read_text(encoding="utf-8")
        self.assertIn('open-fleet = "open_fleet.cli:console_main"', pyproject)
        dunder = (ROOT / "open_fleet" / "__main__.py").read_text(encoding="utf-8")
        self.assertIn("console_main", dunder)


if __name__ == "__main__":
    unittest.main()
