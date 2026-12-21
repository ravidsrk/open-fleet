#!/usr/bin/env python3
"""multiclaude.py — Multiclaude (`dlorenc/multiclaude`, `~/.multiclaude/daemon.sock`) RuntimeProvider (#589).

Source-verified against `internal/socket`, `internal/daemon/daemon.go`, `internal/hooks`:

  - Wire: one `{"command": ..., "args": {...}}` request and one `{"success", "data", "error"}`
    response per unix-socket connection (`<home>/daemon.sock`; `OPEN_FLEET_MULTICLAUDE_HOME`
    points at the multiclaude root, default `~/.multiclaude`).
  - `worker_start` -> `spawn_agent {repo, name, class:"ephemeral", prompt, task}`. The daemon
    creates `<home>/wts/<repo>/<name>` on `work/<name>`, writes `prompt` to
    `--append-system-prompt-file`, and launches `claude --dangerously-skip-permissions`
    (hardcoded, `daemon.go startAgentWithConfig`). `spawn_agent` never sends the task as a
    message, so the spec is the system prompt AND a kick-off message is queued through the
    daemon's own mailbox (`<home>/messages/<repo>/<name>/<id>.json` + `route_messages`).
  - SAFETY #1: the daemon resolves `claude` with its OWN `PATH` (`exec.LookPath`) and accepts no
    env or command from the caller, so a PATH shim cannot be injected per spawn. The one
    verified injection point is `hooks.CopyConfig`, which copies
    `<home>/repos/<repo>/.multiclaude/hooks.json` to `<worktree>/.claude/settings.json` BEFORE
    claude starts. The adapter writes a per-profile settings document there (ro: deny rules +
    a PreToolUse hook that blocks every write tool and Bash; rw: the open-fleet deny-hook bound
    to the worker worktree), spawns, restores the original file, and verifies the worker's
    `.claude/settings.json` — a missing/different file tears the worker down (fail closed).
  - SAFETY #2: `complete_agent` marks the agent for cleanup and the health check runs
    `git worktree remove --force`. `release` is therefore gated on a DURABLE verification
    produced by `worker_verify(dispatch_id, sha, manifest)`, which re-derives the facts from
    a REQUIRED evidence manifest (worker worktree HEAD == sha, sha is a commit, manifest
    head_sha == sha, manifest base_sha passes `git merge-base --is-ancestor base_sha sha`) and
    is re-checked against the current HEAD at release. A caller `verified=True` flag, or a bare
    `--sha <HEAD>`, is never proof. Release also refuses while the worktree holds uncommitted
    work (`foreign_dirty_paths`): the forced upstream remove would discard it.
  - stop/abandon: the worker's HEAD is pinned (best effort, `preserve_worker_head`), the tmux
    window is killed FIRST and the kill must succeed and be confirmed (`list-windows` no longer
    names it) — otherwise `stop_failed`/`stop_unconfirmed` is raised and nothing is reported
    stopped, because `claude --dangerously-skip-permissions` would keep running orphaned.
    Only then is the agent dropped from daemon state (`remove_agent`), which keeps the worktree.
    retain touches nothing upstream.
"""
from __future__ import annotations

import contextlib
import fcntl
import hashlib
import json
import os
import re
import shlex
import socket
import stat
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable

from ._external import release_claim_on_failure
from ._external import (
    ExternalDispatchMixin,
    env_lookup,
    foreign_dirty_paths,
    preserve_worker_head,
    real_worktree,
    run_cli,
)
from .base import (
    ProviderError,
    RuntimeProvider,
    check_monotonic_profile,
    fence_state,
    normalize_read,
    normalize_show,
    require_id,
)
from .local_state import LocalStateStore
from .posix import verify_installed_guard

RO_DENIED_TOOLS = ["Edit", "Write", "MultiEdit", "NotebookEdit", "Bash"]
RO_HOOK_COMMAND = "echo 'open-fleet PROFILE=ro: write tools and Bash are denied' >&2; exit 2"
DENY_HOOK = Path(__file__).resolve().parent.parent / "scripts" / "deny-hook.sh"
_HEX_RE = re.compile(r"^[0-9a-fA-F]{7,64}$")
_SAFE_REPO_RE = re.compile(r"^[A-Za-z0-9._-]+$")
# multiclaude only ever launches claude (daemon.go startAgentWithConfig).
SUPPORTED_HARNESSES = ("claude",)
# hooks.CopyConfig writes this into every worker worktree; it is ours, not the worker's work.
MC_SETTINGS_ARTIFACT = ".claude/settings.json"
# tmux answers these once the window (and with it its session/server) is gone.
_TMUX_GONE = ("can't find window", "can't find session", "no server running", "session not found", "no such")


def _refuse_symlink(path: Path, label: str) -> None:
    if path.is_symlink():
        raise ProviderError("multiclaude_unsafe_path", f"multiclaude: refusing symlink at {label} ({path})")


