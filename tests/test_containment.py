"""Process containment (runtime/scripts/containment.py): the one helper every paid runner shares.

The assertions hold on any host. Where the process table shows a detached system binary's marker
(Linux, /proc/<pid>/environ), the sweep must end it and the strong probe must pass; where it hides
it (macOS's `ps -E`), the strong probe must refuse. Run on macOS and in a Linux container (PR #668).
"""
from __future__ import annotations

import contextlib
import errno
import importlib.util
import inspect
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
_spec = importlib.util.spec_from_file_location("containment_under_test", ROOT / "runtime" / "scripts" / "containment.py")
containment = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(containment)
_tables = importlib.util.spec_from_file_location("fixture_containment_tables",
                                                 ROOT / "tests" / "fixtures" / "containment_tables.py")
TABLES = importlib.util.module_from_spec(_tables)
_tables.loader.exec_module(TABLES)


def gone(pid, wait_s=5.0):
    """The process has exited (reaped, or a zombie this test reaps)."""
    end = time.monotonic() + wait_s
    while time.monotonic() < end:
        try:
            done, _status = os.waitpid(pid, os.WNOHANG)
        except ChildProcessError:
            return True
        if done:
            return True
        time.sleep(0.05)
    return False


class Detached(unittest.TestCase):
    def detached(self, argv, marker=containment.CALL_MARKER):
        """A process in a session of its own, carrying a fresh tag under `marker`: (tag, pid)."""
        tag = secrets.token_hex(16)
        proc = subprocess.Popen(argv, env=dict(os.environ, **{marker: tag}), start_new_session=True,
                                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(lambda: proc.poll() is None and (proc.kill(), proc.wait()))
        deadline = time.monotonic() + 3
        # Its marker shows once it has exec'd: on Linux the pid is in the table from the fork, with
        # the parent's environment, so waiting for the pid alone raced the exec (#675). A host blind
        # to it never shows the marker, and the wait ends at the deadline.
        while time.monotonic() < deadline:
            if proc.pid in containment.call_processes(containment.process_table(), tag=tag, marker=marker):
                break
            time.sleep(0.02)
        return tag, proc.pid


class TheMarkerFindsWhatLeftItsGroup(Detached):
    def test_a_detached_python_carrying_the_marker_is_swept(self):
        tag, pid = self.detached([sys.executable, "-c", "import time; time.sleep(60)"])
        self.assertIn(pid, containment.call_processes(containment.process_table(), tag=tag))
        self.assertTrue(containment.sweep(tag=tag))
        self.assertTrue(gone(pid), "the swept process lives")

    def test_a_dispatch_marker_is_its_own(self):
        tag, pid = self.detached([sys.executable, "-c", "import time; time.sleep(60)"], containment.DISPATCH_MARKER)
        table = containment.process_table()
        self.assertEqual(containment.call_processes(table, tag=tag), set(), "the call marker matched a dispatch tag")
        self.assertIn(pid, containment.call_processes(table, tag=tag, marker=containment.DISPATCH_MARKER))
        self.assertTrue(containment.sweep(tag=tag, marker=containment.DISPATCH_MARKER))
        self.assertTrue(gone(pid))

    def test_a_detached_system_binary_is_swept_where_the_table_shows_it_and_refused_where_not(self):
        sleep = shutil.which("sleep", path="/bin:/usr/bin")
        self.assertIsNotNone(sleep)
        tag, pid = self.detached([sleep, "60"])
        visible = pid in containment.call_processes(containment.process_table(), tag=tag)
        if visible:  # Linux: /proc/<pid>/environ shows every process this user owns
            self.assertTrue(containment.sweep(tag=tag))
            self.assertTrue(gone(pid), "a visible detached system binary outlived its sweep")
            self.assertIsNone(containment.containment_problem(), "a host that shows every marker refused")
        else:  # macOS: a system binary's environment is hidden, so nothing about it can be proven
            self.assertIsNotNone(containment.containment_problem(), "a host blind to a system binary passed")


MAIN_THREAD_EXITS = ROOT / "tests" / "fixtures" / "main_thread_exits.py"


def main_thread_has_exited(pid):
    """On Linux: /proc/<pid>/stat reads Z with more than one thread. Elsewhere the shape is not
    visible in a process table, so there is nothing to wait for."""
    try:
        fields = Path("/proc", str(pid), "stat").read_text().rsplit(")", 1)[-1].split()
    except OSError:
        return not os.path.exists("/proc/self/stat")
    return fields[0] == "Z" and int(fields[17]) > 1


class AProcessWhoseMainThreadExitedStillRuns(unittest.TestCase):
    """A main thread that left through pthread_exit reads Z while the process works on (AR-117)."""

    def test_it_is_in_the_table_with_the_environment_it_started_with(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        marker = Path(tmp.name) / "tick"
        tag = secrets.token_hex(16)
        proc = subprocess.Popen([sys.executable, str(MAIN_THREAD_EXITS), str(marker)],
                                env=dict(os.environ, **{containment.CALL_MARKER: tag}), start_new_session=True,
                                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(lambda: proc.poll() is None and (os.killpg(proc.pid, 9), proc.wait()))
        deadline = time.monotonic() + 10
        while not (main_thread_has_exited(proc.pid) and marker.exists()) and time.monotonic() < deadline:
            time.sleep(0.02)
        self.assertTrue(main_thread_has_exited(proc.pid), "the main thread never exited")
        size = marker.stat().st_size
        time.sleep(0.2)
        self.assertGreater(marker.stat().st_size, size, "the process stopped working")
        table = containment.process_table()
        # assertTrue, not assertIn: a failure must not print every process's environment.
        self.assertTrue(proc.pid in table, "a process that still runs is missing from the table")
        if os.path.exists("/proc/self/stat"):  # Linux: its environment is read from a live thread
            self.assertIn(proc.pid, containment.call_processes(table, tag=tag))
            self.assertTrue(f"{containment.CALL_MARKER}={tag}" in containment.environ_of(proc.pid),
                            "its environment was not read from the thread that still runs")
        else:  # macOS: the main thread's exit leaves no zombie row, so the plain listing applies
            self.assertIsNone(proc.poll())


# What the kernel answers for /proc/<pid>/task when that process has gone since /proc was listed:
# ENOENT once it is reaped (here: between pathlib's is_dir and its scandir), ESRCH when it goes
# while the path itself is walked (any call; the first is the stat behind is_dir).
GONE_SINCE_LISTED = {"reaped before its threads were listed": (errno.ENOENT, ("scandir", "listdir")),
                     "reaped while its path was walked": (errno.ESRCH, ("stat", "scandir", "listdir"))}


@contextlib.contextmanager
def thread_directories_vanish(number, calls):
    """Every /proc/<pid>/task answers errno `number` to the named `os` calls (ENOENT or ESRCH: a
    process that has gone since the listing). Every other path is read for real."""
    def answering(real):
        def call(path=".", *args, **kwargs):
            name = os.fspath(path) if isinstance(path, os.PathLike) else path
            if isinstance(name, str) and re.fullmatch(r"/proc/\d+/task", name):
                raise OSError(number, os.strerror(number), name)
            return real(path, *args, **kwargs)
        return call
    with contextlib.ExitStack() as stack:
        for name in calls:
            stack.enter_context(mock.patch.object(os, name, answering(getattr(os, name))))
        yield


class AProcessThatGoesMidScanNeverFailsTheTable(Detached):
    """A process can be reaped between the listing of /proc and the reading of its threads. That
    is one process gone, never a table that cannot be read: a sweep with nothing left to end said
    "not vouched" for it, in one shot, and a WIP-curve run stopped orphan-alive (CI job
    `floor (3.11, 6)` at 7ca9fd62). pathlib's glob lets the ENOENT out on Python 3.11 and the ESRCH
    out on 3.11 and 3.12. Off Linux the table comes from `ps` and no thread directory is ever
    listed, so the same assertions hold there."""

    def test_the_table_is_read_and_a_sweep_with_nothing_to_end_vouches(self):
        for how, (number, calls) in GONE_SINCE_LISTED.items():
            with self.subTest(how), thread_directories_vanish(number, calls):
                table = containment.process_table()
                # assertTrue, not assertIn: a failure must not print every process's environment.
                self.assertTrue(os.getpid() in table, "this process is missing from the table")
                self.assertTrue(containment.sweep(tag=secrets.token_hex(16)),
                                "nothing carries the marker, yet the sweep did not vouch")

    def test_a_live_marked_process_is_still_found_and_swept(self):
        for how, (number, calls) in GONE_SINCE_LISTED.items():
            tag, pid = self.detached([sys.executable, "-c", "import time; time.sleep(60)"])
            with self.subTest(how), thread_directories_vanish(number, calls):
                self.assertIn(pid, containment.call_processes(containment.process_table(), tag=tag),
                              "a live process carrying the marker read as gone")
                self.assertTrue(containment.sweep(tag=tag))
                self.assertTrue(gone(pid), "the swept process lives")


class AThreadDirectoryThatCannotBeReadStillFailsTheScan(unittest.TestCase):
    """Gone is one thing, unreadable another. A process whose main thread exited shows its marker
    only through a thread, so a thread directory that cannot be listed for a reason that is not
    "it has gone" (here: no descriptor left) hides a live process: the sweep must not vouch."""

    def test_a_live_process_whose_threads_cannot_be_listed_is_never_vouched_for(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        marker = Path(tmp.name) / "tick"
        tag = secrets.token_hex(16)
        proc = subprocess.Popen([sys.executable, str(MAIN_THREAD_EXITS), str(marker)],
                                env=dict(os.environ, **{containment.CALL_MARKER: tag}), start_new_session=True,
                                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(lambda: proc.poll() is None and (os.killpg(proc.pid, 9), proc.wait()))
        deadline = time.monotonic() + 10
        while not (main_thread_has_exited(proc.pid) and marker.exists()) and time.monotonic() < deadline:
            time.sleep(0.02)
        self.assertTrue(main_thread_has_exited(proc.pid), "the main thread never exited")
        with thread_directories_vanish(errno.EMFILE, ("scandir", "listdir")):
            vouched = containment.sweep(tag=tag)
        if os.path.exists("/proc/self/stat"):  # Linux: the marker is behind the unreadable directory
            self.assertFalse(vouched, "a sweep that could not list a live process's threads vouched")
        else:  # macOS: `ps` lists the process itself, so the sweep finds it and ends it
            self.assertTrue(vouched)
            self.assertTrue(gone(proc.pid), "the swept process lives")


class TheProbeAndTheSweepFailClosed(unittest.TestCase):
    def test_a_table_blind_to_system_binaries_is_refused(self):
        blind = TABLES.blind_to_system_binaries(containment.process_table)
        self.assertIsNotNone(containment.containment_problem(table=blind))

    def test_a_table_that_cannot_be_read_is_refused_and_vouches_for_nothing(self):
        def unreadable():
            raise OSError("no ps")
        self.assertIn("cannot be read", containment.containment_problem(table=unreadable))
        self.assertFalse(containment.sweep(tag=secrets.token_hex(16), table=unreadable))

    def test_the_markers_of_a_call_and_its_descendants(self):
        tag, other = "a" * 32, "b" * 32
        table = {
            10: (1, 10, ()),
            11: (10, 10, ()),
            12: (11, 12, ()),
            20: (1, 20, (f"{containment.CALL_MARKER}={tag}",)),
            21: (20, 21, ("PATH=/bin",)),
            30: (1, 30, (f"{containment.DISPATCH_MARKER}={tag}",)),
            40: (1, 40, (f"{containment.CALL_MARKER}={other}",)),
        }
        self.assertEqual(containment.call_processes(table, groups=(10,), tag=tag, exclude=(10,)), {11, 12, 20, 21})
        self.assertEqual(containment.call_processes(table, tag=tag, marker=containment.DISPATCH_MARKER), {30})


class LoadingNeverWritesIntoTheSources(unittest.TestCase):
    """PR #668 CI (F2): loading containment.py from runtime/scripts wrote its bytecode beside the
    sources (runtime/scripts/__pycache__), which CI caught because it does not set
    PYTHONDONTWRITEBYTECODE. Every loader of a runtime module this change owns loads without
    writing bytecode, whatever the environment says."""

    def copy(self):
        tmp = Path(__import__("tempfile").mkdtemp(prefix="of-containment-load-"))
        self.addCleanup(shutil.rmtree, tmp, True)
        repo = tmp / "repo"
        for d in ("runtime", "scripts"):
            shutil.copytree(ROOT / d, repo / d, ignore=shutil.ignore_patterns("__pycache__"))
        return repo

    def load(self, repo, rel):
        # The entry is compiled and run from source (no bytecode of its own); what it loads in turn,
        # through its own loaders, is what is checked.
        code = ("import importlib.util, sys; s = importlib.util.spec_from_file_location('m', sys.argv[1]); "
                "m = importlib.util.module_from_spec(s); src = open(sys.argv[1], encoding='utf-8').read(); "
                "exec(compile(src, sys.argv[1], 'exec'), m.__dict__)")
        env = {k: v for k, v in os.environ.items() if k != "PYTHONDONTWRITEBYTECODE"}  # as CI runs
        proc = subprocess.run([sys.executable, "-c", code, str(repo / rel)], env=env, capture_output=True, text=True,
                              timeout=120)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return sorted(str(p.relative_to(repo)) for p in (repo / "runtime").rglob("__pycache__/*"))

    def test_each_loader_leaves_no_bytecode_in_the_runtime(self):
        for rel in ("scripts/_ablation_run.py", "runtime/scripts/first_run.py", "scripts/wip_curve.py"):
            with self.subTest(loader=rel):
                self.assertEqual(self.load(self.copy(), rel), [], f"{rel} wrote bytecode into runtime/")


class TheLiveTierLiftsOnlyInsideAHarnessContainer(unittest.TestCase):
    """The container-based live harness (scripts/live_container.py): `live_disabled()` returns None
    only inside a container the launcher started. All three must hold: a container marker
    (/.dockerenv or /run/.containerenv), the launcher's attestation at ATTESTATION whose nonce is
    this container's own (the launcher names the container `of-live-<nonce>`), and the strong probe
    passing. Anywhere else every paid live path refuses as it did before the harness landed.
    `root`, `hostname` and `probe` are the Python-level seam; no environment variable or flag
    reaches the check."""

    NONCE = "0123456789abcdef" * 2

    def root(self, marker="/.dockerenv", nonce=NONCE, doc=None):
        root = Path(tempfile.mkdtemp(prefix="of-harness-root-"))
        self.addCleanup(shutil.rmtree, root, True)
        if marker:
            (root / marker.lstrip("/")).parent.mkdir(parents=True, exist_ok=True)
            (root / marker.lstrip("/")).write_text("", encoding="utf-8")
        if nonce or doc is not None:
            att = root / containment.ATTESTATION.lstrip("/")
            att.parent.mkdir(parents=True)
            body = doc if doc is not None else json.dumps({"schema": containment.ATTESTATION_SCHEMA, "nonce": nonce})
            att.write_text(body, encoding="utf-8")
        return root

    def problem(self, root, hostname=None, probe=lambda: None):
        name = containment.HARNESS_HOSTNAME + self.NONCE if hostname is None else hostname
        return containment.harness_problem(root=root, hostname=name, probe=probe)

    def test_the_harness_container_lifts_it(self):
        self.assertIsNone(self.problem(self.root()))
        self.assertIsNone(self.problem(self.root(marker="/run/.containerenv")), "podman's marker")

    def test_a_host_with_no_marker_and_no_nonce_refuses(self):
        self.assertIn("container marker", self.problem(self.root(marker=None, nonce=None), hostname="laptop"))

    def test_an_attestation_without_a_container_marker_refuses(self):
        self.assertIn("container marker", self.problem(self.root(marker=None)))

    def test_a_container_without_the_attestation_refuses(self):
        self.assertIn("attestation", self.problem(self.root(nonce=None)))

    def test_a_marker_with_a_wrong_nonce_refuses(self):
        why = self.problem(self.root(), hostname=containment.HARNESS_HOSTNAME + "f" * 32)
        self.assertIn("nonce", why)
        self.assertIn("nonce", self.problem(self.root(), hostname="some-other-container"))

    def test_a_malformed_attestation_refuses(self):
        for doc in ("not json", json.dumps({"schema": "other/1", "nonce": self.NONCE}),
                    json.dumps({"schema": containment.ATTESTATION_SCHEMA, "nonce": "short"}),
                    json.dumps([self.NONCE])):
            with self.subTest(doc=doc):
                self.assertIsNotNone(self.problem(self.root(doc=doc)))

    def test_a_failing_strong_probe_refuses_even_in_the_harness_container(self):
        why = self.problem(self.root(), probe=lambda: "the process table does not show a call's marker")
        self.assertIn("probe", why)

    def test_the_probe_runs_only_once_marker_and_attestation_hold(self):
        def probe():
            raise AssertionError("the probe launched processes on a host that is no harness container")
        self.assertIsNotNone(self.problem(self.root(marker=None), probe=probe))
        self.assertIsNotNone(self.problem(self.root(), hostname="laptop", probe=probe))

    def test_live_disabled_asks_the_harness_check_and_nothing_else(self):
        with mock.patch.object(containment, "harness_problem", lambda: None):
            self.assertIsNone(containment.live_disabled())
        with mock.patch.object(containment, "harness_problem", lambda: "no container marker"):
            why = containment.live_disabled()
        self.assertTrue(why.startswith(containment.LIVE_DISABLED), why)
        self.assertIn("no container marker", why)
        self.assertEqual(len(why.splitlines()), 1)

    def test_this_host_still_refuses_and_no_environment_reaches_the_check(self):
        # This process runs in no harness container: the refusal stands, whatever the environment
        # says. The check reads files, the UTS hostname and the process table, never a variable.
        lying = {"OF_LIVE": "1", "OF_LIVE_HARNESS": "1", "OF_LIVE_NONCE": self.NONCE, "container": "docker",
                 "HOSTNAME": containment.HARNESS_HOSTNAME + self.NONCE}
        with mock.patch.dict(os.environ, lying):
            why = containment.live_disabled()
        self.assertIsNotNone(why)
        self.assertTrue(why.startswith(containment.LIVE_DISABLED))
        for fn in (containment.harness_problem, containment.live_disabled):
            source = inspect.getsource(fn)
            self.assertNotRegex(source, r"os\.environ|getenv|environb", f"{fn.__name__} reads the environment")


if __name__ == "__main__":
    unittest.main()