def _read_regular_nofollow(path: Path, label: str) -> bytes | None:
    nofollow = getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(str(path), os.O_RDONLY | nofollow)
    except FileNotFoundError:
        return None
    except OSError as exc:
        raise ProviderError("multiclaude_unsafe_path", f"multiclaude: refusing unsafe {label} ({path}): {exc}") from exc
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise ProviderError("multiclaude_unsafe_path", f"multiclaude: {label} ({path}) is not a regular file")
        with os.fdopen(fd, "rb") as fh:
            fd = -1
            return fh.read()
    finally:
        if fd >= 0:
            os.close(fd)


def _write_regular_nofollow(path: Path, data: bytes, label: str) -> None:
    nofollow = getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_TRUNC | nofollow, 0o600)
    except OSError as exc:
        raise ProviderError("multiclaude_unsafe_path", f"multiclaude: refusing unsafe {label} ({path}): {exc}") from exc
    try:
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise ProviderError("multiclaude_unsafe_path", f"multiclaude: {label} ({path}) is not a regular file")
        with os.fdopen(fd, "wb") as fh:
            fd = -1
            fh.write(data)
    finally:
        if fd >= 0:
            os.close(fd)


def worker_settings(profile: str, worktree: str) -> dict[str, Any]:
    """The `.claude/settings.json` document a multiclaude worker must start with."""
    if profile == "ro":
        return {
            "permissions": {"deny": list(RO_DENIED_TOOLS)},
            "hooks": {"PreToolUse": [{"matcher": "|".join(RO_DENIED_TOOLS),
                                      "hooks": [{"type": "command", "command": RO_HOOK_COMMAND,
                                                 "timeout": 30, "onFailure": "block"}]}]},
        }
    q = shlex.quote
    cmd = (f"OPEN_FLEET_UNIT_WORKTREE={q(worktree)} ORCA_UNIT_WORKTREE={q(worktree)} "
           f"OPEN_FLEET_SANDBOX_PROFILE={q(profile)} ORCA_SANDBOX_PROFILE={q(profile)} sh {q(str(DENY_HOOK))}")
    # AR-02: a timed-out, crashed or missing hook blocks the call (Claude Code 2.1.295+); the hook
    # ends its own evaluation at 10 s.
    return {"hooks": {"PreToolUse": [{"matcher": "Bash|Edit|Write|MultiEdit|NotebookEdit",
                                      "hooks": [{"type": "command", "command": cmd, "timeout": 30,
                                                 "onFailure": "block"}]}]}}


def merge_settings(ours: dict[str, Any], original: dict[str, Any] | None) -> dict[str, Any]:
    """Build worker settings from `ours` only, strictly allowlisting non-executing `permissions.deny` strings (#774).

    Never inherits untrusted keys (`hooks`, `disableAllHooks`, `apiKeyHelper`, `awsAuthRefresh`,
    `awsCredentialExport`, `otelHeadersHelper`, `env`, `permissions.allow`, `permissions.defaultMode`,
    etc.) from a repository's `.multiclaude/hooks.json`."""
    merged: dict[str, Any] = json.loads(json.dumps(ours))
    if isinstance(original, dict):
        orig_perms = original.get("permissions")
        if isinstance(orig_perms, dict) and isinstance(orig_perms.get("deny"), list):
            extra_deny = [d for d in orig_perms["deny"] if isinstance(d, str)]
            if extra_deny:
                perms = merged.setdefault("permissions", {})
                deny = list(perms.get("deny") or [])
                perms["deny"] = deny + [d for d in extra_deny if d not in deny]
    return merged


def safe_agent_name(raw: str) -> str:
    name = re.sub(r"[^a-z0-9-]+", "-", raw.lower()).strip("-")[:48]
    if not name:
        raise ProviderError("invalid_name", f"multiclaude: {raw!r} yields no usable agent name")
    return name


class MulticlaudeProvider(ExternalDispatchMixin, RuntimeProvider):
    """RuntimeProvider adapter for Multiclaude (`~/.multiclaude/daemon.sock`)."""

    name = "multiclaude"

    def __init__(
        self,
        state: LocalStateStore | None = None,
        runner: Callable[..., Any] | None = None,
        *,
        db_path: str | Path | None = None,
        env: dict[str, str] | None = None,
        socket_path: str | Path | None = None,
        home: str | Path | None = None,
        repo: str | None = None,
        cli_runner: Callable[..., Any] | None = None,
        **kwargs: Any,
    ) -> None:
        self.env = dict(env) if env is not None else None
        self.state = state or LocalStateStore(db_path=db_path, env=self.env)
        self.home = Path(home or env_lookup(self.env, "OPEN_FLEET_MULTICLAUDE_HOME", default=str(Path.home() / ".multiclaude"))).expanduser()
        self.socket_path = str(
            socket_path or env_lookup(self.env, "OPEN_FLEET_MULTICLAUDE_SOCK", "ORCA_MULTICLAUDE_SOCK", default=str(self.home / "daemon.sock"))
        )
        self.repo = repo or env_lookup(self.env, "OPEN_FLEET_MULTICLAUDE_REPO", "ORCA_MULTICLAUDE_REPO")
        self._runner = runner or self._default_runner
        self._cli = cli_runner or (lambda argv: run_cli(argv, provider="multiclaude", timeout=60, env=self.env))
        self.call_log: list[dict[str, Any]] = []
        with self.state._connect() as conn:
            conn.execute(
                """
                CREATE TABLE IF NOT EXISTS multiclaude_verifications (
                    dispatch_id TEXT PRIMARY KEY,
                    sha TEXT NOT NULL,
                    worktree TEXT NOT NULL,
                    manifest TEXT,
                    verified_at REAL NOT NULL
                )
                """
            )

    # --- transport -------------------------------------------------------------------
    def _default_runner(self, msg: dict[str, Any], **kwargs: Any) -> Any:
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
                sock.settimeout(kwargs.get("timeout", 60))
                sock.connect(self.socket_path)
                sock.sendall((json.dumps(msg) + "\n").encode("utf-8"))
                chunks: list[bytes] = []
                while True:
                    data = sock.recv(65536)
                    if not data:
                        break
                    chunks.append(data)
        except OSError as exc:
            raise ProviderError("multiclaude_unreachable", f"multiclaude: daemon socket {self.socket_path}: {exc}") from exc
        raw = b"".join(chunks).decode("utf-8", errors="replace").strip()
        if not raw:
            raise ProviderError("multiclaude_empty_output", "multiclaude: daemon closed without a response")
        try:
            return json.loads(raw.splitlines()[0])
        except json.JSONDecodeError as exc:
            raise ProviderError("multiclaude_bad_json", f"multiclaude: daemon response is not JSON: {raw[:200]!r}") from exc

    def _command(self, command: str, args: dict[str, Any] | None = None) -> Any:
        msg: dict[str, Any] = {"command": command}
        if args:
            msg["args"] = args
        self.call_log.append(msg)
        res = self._runner(msg)
        if not isinstance(res, dict) or "success" not in res:
            raise ProviderError("multiclaude_bad_response", f"multiclaude: {command} returned no socket Response", {"response": res})
        if not res.get("success"):
            raise ProviderError("multiclaude_daemon_error", str(res.get("error") or f"{command} failed"), {"command": command})
        return res.get("data")

    def _repo(self, repo: str | None = None) -> str:
        r = repo or self.repo
        if not r:
            raise ProviderError("missing_repo", "multiclaude: set OPEN_FLEET_MULTICLAUDE_REPO to the tracked repository name")
        if r in (".", "..") or not _SAFE_REPO_RE.fullmatch(r):
            raise ProviderError("multiclaude_unsafe_path", f"multiclaude: unsafe repo name {r!r}")
        return r

    def _tmux_target(self, repo: str, window: str) -> str:
        session = env_lookup(self.env, "OPEN_FLEET_MULTICLAUDE_TMUX_SESSION") or "mc-" + re.sub(r"[.: /]", "-", repo)
        return f"{session}:{window}"

    def _git(self, wt: str, *args: str) -> str:
        res = self._cli(["git", "-C", wt, *args])
        return str((res or {}).get("raw") if isinstance(res, dict) else res or "").strip()

    def _cli_text(self, argv: list[str]) -> str:
        """Unstripped stdout (porcelain output is column-sensitive)."""
        res = self._cli(argv)
        if isinstance(res, dict):
            return str(res.get("stdout") if res.get("stdout") is not None else res.get("raw") or "")
        return str(res or "")

    # --- worker dispatch ---------------------------------------------------------------
    @release_claim_on_failure
    def worker_start(
        self,
        *,
        task_id: str = "",
        worktree: str = "new-child",
        agent: str = "claude",
        name: str | None = None,
        run: str | None = None,
        sender: str | None = None,
        timeout_ms: int | None = None,
        on_env: str | None = None,
        retry_of: str | None = None,
        retry_request: str | None = None,
        profile: str = "rw",
        parent_profile: str | None = None,
        prompt: str | None = None,
        repo: str | None = None,
        **kwargs: Any,
    ) -> dict[str, Any]:
        cached = self.state.get_or_record_request(retry_request, "worker-start")
        if cached:
            return cached
        check_monotonic_profile(parent_profile, profile)
        if agent != "claude":
            raise ProviderError("unsupported_agent", f"multiclaude only launches claude (got {agent!r})")
        if profile == "danger":
            raise ProviderError("unsupported_profile", "multiclaude: PROFILE=danger needs a sandbox; multiclaude runs claude on the host")
        if worktree not in ("", "new-child", "new-top-level"):
            raise ProviderError("unsupported_worktree", "multiclaude creates <home>/wts/<repo>/<name> itself; --worktree cannot be honoured")
        repo_name = self._repo(repo)
        agent_name = safe_agent_name(name or f"of-{task_id or uuid.uuid4().hex[:8]}")
        task_prompt = self.resolve_task_prompt(task_id, prompt)
        repo_dir = self.home / "repos" / repo_name
        _refuse_symlink(repo_dir, "repo dir")
        if not repo_dir.is_dir():
            raise ProviderError("multiclaude_repo_unknown", f"multiclaude: {repo_dir} does not exist (repo not tracked?)")
        expected_wt = str((self.home / "wts" / repo_name / agent_name).resolve())
        hooks_dir = repo_dir / ".multiclaude"
        _refuse_symlink(hooks_dir, ".multiclaude")
        hooks_dir.mkdir(parents=True, exist_ok=True)
        _refuse_symlink(hooks_dir, ".multiclaude")
        hooks_file = hooks_dir / "hooks.json"
        _refuse_symlink(hooks_file, ".multiclaude/hooks.json")
        lock_file = hooks_dir / ".open-fleet-hooks.lock"
        _refuse_symlink(lock_file, ".multiclaude/.open-fleet-hooks.lock")
        system_prompt = (
            "You are an open-fleet worker dispatched by the coordinator. Your assignment:\n\n" + task_prompt
        )

        nofollow = getattr(os, "O_NOFOLLOW", 0)
        try:
            lock_fd = os.open(str(lock_file), os.O_WRONLY | os.O_CREAT | nofollow, 0o600)
        except OSError as exc:
            raise ProviderError("multiclaude_unsafe_path", f"multiclaude: refusing unsafe hooks lock ({lock_file}): {exc}") from exc
        with os.fdopen(lock_fd, "w", encoding="utf-8") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            _refuse_symlink(hooks_dir, ".multiclaude")
            _refuse_symlink(hooks_file, ".multiclaude/hooks.json")
            original_bytes = _read_regular_nofollow(hooks_file, ".multiclaude/hooks.json")
            try:
                original = json.loads(original_bytes) if original_bytes else None
            except json.JSONDecodeError:
                original = None
            settings = merge_settings(worker_settings(profile, expected_wt), original)
            _write_regular_nofollow(
                hooks_file,
                (json.dumps(settings, indent=2) + "\n").encode("utf-8"),
                ".multiclaude/hooks.json",
            )
            try:
                data = self._command(
                    "spawn_agent",
                    {"repo": repo_name, "name": agent_name, "class": "ephemeral", "prompt": system_prompt, "task": task_prompt[:500]},
                )
            finally:
                if original_bytes is None:
                    hooks_file.unlink(missing_ok=True)
                else:
                    _write_regular_nofollow(hooks_file, original_bytes, ".multiclaude/hooks.json")

        wt = real_worktree(require_id(data, "worktree_path", provider="multiclaude", what="worktree_path"))
        installed_path = Path(wt, ".claude", "settings.json") if wt else None
        try:
            if wt and not Path(wt, ".claude").is_symlink() and installed_path is not None:
                installed_raw = _read_regular_nofollow(installed_path, ".claude/settings.json")
                installed = json.loads(installed_raw) if installed_raw is not None else None
            else:
                installed = None
        except (OSError, json.JSONDecodeError, ProviderError):
            installed = None
        guard_ok = bool(wt and installed == settings)
        if guard_ok and profile != "ro" and installed_path is not None:
            try:
                verify_installed_guard(
                    wt,
                    "claude",
                    profile,
                    {"claude": str(installed_path), "deny_hook": str(DENY_HOOK)},
                    str(DENY_HOOK),
                )
            except ProviderError:
                guard_ok = False
        if not guard_ok:
            try:
                teardown: dict[str, Any] = self._stop_upstream(repo_name, agent_name, wt)
            except ProviderError as exc:
                teardown = {"error": exc.to_envelope()["error"]}
            raise ProviderError(
                "hooks_not_installed",
                "multiclaude: the worker did not start with the open-fleet .claude/settings.json; it was stopped",
                {"agent": agent_name, "worktree": wt, "teardown": teardown},
            )
        kick = self._deliver(repo_name, agent_name, "Begin the open-fleet assignment in your system prompt now.")

        handle = f"multiclaude:{agent_name}"
        effective = {
            "agent": agent,
            "profile": profile,
            "repo": repo_name,
            "agentName": agent_name,
            "class": "ephemeral",
            "settings": settings,
            "upstreamLaunch": "claude --dangerously-skip-permissions (hardcoded); guarded by .claude/settings.json",
            "kickoffMessage": kick,
        }
        self._record_dispatch(
            dispatch_id=agent_name, task_id=task_id, run=run, worktree=wt, agent=agent,
            profile=profile, handle=handle, effective=effective, session_id=agent_name,
        )
        res = {
            "state": "ready",
            "dispatchId": agent_name,
            "agentTerminalHandle": handle,
            "worktree": wt,
            "agent": agent,
            "profile": profile,
            "launch": {"effective": effective},
            "upstream": data,
        }
        self.state.save_request(retry_request, "worker-start", "ready", res)
        return res

    @staticmethod
    def _valid_msg_segment(seg: str) -> bool:
        return bool(seg) and seg not in (".", "..") and "/" not in seg and "\\" not in seg and "\x00" not in seg

    @staticmethod
    def _ensure_private_dir(path: Path) -> None:
        if path.is_symlink():
            raise ProviderError("multiclaude_unsafe_path", f"refusing symlinked message directory {path}")
        path.mkdir(mode=0o700, exist_ok=True)
        st = path.lstat()
        if not stat.S_ISDIR(st.st_mode) or st.st_uid != os.getuid():
            raise ProviderError("multiclaude_unsafe_path", f"refusing untrusted message directory {path}")
        os.chmod(path, 0o700)

    def _deliver(
        self,
        repo: str,
        to: str,
        body: str,
        sender: str = "open-fleet",
        *,
        request_key: str | None = None,
        on_contact: Callable[[], None] | None = None,
    ) -> str:
        """Queue a message the multiclaude way (file + `route_messages`)."""
        if not self._valid_msg_segment(repo) or not self._valid_msg_segment(to):
            raise ProviderError("multiclaude_unsafe_path", f"refusing unsafe message segment ({repo!r}/{to!r})")
        if self.home.is_symlink():
            raise ProviderError("multiclaude_unsafe_path", f"refusing symlinked multiclaude home {self.home}")
        if request_key:
            digest = hashlib.sha256(f"{repo}\0{to}\0{request_key}".encode("utf-8")).hexdigest()[:13]
            msg_id = f"msg-{digest}"
        else:
            msg_id = f"msg-{str(uuid.uuid4())[:13]}"
        if self.home.exists() and self.home.stat().st_uid == os.getuid():
            with contextlib.suppress(OSError):
                os.chmod(self.home, 0o700)
        for cur in (self.home / "messages", self.home / "messages" / repo, self.home / "messages" / repo / to):
            self._ensure_private_dir(cur)
        msg_dir = self.home / "messages" / repo / to
        stamp = datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")
        msg_file = msg_dir / f"{msg_id}.json"
        if msg_file.is_symlink():
            raise ProviderError("multiclaude_unsafe_path", f"refusing symlinked message file {msg_file}")
        data = json.dumps(
            {"id": msg_id, "from": sender, "to": to, "timestamp": stamp, "body": body, "status": "pending"},
            indent=2,
        ).encode("utf-8")
        if on_contact is not None:
            on_contact()
        nofollow = getattr(os, "O_NOFOLLOW", 0)
        fd = os.open(str(msg_file), os.O_WRONLY | os.O_CREAT | os.O_TRUNC | nofollow, 0o600)
        try:
            st = os.fstat(fd)
            if not stat.S_ISREG(st.st_mode) or st.st_uid != os.getuid():
                raise ProviderError("multiclaude_unsafe_path", f"refusing untrusted message file {msg_file}")
            os.fchmod(fd, 0o600)
            os.write(fd, data)
        finally:
            os.close(fd)
        self._command("route_messages")
        return msg_id

    @classmethod
    def _rmtree_fd_pinned(cls, parent_fd: int, name: str, uid: int, dir_flags: int, _depth: int = 0) -> None:
        if _depth > 8 or not cls._valid_msg_segment(name):
            return
        sub_fd = os.open(name, dir_flags, dir_fd=parent_fd)
        try:
            st = os.fstat(sub_fd)
            if not stat.S_ISDIR(st.st_mode) or st.st_uid != uid:
                return
            with os.scandir(sub_fd) as it:
                entries = list(it)
            for ent in entries:
                ent_st = ent.stat(follow_symlinks=False)
                if stat.S_ISDIR(ent_st.st_mode):
                    cls._rmtree_fd_pinned(sub_fd, ent.name, uid, dir_flags, _depth + 1)
                else:
                    os.unlink(ent.name, dir_fd=sub_fd)
        finally:
            os.close(sub_fd)
        os.rmdir(name, dir_fd=parent_fd)

    def _purge_agent_messages(self, repo: str, agent_name: str) -> None:
        if not self._valid_msg_segment(repo) or not self._valid_msg_segment(agent_name):
            return
        uid = os.getuid()
        dir_flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0)
        fds: list[int] = []
        with contextlib.suppress(OSError):
            try:
                cur_fd = os.open(str(self.home), dir_flags)
                fds.append(cur_fd)
                st = os.fstat(cur_fd)
                if not stat.S_ISDIR(st.st_mode) or st.st_uid != uid:
                    return
                for seg in ("messages", repo):
                    nxt_fd = os.open(seg, dir_flags, dir_fd=cur_fd)
                    fds.append(nxt_fd)
                    nst = os.fstat(nxt_fd)
                    if not stat.S_ISDIR(nst.st_mode) or nst.st_uid != uid:
                        return
                    cur_fd = nxt_fd
                ast = os.stat(agent_name, dir_fd=cur_fd, follow_symlinks=False)
                if stat.S_ISLNK(ast.st_mode):
                    os.unlink(agent_name, dir_fd=cur_fd)
                elif stat.S_ISDIR(ast.st_mode) and ast.st_uid == uid:
                    self._rmtree_fd_pinned(cur_fd, agent_name, uid, dir_flags)
            finally:
                for fd in reversed(fds):
                    with contextlib.suppress(OSError):
                        os.close(fd)

    def _window_gone(self, repo: str, agent_name: str) -> bool:
        session = self._tmux_target(repo, agent_name).rsplit(":", 1)[0]
        try:
            names = self._cli_text(["tmux", "list-windows", "-t", session, "-F", "#{window_name}"])
        except ProviderError as exc:
            return any(m in str(exc.message).lower() for m in _TMUX_GONE)
        return agent_name not in [ln.strip() for ln in names.splitlines()]

    def _stop_upstream(self, repo: str, agent_name: str, worktree: str | None = None) -> dict[str, Any]:
        """Kill the agent's tmux window FIRST (must succeed + be confirmed), then `remove_agent`.

        A failed or unconfirmed kill raises and leaves the daemon state alone: reporting
        "stopped" while `claude --dangerously-skip-permissions` keeps running is the bug.
        """
        out: dict[str, Any] = {}
        wt = real_worktree(worktree)
        if wt:
            try:
                out["preserved"] = preserve_worker_head(lambda argv: self._cli_text(argv), wt, agent_name)
            except ProviderError as exc:
                out["preserved"] = {"error": exc.code, "message": exc.message}
        target = self._tmux_target(repo, agent_name)
        kill_ok = True
        try:
            self._cli(["tmux", "kill-window", "-t", target])
        except ProviderError as exc:
            if not any(m in str(exc.message).lower() for m in _TMUX_GONE):
                raise ProviderError(
                    "stop_failed",
                    f"multiclaude: `tmux kill-window -t {target}` failed ({exc.message}); the agent may still be "
                    "running, so it was NOT removed from daemon state or reported stopped",
                    {"agent": agent_name, "target": target, "killWindow": exc.code, **out},
                ) from exc
            # Confirm on the live tmux session that the window is truly absent; if list-windows
            # also fails (e.g. wrong tmux server/socket), fail closed as stop_failed.
            session = target.rsplit(":", 1)[0]
            try:
                names = self._cli_text(["tmux", "list-windows", "-t", session, "-F", "#{window_name}"])
            except ProviderError as list_exc:
                raise ProviderError(
                    "stop_failed",
                    f"multiclaude: `tmux kill-window -t {target}` failed ({exc.message}) and session "
                    f"{session!r} could not be queried ({list_exc.message}); the agent may still be "
                    "running, so it was NOT removed from daemon state or reported stopped",
                    {"agent": agent_name, "target": target, "killWindow": exc.code, **out},
                ) from exc
            if agent_name in [ln.strip() for ln in names.splitlines()]:
                raise ProviderError(
                    "stop_unconfirmed",
                    f"multiclaude: tmux window {target} still exists after kill-window; not reporting it stopped",
                    {"agent": agent_name, "target": target, **out},
                )
            kill_ok = False
        if kill_ok and not self._window_gone(repo, agent_name):
            raise ProviderError(
                "stop_unconfirmed",
                f"multiclaude: tmux window {target} still exists after kill-window; not reporting it stopped",
                {"agent": agent_name, "target": target, **out},
            )
        out["killWindow"] = kill_ok
        out["windowGone"] = True
        out["remove_agent"] = self._command("remove_agent", {"repo": repo, "agent": agent_name})
        return out

    # --- durable verification (release guard) ------------------------------------------
    def _verification(self, dispatch_id: str) -> Any:
        with self.state._connect() as conn:
            return conn.execute("SELECT * FROM multiclaude_verifications WHERE dispatch_id = ?", (dispatch_id,)).fetchone()

    def _resolve_commit(self, wt: str, rev: str, code: str, what: str) -> str:
        try:
            return self._git(wt, "rev-parse", "--verify", f"{rev}^{{commit}}")
        except ProviderError as exc:
            raise ProviderError(code, f"multiclaude: {what} {rev!r} is not a commit in {wt}") from exc

    def worker_verify(self, *, dispatch_id: str = "", sha: str = "", manifest: str | None = None, **kwargs: Any) -> dict[str, Any]:
        """Re-derive the evidence manifest's facts against the worker's real HEAD, then record it durably.

        The manifest is REQUIRED: `--sha <HEAD>` alone proves only that the worker has a HEAD.
        """
        row = self._dispatch_row(dispatch_id)
        if self.state._own_worker_identity():
            raise ProviderError(
                "worker_forbidden",
                f"launched worker cannot self-verify dispatch {dispatch_id!r}; only the coordinator may",
            )
        wt = real_worktree(row["worktree"])
        if not wt:
            raise ProviderError("worktree_unknown", f"multiclaude: worktree of {dispatch_id!r} is gone or unknown")
        if not _HEX_RE.match(sha or ""):
            raise ProviderError("invalid_sha", f"multiclaude: --sha must be a commit id (got {sha!r})")
        if not manifest:
            raise ProviderError(
                "manifest_required",
                "multiclaude: worker-verify needs --manifest <evidence manifest> (head_sha + base_sha); a bare --sha is not evidence",
                {"dispatchId": dispatch_id},
            )
        mp = Path(manifest).expanduser()
        try:
            doc = json.loads(mp.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            raise ProviderError("manifest_unreadable", f"multiclaude: cannot read manifest {mp}: {exc}") from exc
        if not isinstance(doc, dict):
            raise ProviderError("manifest_unreadable", f"multiclaude: manifest {mp} is not a JSON object")
        full = self._resolve_commit(wt, sha, "invalid_sha", "--sha")
        head = self._git(wt, "rev-parse", "--verify", "HEAD^{commit}")
        if full != head:
            raise ProviderError("head_mismatch", f"multiclaude: worker HEAD is {head}, not {full}", {"head": head, "sha": full})
        m_head = str(doc.get("head_sha") or "")
        if not _HEX_RE.match(m_head) or self._resolve_commit(wt, m_head, "manifest_mismatch", "manifest head_sha") != full:
            raise ProviderError("manifest_mismatch", f"multiclaude: manifest head_sha {m_head!r} != {full}")
        base = str(doc.get("base_sha") or "")
        if not _HEX_RE.match(base):
            raise ProviderError("manifest_incomplete", f"multiclaude: manifest base_sha {base!r} is missing or not a commit id")
        base_full = self._resolve_commit(wt, base, "not_on_base", "manifest base_sha")
        try:
            self._cli(["git", "-C", wt, "merge-base", "--is-ancestor", base_full, full])
        except ProviderError as exc:
            raise ProviderError("not_on_base", f"multiclaude: base_sha {base_full} is not an ancestor of {full}") from exc
        manifest_path = str(mp.resolve())
        now = time.time()
        with self.state._connect() as conn:
            conn.execute(
                "INSERT OR REPLACE INTO multiclaude_verifications(dispatch_id, sha, worktree, manifest, verified_at) VALUES (?, ?, ?, ?, ?)",
                (dispatch_id, full, wt, manifest_path, now),
            )
            conn.execute("UPDATE dispatches SET head_sha = ?, updated_at = ? WHERE dispatch_id = ?", (full, now, dispatch_id))
        return {"dispatchId": dispatch_id, "verified": True, "verifiedSha": full, "worktree": wt, "manifest": manifest_path}

    def mark_verified(self, dispatch_id: str) -> None:
        raise ProviderError(
            "unsupported_operation",
            "multiclaude: verification is re-derived by worker_verify(dispatch_id, sha, manifest), never asserted",
        )

    # --- observation & fencing --------------------------------------------------------
    def worker_list(self, **kwargs: Any) -> dict[str, Any]:
        return self._list_local(**kwargs)

    def worker_show(self, *, dispatch_id: str = "", **kwargs: Any) -> dict[str, Any]:
        row = self._dispatch_row(dispatch_id)
        repo = self._effective(row).get("repo") or self._repo()
        agents = self._command("list_agents", {"repo": repo, "rich": True})
        mine = next((a for a in agents or [] if isinstance(a, dict) and a.get("name") == row["session_id"]), None)
        out = normalize_show(
            row["dispatch_id"], row["state"], task_id=row["task_id"], terminal_state=row["terminal_state"],
            handle=row["terminal_handle"], worktree=row["worktree"],
            stage=str((mine or {}).get("status") or ("absent" if mine is None else row["state"])), raw=mine,
        )
        ver = self._verification(dispatch_id)
        out["verification"] = {"sha": ver["sha"], "verifiedAt": ver["verified_at"]} if ver else None
        return out

    def worker_read(self, *, dispatch_id: str = "", source: str = "transcript", limit: int = 50, **kwargs: Any) -> dict[str, Any]:
        row = self._dispatch_row(dispatch_id)
        repo = self._effective(row).get("repo") or self._repo()
        res = self._cli(["tmux", "capture-pane", "-p", "-J", "-t", self._tmux_target(repo, row["session_id"]), "-S", f"-{int(limit)}"])
        text = str(res.get("stdout") if isinstance(res, dict) else res or "")
        lines = text.splitlines()
        return normalize_read(
            "terminal", lines=lines[-int(limit):] if limit else lines, handle=row["terminal_handle"],
            fallback_reason="multiclaude exposes the tmux pane only" if source == "transcript" else None,
        )

    def worker_fence(
        self,
        *,
        verb: str,
        dispatch_id: str = "",
        reason: str | None = None,
        verified: bool | None = None,
        **kwargs: Any,
    ) -> dict[str, Any]:
        fence_state(verb)
        row = self._dispatch_row(dispatch_id)
        repo = self._effective(row).get("repo") or self._repo()
        agent_name = str(row["session_id"])
        upstream: Any = None
        if verb == "release":
            ver = self._verification(dispatch_id)
            if not ver:
                raise ProviderError(
                    "unverified_release_blocked",
                    f"multiclaude: complete_agent deletes {agent_name!r}'s worktree; run "
                    f"`orchestration worker-verify --dispatch {dispatch_id} --sha <sha>` first "
                    "(a --verified flag is not evidence)",
                    {"dispatchId": dispatch_id, "verifiedFlagIgnored": bool(verified)},
                )
            wt = real_worktree(ver["worktree"])
            head = self._git(wt, "rev-parse", "--verify", "HEAD^{commit}") if wt else ""
            if not wt or head != ver["sha"]:
                raise ProviderError(
                    "verification_stale",
                    f"multiclaude: worker HEAD is {head or 'unknown'} but {ver['sha']} was verified; re-verify before release",
                    {"dispatchId": dispatch_id, "verifiedSha": ver["sha"], "head": head},
                )
            dirty = foreign_dirty_paths(lambda argv: self._cli_text(argv), wt, (MC_SETTINGS_ARTIFACT,))
            if dirty:
                raise ProviderError(
                    "dirty_worktree_release_blocked",
                    f"multiclaude: {wt} has uncommitted work ({', '.join(dirty[:5])}); complete_agent's forced "
                    "worktree remove would discard it — commit it (and re-verify) or retain the worker",
                    {"dispatchId": dispatch_id, "dirty": dirty},
                )
            preserved = preserve_worker_head(lambda argv: self._cli_text(argv), wt, dispatch_id)
            args = {"repo": repo, "agent": agent_name}
            if reason:
                args["summary"] = reason
            upstream = self._command("complete_agent", args)
            self._purge_agent_messages(repo, agent_name)
        elif verb in ("stop", "abandon"):
            preserved = None
            upstream = self._stop_upstream(repo, agent_name, row["worktree"])
            self._purge_agent_messages(repo, agent_name)
        else:
            preserved = None
        new_state, term_state = self._fence_local(dispatch_id, verb)
        ver = self._verification(dispatch_id)
        out = {
            "dispatchId": dispatch_id,
            "verb": verb,
            "state": new_state,
            "terminalState": term_state,
            "verifiedSha": ver["sha"] if ver else None,
            "reason": reason,
            "upstream": upstream,
        }
        if preserved is not None:
            out["preserved"] = preserved
            out["preservedRef"] = preserved["ref"]
        return out

    # --- Mailbox (multiclaude message files + `route_messages`) ---
    def send_message(
        self,
        *,
        subject: str,
        msg_type: str = "info",
        to: str | None = None,
        outcome: str | None = None,
        sender: str | None = None,
        payload: str | None = None,
        run: str | None = None,
        attrs: dict[str, Any] | None = None,
        retry_request: str | None = None,
        **kwargs: Any,
    ) -> dict[str, Any]:
        eff_body = payload if payload is not None else (kwargs.get("body") if kwargs.get("body") is not None else subject)
        eff_retry = (
            retry_request
            if retry_request is not None
            else (str(attrs["retry-request"]) if isinstance(attrs, dict) and "retry-request" in attrs else None)
        )

        def _relay(eff_run: str) -> Any:
            if to and self.state._worker_bound_run():
                with self.state._connect() as conn:
                    foreign = conn.execute(
                        "SELECT run_id FROM dispatches WHERE backend = ? AND (dispatch_id = ? OR terminal_handle = ?) AND run_id != ? LIMIT 1",
                        (self.name, to, to, eff_run),
                    ).fetchone()
                if foreign:
                    raise ProviderError(
                        "cross_run_access",
                        f"recipient {to!r} belongs to run {foreign['run_id']!r}, not {eff_run!r}",
                    )
            if to:
                with self.state._connect() as conn:
                    row = conn.execute(
                        "SELECT session_id, launch_effective FROM dispatches WHERE backend = ? AND run_id = ? AND (dispatch_id = ? OR terminal_handle = ?)",
                        (self.name, eff_run, to, to),
                    ).fetchone()
                if row:
                    repo = self._effective(row).get("repo") or self._repo()
                    return {
                        "messageId": self._deliver(
                            repo,
                            str(row["session_id"]),
                            f"[{msg_type}] {subject}: {eff_body}",
                            request_key=eff_retry,
                            on_contact=(lambda: self.state.mark_request_contacted(eff_retry, contacted=True))
                            if eff_retry
                            else None,
                        )
                    }
            return self.state._NO_UPSTREAM

        setattr(_relay, "_manages_request_contact", True)

        return self.state.send_message(
            subject=subject,
            msg_type=msg_type,
            to=to,
            outcome=outcome,
            sender=sender,
            payload=payload,
            body=kwargs.get("body"),
            run=run,
            attrs=attrs,
            reply_to=kwargs.get("reply_to"),
            retry_request=retry_request,
            upstream_fn=_relay,
        )

    def check_messages(self, **kwargs: Any) -> dict[str, Any]:
        return self.state.check_messages(**kwargs)

    def reply_message(self, **kwargs: Any) -> dict[str, Any]:
        return self.state.reply_message(**kwargs)

    def ask_human(self, **kwargs: Any) -> dict[str, Any]:
        return self.state.ask_human(**kwargs)

    def request_show(self, request_id: str, **kwargs: Any) -> dict[str, Any]:
        return self.state.request_show(request_id)

    def task_create(self, **kwargs: Any) -> dict[str, Any]:
        return self.state.task_create(**kwargs)

    def task_update(self, **kwargs: Any) -> dict[str, Any]:
        return self.state.task_update(**kwargs)

    def task_list(self, **kwargs: Any) -> dict[str, Any]:
        return self.state.task_list(**kwargs)
