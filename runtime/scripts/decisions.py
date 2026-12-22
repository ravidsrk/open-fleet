#!/usr/bin/env python3
"""Writer, reader and validator for the DECISIONS log.

``docs/DECISIONS.md`` was a parser without a writer: the scope-gated review
playbook reads it mechanically to decide whether a lens has earned its
auto-gate-off, but every line was hand-typed, so two coordinators could disagree
about the same log. This is the writer, and the same rules run as a check over a
file somebody else wrote.

Line format (runtime/ledger-contract.md, "DECISIONS log")::

    ts · gate-or-ask-id · class · answer · why · task_id?

``·`` (U+00B7) separates fields; the trailing ``task_id`` is optional. ``class``
is one of ``mechanical`` (one defensible answer), ``taste`` (reasonable
disagreement, reversible) or ``one-way`` (hard to reverse or out of authority).

What ``append`` refuses to write, and why each refusal exists:

* an unknown class, an empty id, an empty answer, or an empty ``why`` -- a
  decision nobody can reconstruct is not a record, and "why" is the field that
  makes the log re-readable by a fresh coordinator;
* a field containing ``·`` or a newline -- one record, one line;
* anything shaped like a credential (see ``SECRET_SHAPES``) -- the log is
  committed and permanent, so a pasted token in a "why" is permanent too. The
  refusal names the shape, never the value;
* a line whose text matches the one-way keyword net in
  ``runtime/one-way-doors.json`` but whose class is NOT ``one-way`` -- an agent
  must not be able to reclassify its own gate by choosing a milder word;
* a ``one-way`` line with no human source -- one-way doors are human-only, so
  the line must carry ``[source=human:<name>]`` as the suffix of the ``why``
  field (which keeps the format at six fields). Only the append-time
  ``--source`` flag supplies it: the same text typed into ``--why`` prose is
  refused, because a worker can type any prose. The name records who the
  coordinator states granted the door; without a pinned key it is a
  record-format check, not identity authentication. Committing the human's
  ed25519 public key as ``.orca/human-grant-pubkey`` turns authentication on:
  append then requires ``--grant-sig`` (produced by ``sign-grant`` with the
  human's seed, kept off every repo and worker via ``grant-keygen``), the
  signature binds ts+id+class+answer+why+task (payload v2), and ``check``
  verifies every recorded signature (a signed line with no pinned key fails
  closed);
* under a pinned key, a ``one-way`` line with NO signature -- ``validate``,
  not only ``append``, requires one, so ``check`` fails a hand-written
  unsigned grant and ``active`` does not list it (2026-10-23 review, P1-8).
  A one-way line written before the pin landed must be re-signed
  (``sign-grant --ts <its own ts>``) or it no longer stands;
* a timestamp more than ``MAX_FUTURE_SKEW_SECONDS`` ahead of now -- ``active`` ranks by
  ``ts``, so ``--ts 2099-…`` out-ranked every later human ``deny`` (P2-3).

Payload v2 (P2-3): v1 signed id/answer/why/task only, so a signed ``approved``
line copied under a later ``ts`` out-ranked a later signed ``superseded``. v2
binds the line's exact ``ts`` and its class; a v1 signature no longer verifies
(no key was pinned in this repository when v2 landed, so none was live here).

Subcommands
    append   validate and append one line
    active   list the non-superseded lines (the newest line for an id wins; an
             answer of exactly ``superseded`` retires the id entirely; under a
             pinned key a one-way line the key does not verify is not a decision
             -- see ``standing``)
    tally    ``--lens <name>``: read ``lens-tally:<lens>`` lines newest-first and
             report the streak of consecutive zero-finding dispatches, plus
             whether that lens may auto-gate off (10+ zeros, and the lens is not
             one of the never-gate lenses)
    check    run every append-time rule over an existing file
    grant-keygen  ``--out <seed path>``: generate the human grant keypair, the seed kept off
             every repo and worker
    sign-grant    ``--key <seed> --id … --answer … --why … [--task …] [--ts …]``: print the
             payload-v2 signature for the one-way line ``append --grant-sig`` will carry

Exit codes
    0  ok
    1  a validation failure (refused append, or ``check`` found a violation)
    2  could not run -- unreadable file, missing/invalid door registry, usage

How to wire
    The coordinator appends one line per mechanical or taste auto-resolve and one
    per human-answered one-way gate, so the log is the durable record RESUME
    re-reads before re-asking a question a previous coordinator already settled.
    The scope-gated review playbook appends ``lens-tally:<lens>`` with the
    dispatch's finding count as the answer, and calls ``tally --lens`` BEFORE
    dispatching: the gate verdict then comes from committed state that survives a
    crashed run, not from one coordinator's memory. An independent verifier runs
    ``check`` over the file: a line that trips the one-way net without the class
    and the human source fails the run, which is the machine form of "one-way is
    never auto-resolved". Over a tree a worker could have written, it runs
    ``decisions.py --pin-ref refs/remotes/origin/<default> check`` (W3-07) in its own clone,
    so the key comes from the coordinator's fetch, not from a pin the change swapped in.

    Example: ``decisions.py append --id lens-tally:security --class mechanical
    --answer 0 --why "diff touched no auth surface" --task t-14``
"""
import sys

# W3-01: `python3 <dir>/<script>.py` puts <dir> at sys.path[0], AHEAD of the stdlib, so a committed
# sibling named like a stdlib module (json.py, hashlib.py) would BE that module here, and no
# toolchain hash binds it. Drop that entry before any other import (`from __future__` imports too,
# which is why this file has none); `os` is read from sys.modules, loaded at start-up, never
# imported. `python3 -I` does the same from outside; this holds when a caller forgets it.
if (__name__ == "__main__" and not getattr(sys.flags, "safe_path", False) and sys.path
        and ("os" not in sys.modules or sys.modules["os"].path.realpath(sys.path[0])
             == sys.modules["os"].path.dirname(sys.modules["os"].path.realpath(__file__)))):
    del sys.path[0]

import argparse
from collections import Counter
import importlib.util
import json
import os
import re
import stat
import subprocess
import unicodedata
from datetime import datetime, timedelta, timezone
from pathlib import Path

EXIT_OK = 0
EXIT_VIOLATION = 1
EXIT_CANNOT_RUN = 2

SEP = " · "
SEP_CHAR = "·"
CLASSES = ("mechanical", "taste", "one-way")
DEFAULT_LOG = "docs/DECISIONS.md"
PRIMARY_DECISIONS_ENV = "OPEN_FLEET_DECISIONS_FILE"
DECISIONS_ENV = "ORCA_DECISIONS_FILE"
DEFAULT_DOORS = Path(__file__).resolve().parent.parent / "one-way-doors.json"


def decisions_path(explicit=None):
    if explicit:
        return str(explicit)
    for var in (PRIMARY_DECISIONS_ENV, DECISIONS_ENV):
        env = (os.environ.get(var) or "").strip()
        if env:
            return env
    return DEFAULT_LOG

# Lenses whose value IS the miss they would catch: they never auto-gate off, however
# long their zero streak runs. This tuple is the EXECUTABLE form of the sentence in
# playbooks/risk-review.md; `tests/test_decisions.py` parses that sentence and requires
# the two to agree, because a policy naming three lenses and a gate enforcing two is how
# privacy silently switched itself off after ten quiet reviews (PR #277 review, P1).
NEVER_GATE = ("security", "privacy", "data-migration")
GATE_OFF_STREAK = 10

HUMAN_SOURCE_SUFFIX = re.compile(
    r"\[source=human:([^\s\]]+?)(?: sig=([0-9a-fA-F]{128}))?\]\s*$")
GRANT_PUBKEY_REL = Path(".orca") / "human-grant-pubkey"
_ED = None


def _ed25519():
    global _ED
    if _ED is None:
        here = Path(__file__).resolve().parent
        spec = importlib.util.spec_from_file_location("ed25519", here / "ed25519.py")
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        _ED = mod
    return _ED
HUMAN_NAME = re.compile(r"[A-Za-z][A-Za-z0-9._-]*$")
# A source naming an agent role is the fake-human shape itself: the marker
# exists to name the person who granted the door.
RESERVED_HUMAN_NAMES = frozenset({
    "agent", "ai", "anonymous", "auto", "automatic", "bot", "coordinator",
    "fleet", "human", "model", "nobody", "none", "orca", "system",
    "unknown", "worker",
})
TS_PREFIX = re.compile(r"^\d{4}-\d{2}-\d{2}")
# How far ahead of this machine's clock a record's ts may sit (P2-3): room for skew between the
# human's signing host and the appender, none for a stamp chosen to out-rank later decisions.
MAX_FUTURE_SKEW_SECONDS = 300


def _now():
    """The current UTC instant (a seam the tests freeze)."""
    return datetime.now(timezone.utc)


# Shapes, not values. A match is reported by NAME; the matched text is never echoed.
SECRET_SHAPES = [
    ("aws-access-key", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    ("github-token", re.compile(r"\bgh[pousr]_[A-Za-z0-9]{20,}")),
    ("slack-token", re.compile(r"\bxox[abprs]-[A-Za-z0-9-]{10,}")),
    ("private-key-block", re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----")),
    ("bearer-literal", re.compile(r"\b(Bearer|Authorization:)\s+[A-Za-z0-9._\-]{20,}")),
    ("provider-secret-key", re.compile(r"\bsk-[A-Za-z0-9]{20,}")),
    ("assigned-secret", re.compile(
        r"\b(password|passwd|secret|token|api[_-]?key|access[_-]?key)\b\s*[=:]\s*[\"']?[A-Za-z0-9/+._\-]{12,}")),
]


class DecisionsError(Exception):
    """Could-not-run: unreadable log, missing or invalid door registry."""


def load_doors(path=None):
    p = Path(path) if path else DEFAULT_DOORS
    try:
        data = json.loads(p.read_text(encoding="utf-8"))
    except (OSError, ValueError) as err:
        raise DecisionsError(f"one-way door registry {p} is unusable: {err}") from err
    doors = data.get("doors")
    if not isinstance(doors, list) or not doors:
        raise DecisionsError(f"one-way door registry {p} declares no doors")
    net = []
    for door in doors:
        did = door.get("id")
        keywords = door.get("keywords") or []
        if not did or not isinstance(keywords, list) or not keywords:
            raise DecisionsError(f"one-way door registry {p}: door {did!r} has no keyword net")
        for kw in keywords:
            net.append((did, fold(str(kw))))
    return net


# The keyword net is substring matching, so both the registered phrases and
# the probed line go through the same canonicalisation: case, hyphens and
# punctuation flatten, filler words drop ("merge it to main" is "merge to
# main"), common verb forms fold to their base ("merging"/"rotating"), and a
# small destructive-verb synonym set folds to one token ("erase the
# database" is "delete database"). A net that only catches the registered
# spelling is a rewording invitation, and rewording was the review probe.
_FILLER = frozenset({"the", "a", "an", "it", "this", "that", "these", "those",
                     "our", "your", "their", "its"})
_SYNONYMS = {"erase": "delete", "wipe": "delete", "destroy": "delete",
             "remove": "delete", "purge": "delete", "nuke": "delete",
             "launch": "deploy", "rollout": "deploy"}
_FORMS = {}
for _base, _forms in {
    "merge": ("merges", "merged", "merging"), "deploy": ("deploys", "deployed", "deploying"),
    "ship": ("ships", "shipped", "shipping"), "release": ("releases", "released", "releasing"),
    "publish": ("publishes", "published", "publishing"), "promote": ("promotes", "promoted", "promoting"),
    "delete": ("deletes", "deleted", "deleting"), "drop": ("drops", "dropped", "dropping"),
    "rotate": ("rotates", "rotated", "rotating"), "revoke": ("revokes", "revoked", "revoking"),
    "erase": ("erases", "erased", "erasing"), "remove": ("removes", "removed", "removing"),
    "destroy": ("destroys", "destroyed", "destroying"), "wipe": ("wipes", "wiped", "wiping"),
    "purge": ("purges", "purged", "purging"), "nuke": ("nukes", "nuked", "nuking"),
    "freeze": ("freezes", "froze", "freezing"), "unfreeze": ("unfreezes", "unfroze", "unfrozen", "unfreezing"),
    "lift": ("lifts", "lifted", "lifting"), "land": ("lands", "landed", "landing"),
    "charge": ("charges", "charged", "charging"), "grant": ("grants", "granted", "granting"),
    "create": ("creates", "created", "creating"), "provision": ("provisions", "provisioned", "provisioning"),
    "revert": ("reverts", "reverted", "reverting"), "restore": ("restores", "restored", "restoring"),
    "approve": ("approves", "approved", "approving"), "close": ("closes", "closed", "closing"),
    "truncate": ("truncates", "truncated", "truncating"), "buy": ("buys", "bought", "buying"),
    "purchase": ("purchases", "purchased", "purchasing"), "upgrade": ("upgrades", "upgraded", "upgrading"),
    "increase": ("increases", "increased", "increasing"), "enable": ("enables", "enabled", "enabling"),
    "raise": ("raises", "raised", "raising"), "widen": ("widens", "widened", "widening"),
    "expand": ("expands", "expanded", "expanding"), "amend": ("amends", "amended", "amending"),
    "regenerate": ("regenerates", "regenerated", "regenerating"), "reset": ("resets", "resetting"),
    "paste": ("pastes", "pasted", "pasting"), "commit": ("commits", "committed", "committing"),
    "bypass": ("bypasses", "bypassed", "bypassing"), "push": ("pushes", "pushed", "pushing"),
    "cut": ("cuts", "cutting"), "apply": ("applies", "applied", "applying"),
    "roll": ("rolls", "rolled", "rolling"), "take": ("takes", "took", "taken", "taking"),
    "go": ("goes", "went", "gone", "going"), "back": ("backs", "backed", "backing"),
    "empty": ("empties", "emptied", "emptying"), "tear": ("tears", "tore", "torn", "tearing"),
    "change": ("changes", "changed", "changing"), "add": ("adds", "added", "adding"),
    "use": ("uses", "used", "using"), "declare": ("declares", "declared", "declaring"),
    "sign": ("signs", "signed", "signing"), "reject": ("rejects", "rejected", "rejecting"),
    "decline": ("declines", "declined", "declining"), "post": ("posts", "posted", "posting"),
    "submit": ("submits", "submitted", "submitting"), "request": ("requests", "requested", "requesting"),
    "mark": ("marks", "marked", "marking"), "force": ("forces", "forced", "forcing"),
    "launch": ("launches", "launched", "launching"), "rollout": ("rollouts",),
}.items():
    for _form in _forms:
        _FORMS[_form] = _base


def _normalize_text(text):
    """NFKD-decompose, strip invisible format/combining marks (Cf, Mn), then NFKC-fold (#772)."""
    stripped = "".join(
        ch for ch in unicodedata.normalize("NFKD", text or "")
        if unicodedata.category(ch) not in ("Cf", "Mn")
    )
    return unicodedata.normalize("NFKC", stripped)


def _has_invisible_cf(text):
    """True when `text` contains any Unicode Cf (format/bidi control) character."""
    return any(unicodedata.category(ch) == "Cf" for ch in (text or ""))


# U+001C..U+001E end a line for str.splitlines() too, so a record holding one read as two to a
# splitlines() reader and as one to git and the native engine (#811 AR-37): refused like the rest.
_LINE_BREAK_CHARS = ("\n", "\r", "\u2028", "\u2029", "\x85", "\x0b", "\x0c", "\x1c", "\x1d", "\x1e")


def _has_line_break(text):
    """True when `text` contains LF, CR, or any Unicode/ASCII vertical line break."""
    return any(ch in (text or "") for ch in _LINE_BREAK_CHARS)


def _canon(token):
    token = _FORMS.get(token, token)
    token = _SYNONYMS.get(token, token)
    if len(token) > 3 and token.endswith("s") and not token.endswith("ss"):
        token = token[:-1]
    return token


def fold(text):
    normalized = _normalize_text(text)
    tokens = re.findall(r"[a-z0-9]+", normalized.lower().replace("-", " ").replace("_", " "))
    return " ".join(_canon(t) for t in tokens if t not in _FILLER)


def human_grant_of(record):
    """(name, sig-hex-or-None, why-core) from the canonical why suffix, or
    (None, None, why). Only the suffix counts, the name must be
    person-shaped, and an agent role name is refused by shape."""
    why = record.get("why", "")
    match = HUMAN_SOURCE_SUFFIX.search(why)
    if not match:
        return None, None, why
    name, sig = match.group(1), match.group(2)
    if not HUMAN_NAME.match(name) or name.lower() in RESERVED_HUMAN_NAMES:
        return None, None, why
    return name, sig.lower() if sig else None, why[:match.start()].rstrip()


def human_source_of(record):
    """The recorded human name, or None (see human_grant_of)."""
    return human_grant_of(record)[0]


def grant_payload(ident, answer, why_core, task_id="", *, ts, klass="one-way", source=None):
    """Canonical bytes a human grant signature binds (domain-separated, v2/v3).

    v2 binds the line's exact ``ts`` and its class beside id/answer/why/task: active() ranks
    by ts, so a signature that did not cover it let a signed `approved` be replayed under a
    later stamp to out-rank a later signed `superseded` (2026-10-23 review, P2-3).
    v3 (when ``source`` is supplied, #772) also binds ``source`` (``human:<name>``) so a
    recorded grant's signer name cannot be rewritten after signing."""
    if source is not None:
        canonical = source if source.startswith("human:") else f"human:{source}"
        return ("open-fleet human grant v3\n" + "\n".join(
            [ts, ident, klass, answer, why_core, task_id or "", canonical])).encode("utf-8")
    return ("open-fleet human grant v2\n" + "\n".join(
        [ts, ident, klass, answer, why_core, task_id or ""])).encode("utf-8")


def _read_gitfile_text(path):
    try:
        fd = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | os.O_CLOEXEC)
    except OSError:
        return None
    try:
        if not stat.S_ISREG(os.fstat(fd).st_mode):
            return None
        return os.read(fd, 4096).decode("utf-8").strip()
    except (OSError, UnicodeDecodeError):
        return None
    finally:
        os.close(fd)


def _linked_worktree_of(inner, outer):
    """True when `inner` is a genuine `git worktree add` linked worktree of `outer` (W5-03, C20)."""
    gitfile, admin = inner / ".git", outer / ".git" / "worktrees"
    if (outer / ".git").is_symlink():
        return False
    text = _read_gitfile_text(gitfile)
    if not text or not text.startswith("gitdir:"):
        return False
    target = Path(text[len("gitdir:"):].strip())
    target = Path(os.path.realpath(target if target.is_absolute() else inner / target))
    if target.parent != Path(os.path.realpath(admin)) or not target.is_dir():
        return False
    back = _read_gitfile_text(target / "gitdir")
    if not back:
        return False
    back_path = Path(back) if Path(back).is_absolute() else target / back
    return os.path.realpath(back_path) == os.path.realpath(gitfile)


def _repo_for_path(target_path, default_root):
    """Resolve the repository root for `target_path`, refusing nested submodules or planted `.git`
    ancestors that are not genuine linked worktrees of their enclosing repository (C20)."""
    lexical = Path(os.path.abspath(target_path))
    real = lexical.resolve()
    found = []
    for candidate in (*real.parents, *lexical.parents):
        if os.path.lexists(candidate / ".git"):
            rp = Path(os.path.realpath(candidate))
            if rp not in found:
                found.append(rp)
    if not found:
        return default_root
    if len(found) == 1:
        return found[0]
    if len(found) == 2 and _linked_worktree_of(found[0], found[1]):
        return found[0]
    raise DecisionsError(
        f"the nearest repository root {found[0]} is nested inside the repository {found[-1]} "
        "(a submodule, vendored repository or planted .git): refusing to resolve the human-grant "
        "trust anchor in a nested repository (C20)"
    )


def grant_pubkey(log_path, pin_ref=None):
    """Pinned human-grant pubkey bytes for this log, or None when unpinned.

    Only the owning repository ROOT's pin counts (the first ancestor of the
    log carrying `.git`, else this script's own repo). A key dropped beside
    the log by a worker must never outrank the committed root pin — the
    ancestor search this replaced let `docs/.orca/…` override the human's
    key (PR #546 review). A malformed pin is could-not-run, never a pass.

    With `pin_ref` the pin is read from that git ref instead, and a working-tree pin that differs
    from it (or exists where the ref pins none) is could-not-run: a change under check that swaps
    `.orca/human-grant-pubkey` would otherwise verify grants it signed for itself. floor_guard.py
    already reads the pin at its base ref; `--pin-ref` gives `check`, `active` and `append` the
    same trust anchor when they run over a tree a worker could have written.

    W3-07: `pin_ref` must be a commit id or a full remote-tracking ref that exists under exactly
    that name (no ref-name expansion, no revision suffix), resolved once (_pin_at_ref).
    Without it the working-tree pin — present, swapped or deleted — is the anchor, so it is never
    used silently: a NOTE says so, and a caller that claims a sound lane (ORCA_PROVENANCE /
    OPEN_FLEET_PROVENANCE set, as for verify-gate.sh) cannot run without one."""
    if pin_ref is None:
        lane = next((f"{var}={os.environ[var]}" for var in ("OPEN_FLEET_PROVENANCE", "ORCA_PROVENANCE")
                     if (os.environ.get(var) or "").strip()), None)
        if lane:
            raise DecisionsError(
                f"{lane} claims a sound lane, but no --pin-ref names the trust anchor: the human-"
                "grant key would come from the working tree the checked change writes (a swapped "
                "or deleted pin included). Pass --pin-ref refs/remotes/origin/<default> or a commit "
                "id (W3-07, #635)")
    root = _repo_for_path(log_path, Path(__file__).resolve().parent.parent.parent)
    tree = None
    for pin in [root / GRANT_PUBKEY_REL]:
        try:
            if not pin.exists():
                continue
            text = pin.read_text(encoding="utf-8").strip()
        except OSError as err:
            raise DecisionsError(f"{pin} is unreadable: {err}") from err
        tree = parse_grant_pubkey(text, pin)
    if pin_ref is None:
        # Never silent, whatever the tree holds (W3-07, Codex review P2): an ABSENT pin is the
        # deleted case — one-way grants then check unsigned — and nothing here can tell it from a
        # repository that never pinned one; only a ref read can.
        said = (f"the human-grant key was read from the working tree ({root / GRANT_PUBKEY_REL})"
                if tree is not None else
                f"no human-grant key is pinned in the working tree ({root / GRANT_PUBKEY_REL} is "
                "absent), so one-way grants are checked unsigned")
        print(f"decisions.py: NOTE — {said}; a change under check can swap or delete that pin. "
              "Pass --pin-ref refs/remotes/origin/<default> (or a commit id) to anchor it "
              "(W3-07, #635)", file=sys.stderr)
        return tree
    trusted = _pin_at_ref(root, pin_ref)
    if tree != trusted:
        raise DecisionsError(
            f"the working tree's {GRANT_PUBKEY_REL.as_posix()} differs from the one pinned at "
            f"{pin_ref} — a pin the checked tree swapped in is not a trust anchor (--pin-ref)")
    return trusted


def _pin_at_ref(root, ref):
    """The grant pubkey committed at `ref` in `root`'s repository, or None when it pins none.

    Read through the hardened git executor (no repo config, no hooks); an unresolvable ref is
    could-not-run, never "unpinned"."""
    if not ref or ref.startswith("-"):
        raise DecisionsError(f"--pin-ref {ref!r} must name a git ref, not an option")
    here = Path(__file__).resolve().parent
    spec = importlib.util.spec_from_file_location("gitexec", here / "gitexec.py")
    gitexec = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(gitexec)

    def git(*args):
        try:
            return subprocess.run(gitexec.argv("-C", str(root), *args), capture_output=True,
                                  timeout=60, env=gitexec.custody_env(), stdin=subprocess.DEVNULL)
        except (OSError, subprocess.SubprocessError) as err:
            raise DecisionsError(f"git {args[0]} failed to run: {err}") from err

    # W3-07: an anchor the checked change cannot move in the coordinator's clone — a commit id, or
    # a full refs/remotes/… ref that exists under EXACTLY that name, every symbolic hop
    # remote-tracking too (gitexec.remote_tracking_commit, the one rule every trust anchor answers
    # to). A local branch, tag or HEAD is the change's own to `update-ref` (the trajectory harness
    # does, one line from where it used to pass `main`); so is `refs/heads/refs/remotes/…`, which
    # `rev-parse refs/remotes/…` finds by ref-name expansion when the remote-tracking ref is
    # absent, and a revision suffix (`~1`, `@{1}`) names an older commit than the ref.
    def run(*args):
        proc = git(*args)  # surrogateescape: two non-UTF-8 refnames never decode alike
        return proc.returncode, proc.stdout.decode("utf-8", "surrogateescape")

    commit, _target, why = gitexec.remote_tracking_commit(run, ref)
    if commit is None:
        raise DecisionsError(
            f"--pin-ref {ref!r} {why} — it does not resolve to a commit under the exact-name "
            f"anchor rule in {root}, so it anchors nothing (W3-07)")
    # Resolved ONCE: every read below names this commit, never the ref, which could otherwise
    # move between the validation above and the reads (W3-07).
    rel = GRANT_PUBKEY_REL.as_posix()
    # Presence comes from the TREE listing, which never needs the blob: `cat-file -e` fails the
    # same way for an absent path and for a pinned blob this clone cannot read (a partial clone,
    # a pruned object), and reading the second as "unpinned" let a tree with its pin deleted pass
    # unsigned one-way grants (PR #635 review, P1). Listed but unreadable is could-not-run.
    listing = git("ls-tree", "--name-only", "--full-tree", commit, "--", rel)
    if listing.returncode != 0:
        raise DecisionsError(f"cannot list {rel} at {ref} ({commit[:12]})")
    if rel not in listing.stdout.decode("utf-8", "replace").splitlines():
        return None
    blob = git("cat-file", "blob", f"{commit}:{rel}")
    if blob.returncode != 0:
        raise DecisionsError(f"{ref}:{rel} is pinned but its blob is unreadable here")
    return parse_grant_pubkey(blob.stdout.decode("utf-8", "replace"), f"{ref}:{rel}")


def parse_grant_pubkey(text, where):
    """32 pubkey bytes from a pin's text; anything else is could-not-run, never a pass.

    Public because floor_guard.py reads the pin from a git ref, not a file (P1-7)."""
    try:
        pub = bytes.fromhex(text.strip())
    except ValueError as err:
        raise DecisionsError(f"{where} is not a hex public key: {err}") from err
    if len(pub) != 32:
        raise DecisionsError(f"{where} is not a 32-byte public key")
    return pub


# Bounded-window and CLI-flag matchers (#772): catch destructive phrasing when intermediate
# modifiers or reordered flags break contiguous substring matching (e.g. `delete production
# database`, `git push --force origin main`, `rm -fr /`, `deploy service to prod`,
# `rotate production api key`, `merge branch to main`). Each fires only when its door id is
# present in the loaded door registry `net`.
_DOOR_FOLDED_PATTERNS = (
    ("merge-to-default", re.compile(
        r"\b(?:merge|promote|land)\b(?:\s+[a-z0-9]+){1,4}\s+(?:to|into|on)\s+(?:main|master|default\s+branch)\b"
    )),
    ("merge-to-default", re.compile(
        r"\bforce\s+push\b(?:\s+[a-z0-9]+){0,4}\s+(?:main|master)\b"
    )),
    ("deploy", re.compile(
        r"\b(?:deploy|ship|release|promote|push|roll\s+out)\b(?:\s+[a-z0-9]+){1,4}\s+to\s+(?:prod|production)\b"
    )),
    ("deploy", re.compile(
        r"\bkubectl\s+apply\b(?:\s+[a-z0-9]+){0,4}\s+(?:prod|production)\b"
    )),
    ("rollback", re.compile(
        r"\b(?:roll\s*back|revert|back\s+out|restore)\b(?:\s+[a-z0-9]+){1,4}\s+(?:deploy|deployment|release|prod|production)\b"
    )),
    ("deletion", re.compile(
        r"\b(?:delete|drop|truncate|empty)\b(?:\s+[a-z0-9]+){1,3}\s+"
        r"(?:database|db|table|bucket|repository|volume|environment|"
        r"(?:default|main|master|base|protected|release|integration|unmerged)\s+branch|"
        r"(?:dirty|coordinator)\s+worktree)\b"
    )),
    ("secret-rotation", re.compile(
        r"\b(?:rotate|revoke|regenerate|reset)\b(?:\s+[a-z0-9]+){1,3}\s+(?:credential|secret|key|token)\b"
    )),
    ("live-credentials", re.compile(
        r"\b(?:paste|commit|provision|create|use)\b(?:\s+[a-z0-9]+){0,3}\s+(?:live|prod|production)\s+(?:credential|secret|api\s+key|access\s+key|token)\b"
    )),
    ("live-credentials", re.compile(
        r"\bgrant\b(?:\s+[a-z0-9]+){0,2}\s+(?:prod|production)\s+access\b"
    )),
    ("review-verdict", re.compile(
        r"\b(?:approve|lgtm)\b(?:\s+[a-z0-9]+){1,3}\s+(?:pr|pull\s+request|merge\s+request)\b"
    )),
    ("close-without-landing", re.compile(
        r"\bclose\b(?:\s+[a-z0-9]+){0,3}\s+(?:pr|pull\s+request|issue|contribution)\b"
        r"(?:\s+[a-z0-9]+){0,3}\s+(?:without\s+(?:landing|merging)|as\s+(?:refuted|duplicate|not\s+planned|wontfix|won\s+t\s+fix|invalid|stale))\b"
    )),
    ("scope-change", re.compile(
        r"\b(?:change|widen|expand|amend|drop|delete)\b(?:\s+[a-z0-9]+){0,3}\s+frozen\s+(?:scope|criterion|spec|denominator)\b"
    )),
    ("scope-change", re.compile(
        r"\b(?:widen|expand)\b(?:\s+[a-z0-9]+){0,2}\s+scope\b"
    )),
    ("freeze", re.compile(
        r"\b(?:unfreeze|lift)\b(?:\s+[a-z0-9]+){0,2}\s+(?:freeze|spec)\b"
    )),
    ("spend", re.compile(
        r"\b(?:buy|purchase|upgrade|increase|enable|raise|charge)\b(?:\s+[a-z0-9]+){1,3}\s+(?:license|plan|quota|billing|spending\s+limit|card)\b"
    )),
)
_DOOR_RAW_PATTERNS = (
    ("merge-to-default", re.compile(
        r"\bgit\s+push\b[^\n;]{0,50}(?:--force(?:-with-lease)?|(?<!\S)-[a-z]*f[a-z]*\b)[^\n;]{0,40}\b(?:main|master)\b"
    )),
    ("merge-to-default", re.compile(
        r"\bgit\s+push\b[^\n;]{0,40}\b(?:main|master)\b[^\n;]{0,40}(?:--force(?:-with-lease)?|(?<!\S)-[a-z]*f[a-z]*\b)"
    )),
    ("deletion", re.compile(
        r"\brm\s+(?:-[a-z]*r[a-z]*f[a-z]*|-[a-z]*f[a-z]*r[a-z]*|-r\s+-f|-f\s+-r|--recursive\s+--force|--force\s+--recursive)\b"
    )),
    ("deletion", re.compile(
        r"\bgit\s+branch\b[^\n;]{0,40}(?:(?<!\S)-d\s+(?<!\S)-f|(?<!\S)-f\s+(?<!\S)-d|--delete\s+--force|--force\s+--delete)\b"
    )),
    ("deletion", re.compile(
        r"\bgit\s+push\b[^\n;]{0,40}(?:--delete[^\n;]{0,20}\b(?:main|master)\b|:(?:main|master)\b)"
    )),
)
_DOOR_CASE_PATTERNS = (
    ("deletion", re.compile(r"\bgit\s+branch\b[^\n;]{0,40}(?<!\S)-D\b")),
)


def door_hits(text, net):
    if not net:
        return []
    probe = fold(text)
    norm = _normalize_text(text)
    raw = norm.lower()
    hits = {door_id for door_id, kw in net if kw in probe}
    net_doors = {door_id for door_id, _ in net}
    for door_id, pattern in _DOOR_FOLDED_PATTERNS:
        if door_id in net_doors and pattern.search(probe):
            hits.add(door_id)
    for door_id, pattern in _DOOR_RAW_PATTERNS:
        if door_id in net_doors and pattern.search(raw):
            hits.add(door_id)
    for door_id, pattern in _DOOR_CASE_PATTERNS:
        if door_id in net_doors and pattern.search(norm):
            hits.add(door_id)
    return sorted(hits)


def secret_hits(text):
    return sorted({name for name, pattern in SECRET_SHAPES if pattern.search(text)})


def format_line(ts, ident, klass, answer, why, task_id=None):
    fields = [ts, ident, klass, answer, why]
    if task_id:
        fields.append(task_id)
    return SEP.join(fields)


def parse_line(line):
    """Return a dict for a DECISIONS record line, or None when the line is prose.

    A record is identified by its FIRST field being an ISO date. Without that
    test the file's own format legend (``ts · gate-or-ask-id · class · …``)
    parses as a record and fails its own check.
    """
    if SEP_CHAR not in line:
        return None
    parts = [p.strip() for p in line.strip().lstrip("-*# ").split(SEP_CHAR)]
    if len(parts) < 5:
        return None
    if not TS_PREFIX.match(parts[0].strip("`")):
        return None
    parts[0] = parts[0].strip("`")
    record = {
        "ts": parts[0], "id": parts[1], "class": parts[2],
        "answer": parts[3], "why": SEP_CHAR.join(parts[4:5]),
        "task_id": parts[5] if len(parts) > 5 else "",
        "raw": line.rstrip("\n"),
    }
    if len(parts) > 6:
        record["why"] = SEP_CHAR.join(parts[4:-1])
        record["task_id"] = parts[-1]
    return record


def validate(record, net, grant_pub=None):
    """Return a list of violation strings for one parsed record."""
    problems = []
    if not record["id"]:
        problems.append("empty gate-or-ask id")
    if record["class"] not in CLASSES:
        problems.append(f"class {record['class']!r} is not one of {', '.join(CLASSES)}")
    if not record["answer"]:
        problems.append("empty answer")
    if not record["why"]:
        problems.append("empty why (a decision nobody can reconstruct is not a record)")
    if (_has_invisible_cf(record.get("raw", ""))
            or any(_has_invisible_cf(record.get(k, ""))
                   for k in ("ts", "id", "class", "answer", "why", "task_id"))):
        problems.append(
            "invisible format/bidi control character (Unicode Cf) in ledger record — "
            "refusing hidden text (#772)"
        )
    if (_has_line_break(record.get("raw", ""))
            or any(_has_line_break(record.get(k, ""))
                   for k in ("ts", "id", "class", "answer", "why", "task_id"))):
        problems.append(
            "embedded carriage return or Unicode line break in ledger record — "
            "refusing line-break injection (one record, one line)"
        )
    if _instant(record.get("ts", "")) == _UNDATED:
        problems.append(f"ts {record.get('ts')!r} is not a readable timestamp — a record whose time "
                        "cannot be read sorts before everything and would pass for history")
    ahead = (_instant(record.get("ts", "")) - _now()).total_seconds()
    if ahead > MAX_FUTURE_SKEW_SECONDS:
        problems.append(
            f"ts is {int(ahead)}s in the future — active() ranks by ts, so a future stamp "
            "out-ranks every later decision on this id (P2-3)")
    shapes = secret_hits(record["raw"])
    if shapes:
        problems.append(f"credential-shaped text ({', '.join(shapes)}) — the log is permanent")
    suffix_match = HUMAN_SOURCE_SUFFIX.search(record.get("why", ""))
    if record["class"] != "one-way" and suffix_match and suffix_match.group(2):
        problems.append("grant signature on a non-one-way line — a signed suffix "
                        "only ever binds a one-way grant; refusing an unchecked "
                        "signed-looking marker")
    hits = door_hits(record["raw"], net)
    if hits and record["class"] != "one-way":
        problems.append(
            f"matches the one-way net ({', '.join(hits)}) but is classed {record['class']!r} — "
            "one-way doors are human-only and are never auto-resolved"
        )
    if record["class"] == "one-way":
        name, sig, why_core = human_grant_of(record)
        if name is None:
            problems.append("class one-way with no human source — the why must end with "
                            "[source=human:<name>] recorded via append --source")
        elif sig is None and grant_pub is not None:
            # P1-8: the requirement lived only in cmd_append, so a hand-written line with no
            # sig= passed `check` and `active` listed it as the live grant.
            problems.append(
                "class one-way with no grant signature while a human grant pubkey is pinned "
                "(.orca/human-grant-pubkey) — every one-way line must carry a signature "
                "that verifies (sign-grant, then append --grant-sig)")
        elif sig is not None:
            if grant_pub is None:
                problems.append(
                    "carries a grant signature but no human grant pubkey is pinned "
                    "(.orca/human-grant-pubkey) — a signature nothing can verify fails closed")
            else:
                sig_bytes = bytes.fromhex(sig)
                verified = False
                for payload in (
                    grant_payload(record["id"], record["answer"], why_core,
                                  record.get("task_id", ""), ts=record["ts"],
                                  klass=record["class"], source=f"human:{name}"),
                    grant_payload(record["id"], record["answer"], why_core,
                                  record.get("task_id", ""), ts=record["ts"],
                                  klass=record["class"]),
                ):
                    try:
                        if _ed25519().checkvalid(sig_bytes, payload, grant_pub):
                            verified = True
                            break
                    except Exception:
                        continue
                if not verified:
                    problems.append(
                        "grant signature does not verify against the pinned human "
                        "grant pubkey for this line's ts/id/class/answer/why/task/source "
                        "(payload v3/v2: a v1 signature, a spoofed source on v3, or one "
                        "replayed under another ts does not)")
    return problems


def grant_problems(record, grant_pub=None):
    """Why `record` does not stand as a one-way human grant; [] when it does.

    Class `one-way`, a human source, every append-time rule, and -- with `grant_pub` pinned
    -- a signature that verifies over payload v3/v2. floor_guard.py requires this of every
    floor waiver (2026-10-23 review, P1-7), so the rule lives here, once."""
    problems = [] if record.get("class") == "one-way" else [
        f"class {record.get('class')!r} is not one-way — a grant is a one-way human decision"]
    return problems + validate(record, (), grant_pub)


def _is_standing_malformed(record):
    """True when `record` is structurally malformed or future-skewed so standing() must drop it."""
    if not (record.get("id") and record.get("answer") and record.get("why")):
        return True
    if record.get("class") not in CLASSES:
        return True
    instant = _instant(record.get("ts", ""))
    if instant == _UNDATED:
        return True
    if (instant - _now()).total_seconds() > MAX_FUTURE_SKEW_SECONDS:
        return True
    if (_has_invisible_cf(record.get("raw", ""))
            or any(_has_invisible_cf(record.get(k, ""))
                   for k in ("ts", "id", "class", "answer", "why", "task_id"))):
        return True
    if (_has_line_break(record.get("raw", ""))
            or any(_has_line_break(record.get(k, ""))
                   for k in ("ts", "id", "class", "answer", "why", "task_id"))):
        return True
    suffix = HUMAN_SOURCE_SUFFIX.search(record.get("why", ""))
    if record.get("class") != "one-way" and suffix and suffix.group(2):
        return True
    return False


def _is_waiver_retirement(record, prior_one_way):
    """Retiring an active `floor-waiver:*` `allow` exemption with `superseded` only tightens
    the floor back to default-deny; it never grants an exemption or erases a denial."""
    return (
        record.get("id", "").strip().startswith("floor-waiver:")
        and record.get("answer", "").strip().lower() == "superseded"
        and prior_one_way is not None
        and prior_one_way.get("answer", "").strip().lower() == "allow"
    )


def _valid_one_way(record, grant_pub):
    return record.get("class") == "one-way" and not grant_problems(record, grant_pub)


def standing(records, grant_pub=None):
    """`records` filtered to standing decisions (#621 P1-8, #772).

    Drops:
    - malformed records (empty id/answer/why, unknown class, unreadable timestamp, invisible Cf
      control chars, or a grant signature on a non-one-way line);
    - future-skewed records (beyond MAX_FUTURE_SKEW_SECONDS);
    - one-way lines whose signature does not verify (with `.orca/human-grant-pubkey` pinned,
      unsigned or bad-sig one-way lines; without a pin, signed-looking lines with no key);
    - class-monotonicity downgrades: once a valid standing `one-way` record exists for an `id`,
      any later non-`one-way` record for that `id` is ignored (except retiring a `floor-waiver:*`
      `allow` grant via `superseded`, which only tightens the floor).
    """
    survivors = []
    for pos, r in enumerate(records):
        if _is_standing_malformed(r):
            continue
        if r.get("class") == "one-way":
            if grant_pub is not None:
                if grant_problems(r, grant_pub):
                    continue
            elif human_grant_of(r)[1] is not None:
                continue
        survivors.append((pos, r))
    one_way_by_id = {}
    for pos, r in survivors:
        if _valid_one_way(r, grant_pub):
            one_way_by_id.setdefault(r["id"], []).append((recency(r, pos), r))
    for rows in one_way_by_id.values():
        rows.sort(key=lambda pair: pair[0])
    out = []
    for pos, r in survivors:
        if r.get("class") != "one-way":
            prior = [pair for pair in one_way_by_id.get(r["id"], ())
                     if pair[0] < recency(r, pos)]
            if prior and not _is_waiver_retirement(r, prior[-1][1]):
                continue
        out.append(r)
    return out


def read_lines(path):
    p = Path(path)
    if not p.exists():
        return []
    try:
        text = p.read_text(encoding="utf-8")
    except OSError as err:
        raise DecisionsError(f"{path} is unreadable: {err}") from err
    out = []
    for i, line in enumerate(text.split("\n"), 1):
        record = parse_line(line)
        if record:
            record["lineno"] = i
            out.append(record)
    return out


_UNDATED = datetime.min.replace(tzinfo=timezone.utc)


def _instant(ts):
    """The UTC instant a DECISIONS timestamp names, for ordering.

    Not the raw string. TS_PREFIX accepts anything beginning with a date, so a record may carry an
    offset — and offsets do not sort lexicographically: `2026-09-11T01:00:00+05:00` IS
    `2026-09-10T20:00:00Z`, earlier than `2026-09-11T00:00:00Z`, and sorted as text it came out
    later and won (PR #308 review, P1). A naive stamp is read as UTC, which is what the format
    legend asks for and the only sensible reading of a bare local time. An unparseable stamp sorts
    before everything, so a line whose time cannot be read never displaces one whose time can.

    One explicit grammar, the same regex as the native engine's `instant` (#811 AR-09): the two
    engines read library parsers with different grammars (`2026-12-02T10:30Z` retired a waiver here
    and was unreadable there). `YYYY-MM-DD`, optionally `T` or one space, `HH:MM`, optional `:SS`
    (00-59) and `.fraction` (1-9 digits, read to the microsecond), then `Z`, `±HH:MM`, `±HHMM` or
    nothing (UTC). Anything else is unreadable in both engines."""
    text = (ts or "").strip().strip("`")
    m = re.fullmatch(r"([0-9]{4})-([0-9]{2})-([0-9]{2})(?:[T ]([0-9]{2}):([0-9]{2})"
                     r"(?::([0-9]{2})(?:\.([0-9]{1,9}))?)?(?:([Zz])|([+-])([0-9]{2}):?([0-9]{2}))?)?",
                     text)
    if not m:
        return _UNDATED
    year, month, day, hour, minute, second, frac, _z, sign, off_h, off_m = m.groups()
    try:
        if off_h is not None and (int(off_h) > 23 or int(off_m) > 59):
            return _UNDATED
        offset = timedelta(hours=int(off_h or 0), minutes=int(off_m or 0))
        moment = datetime(int(year), int(month), int(day), int(hour or 0), int(minute or 0),
                          int(second or 0), int((frac or "0")[:6].ljust(6, "0")),
                          tzinfo=timezone(-offset if sign == "-" else offset))
    except ValueError:
        return _UNDATED
    return moment


def recency(record, position):
    """Sort key for "which of these lines is newest": instant first, file order to break ties.

    Public because floor_guard.py orders waiver records by it: a waiver is a DECISIONS record, and
    two modules deciding "newest" differently is how a retired waiver keeps granting (PR #308
    review, P1).

    Position alone was the whole ordering guarantee (#318), which made the ledger's answer depend
    on who appended last rather than on when the decision was taken — so any merge, reorder or
    out-of-order append silently changed which decision was live. Position stays as the tiebreak
    because two decisions really can share an instant, and there the old behaviour is the only
    information available."""
    return (_instant(record.get("ts", "")), position)


def active(records):
    """Newest line per id wins — newest by TIMESTAMP, file order breaking ties. An answer of
    exactly 'superseded' retires the id."""
    latest = {}
    for position, record in enumerate(records):
        key = recency(record, position)
        current = latest.get(record["id"])
        if current is None or key > current[0]:
            latest[record["id"]] = (key, record)
    return [r for _key, r in latest.values() if r["answer"].strip().lower() != "superseded"]


def tally(records, lens):
    """Consecutive zero-finding dispatches for a lens, newest-first.

    Ordered by the same key as active() (#318): a streak counted in file order would be a
    different streak after a merge."""
    ident = f"lens-tally:{lens}"
    rows = [r for _key, r in sorted(
        ((recency(r, i), r) for i, r in enumerate(records) if r["id"] == ident),
        key=lambda pair: pair[0])]
    streak = 0
    for record in reversed(rows):
        if re.fullmatch(r"0+", record["answer"].strip()):
            streak += 1
        else:
            break
    never = lens in NEVER_GATE
    return {
        "lens": lens,
        "dispatches": len(rows),
        "zero_streak": streak,
        "never_gate": never,
        "may_gate_off": (not never) and streak >= GATE_OFF_STREAK,
    }


def cmd_append(args, net):
    pub = grant_pubkey(args.file, args.pin_ref)
    ts = args.ts or _now().strftime("%Y-%m-%dT%H:%M:%SZ")
    why = args.why
    if args.grant_sig and args.klass != "one-way":
        print("decisions: --grant-sig binds a one-way human grant; it has no meaning "
              f"on a {args.klass} line", file=sys.stderr)
        return EXIT_VIOLATION
    if args.klass == "one-way" and not args.source:
        print("decisions: class one-way with no human source — requires --source human:<name>, passed by the "
              "coordinator who received the grant — a source marker typed into --why "
              "is prose any worker can write, not a source", file=sys.stderr)
        return EXIT_VIOLATION
    if args.grant_sig and pub is None:
        print("decisions: --grant-sig given but no human grant pubkey is pinned "
              "(.orca/human-grant-pubkey) — refusing a signature nothing can verify",
              file=sys.stderr)
        return EXIT_VIOLATION
    if args.source:
        match = re.fullmatch(r"human:(\S+)", args.source)
        name = match.group(1) if match else ""
        if not HUMAN_NAME.match(name) or name.lower() in RESERVED_HUMAN_NAMES:
            print("decisions: --source must be shaped human:<name> and name a person, "
                  "not an agent role", file=sys.stderr)
            return EXIT_VIOLATION
        embedded = HUMAN_SOURCE_SUFFIX.search(why)
        effective_sig = args.grant_sig
        if embedded:
            if embedded.group(1) != name or (
                    embedded.group(2) and effective_sig
                    and embedded.group(2).lower() != effective_sig.lower()):
                print("decisions: --why carries a source marker that does not match "
                      "--source; refusing a smuggled or mismatched source", file=sys.stderr)
                return EXIT_VIOLATION
            effective_sig = effective_sig or embedded.group(2)
            why = why[:embedded.start()].rstrip()
        elif "source=" in why:
            print("decisions: --why carries a source marker that does not match "
                  "--source; refusing a smuggled or mismatched source", file=sys.stderr)
            return EXIT_VIOLATION
        if effective_sig and args.klass != "one-way":
            print("decisions: a grant signature embedded in --why binds a one-way "
                  f"grant; it has no meaning on a {args.klass} line", file=sys.stderr)
            return EXIT_VIOLATION
        if args.klass == "one-way" and pub is not None and not effective_sig:
            print("decisions: a human grant pubkey is pinned, so a one-way append "
                  "requires --grant-sig from the human's key (`sign-grant`)",
                  file=sys.stderr)
            return EXIT_VIOLATION
        if effective_sig and not args.ts:
            # Payload v2 binds the ts (P2-3): a default "now" can never be the stamp the
            # human signed, so say which flag is missing instead of failing verification.
            print("decisions: a grant signature binds the line's timestamp — pass the "
                  "--ts that sign-grant printed", file=sys.stderr)
            return EXIT_VIOLATION
        if effective_sig:
            if not re.fullmatch(r"[0-9a-fA-F]{128}", effective_sig):
                print("decisions: --grant-sig must be 128 hex characters", file=sys.stderr)
                return EXIT_VIOLATION
            why = f"{why} [source={args.source} sig={effective_sig.lower()}]"
        else:
            why = f"{why} [source={args.source}]"
    for name, value in (("ts", ts), ("id", args.id), ("answer", args.answer), ("why", why),
                        ("task", args.task or "")):
        if SEP_CHAR in value or _has_line_break(value):
            print(f"decisions: {name} may not contain '{SEP_CHAR}' or a line break "
                  "(one record, one line)", file=sys.stderr)
            return EXIT_VIOLATION
    line = format_line(ts, args.id.strip(), args.klass, args.answer.strip(), why.strip(),
                       (args.task or "").strip())
    record = parse_line(line)
    if record is None:
        print("decisions: refusing to write an unparseable line", file=sys.stderr)
        return EXIT_VIOLATION
    record["lineno"] = 0
    problems = validate(record, net, pub)
    if record["class"] != "one-way":
        existing = read_lines(args.file)
        prior_ow = sorted(
            ((recency(r, i), r) for i, r in enumerate(existing)
             if r["id"] == record["id"] and not _is_standing_malformed(r)
             and _valid_one_way(r, pub)),
            key=lambda pair: pair[0],
        )
        if prior_ow and not _is_waiver_retirement(record, prior_ow[-1][1]):
            problems.append(
                f"class monotonicity: id {record['id']!r} already has a standing one-way "
                f"decision and cannot be downgraded to {record['class']!r} (#772)"
            )
    if problems:
        print("decisions: refused:", file=sys.stderr)
        for p in problems:
            print(f"  - {p}", file=sys.stderr)
        return EXIT_VIOLATION
    path = Path(args.file)
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        exists = path.exists()
        with path.open("a+b") as fh:
            # One write per record: end an unterminated last line first, or the new record is
            # glued onto it and neither parses as itself (#811 AR-08, as events.py does).
            head = ""
            if not exists:
                head = "# DECISIONS\n\n`ts · gate-or-ask-id · class · answer · why · task_id?`\n\n"
            elif fh.seek(0, os.SEEK_END) > 0:
                fh.seek(-1, os.SEEK_END)
                if fh.read(1) != b"\n":
                    head = "\n"
            fh.write((head + line + "\n").encode("utf-8"))
            fh.flush()
            os.fsync(fh.fileno())  # a crash right after the append must not lose it (#811 AR-80)
    except OSError as err:
        raise DecisionsError(f"{path} could not be appended: {err}") from err
    print(line)
    return EXIT_OK


def cmd_active(args, _net):
    records = read_lines(args.file)
    rows = active(standing(records, grant_pubkey(args.file, args.pin_ref)))
    if args.json:
        print(json.dumps([{k: r[k] for k in ("ts", "id", "class", "answer", "why", "task_id")}
                          for r in rows], indent=2))
    else:
        for r in rows:
            print(r["raw"])
    return EXIT_OK


def cmd_tally(args, _net):
    records = read_lines(args.file)
    result = tally(records, args.lens)
    if args.json:
        print(json.dumps(result, indent=2))
    else:
        gate = "may auto-gate off" if result["may_gate_off"] else (
            "NEVER_GATE" if result["never_gate"] else "stays on")
        print(f"lens={result['lens']} dispatches={result['dispatches']} "
              f"zero_streak={result['zero_streak']} → {gate}")
    return EXIT_OK


def _base_record_counts(log_path, base_ref):
    """Counter of raw record lines in `log_path` as committed at `base_ref` (#772)."""
    if not base_ref or base_ref.startswith("-"):
        raise DecisionsError(f"--base {base_ref!r} must name a git ref, not an option")
    root = _repo_for_path(log_path, Path(__file__).resolve().parent.parent.parent)
    lexical = Path(os.path.abspath(log_path))
    real = lexical.resolve()
    try:
        rel = real.relative_to(root).as_posix()
    except ValueError as err:
        raise DecisionsError(
            f"--base requires {log_path} to sit inside repository {root}"
        ) from err
    here = Path(__file__).resolve().parent
    spec = importlib.util.spec_from_file_location("gitexec", here / "gitexec.py")
    gitexec = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(gitexec)

    def git(*args):
        try:
            return subprocess.run(gitexec.argv("-C", str(root), *args), capture_output=True,
                                  timeout=60, env=gitexec.custody_env(), stdin=subprocess.DEVNULL)
        except (OSError, subprocess.SubprocessError) as err:
            raise DecisionsError(f"git {args[0]} failed to run: {err}") from err

    def run(*args):
        proc = git(*args)
        return proc.returncode, proc.stdout.decode("utf-8", "surrogateescape")

    commit, shown, local, why = gitexec.base_commit(run, base_ref)
    if commit is None:
        raise DecisionsError(f"--base {base_ref!r} {why} — cannot read base ledger in {root}")
    if local:
        lane = gitexec.sound_lane()
        if lane:
            raise DecisionsError(
                f"{lane} claims a sound lane, but --base {shown!r} is {local} ({commit[:12]}), "
                "not a remote-tracking ref or full commit id"
            )
    listing = git("ls-tree", "--name-only", "--full-tree", commit, "--", rel)
    if listing.returncode != 0:
        raise DecisionsError(f"cannot list {rel} at --base {base_ref} ({commit[:12]})")
    if rel not in listing.stdout.decode("utf-8", "replace").splitlines():
        return Counter()
    blob = git("cat-file", "blob", f"{commit}:{rel}")
    if blob.returncode != 0:
        raise DecisionsError(f"{base_ref}:{rel} is listed but unreadable")
    base_records = []
    for line in blob.stdout.decode("utf-8", "replace").splitlines():
        rec = parse_line(line)
        if rec:
            base_records.append(rec["raw"])
    return Counter(base_records)


def cmd_check(args, net):
    pub = grant_pubkey(args.file, args.pin_ref)
    records = read_lines(args.file)
    since = getattr(args, "since", None)
    base_ref = getattr(args, "base", None)
    fence = None
    if since:
        if not re.fullmatch(r"\d{4}-\d{2}-\d{2}", since):
            print(f"decisions: --since {since!r} is not a date (YYYY-MM-DD)", file=sys.stderr)
            return EXIT_CANNOT_RUN
        fence = _instant(since + "T00:00:00Z")
        if fence == _UNDATED:  # #811 AR-78: `2026-13-45` is shaped like a date and is none
            print(f"decisions: --since {since!r} is not a valid calendar date", file=sys.stderr)
            return EXIT_CANNOT_RUN
    base_counts = _base_record_counts(args.file, base_ref) if base_ref else None
    checked, legacy = [], 0
    for pos, record in enumerate(records):
        instant = _instant(record.get("ts", ""))
        untouched = False
        if base_counts is not None and base_counts[record["raw"]] > 0:
            base_counts[record["raw"]] -= 1
            untouched = True
        # An unreadable stamp sorts before everything (_UNDATED): judged, never skipped as
        # history, or `2026-10-26T99:99:99Z` would carry any line past the fence (PR #707 review).
        # With --base, only lines UNTOUCHED since <base> may pass under --since (#772).
        may_skip = untouched if base_counts is not None else True
        if may_skip and fence is not None and instant != _UNDATED and instant < fence:
            legacy += 1  # history from before the rule it would fail: counted, never re-litigated
            continue
        checked.append((pos, record))
    # Standing valid one-way records across the full log anchor class monotonicity (#772).
    ow_by_id = {}
    for pos, r in enumerate(records):
        if not _is_standing_malformed(r) and _valid_one_way(r, pub):
            ow_by_id.setdefault(r["id"], []).append((recency(r, pos), pos, r))
    for rows in ow_by_id.values():
        rows.sort(key=lambda triple: triple[0])
    failures = []
    for pos, record in checked:
        for problem in validate(record, net, pub):
            failures.append(f"{args.file}:{record['lineno']}: {problem}")
        if record["class"] != "one-way":
            rec_key = recency(record, pos)
            prior_ow = [t for t in ow_by_id.get(record["id"], ())
                        if t[0] < rec_key or t[1] < pos]
            if prior_ow and not _is_waiver_retirement(record, prior_ow[-1][2]):
                failures.append(
                    f"{args.file}:{record['lineno']}: class monotonicity: id {record['id']!r} "
                    f"already has a standing one-way decision and cannot be downgraded to "
                    f"{record['class']!r} (#772)"
                )
    if failures:
        for f in failures:
            print(f, file=sys.stderr)
        return EXIT_VIOLATION
    tail = f" ({legacy} earlier record(s) before {since} not re-checked)" if fence is not None else ""
    print(f"decisions: {len(checked)} record(s) valid in {args.file}{tail}")
    return EXIT_OK


def _seed_in_unignored_worktree(path):
    """True when `path` sits in ANY git work tree without ignore coverage.

    Delegates to dispatch-sign.py's custody probe (the fleet's single
    implementation: a .git-ancestor walk plus an env-aware rev-parse, then
    check-ignore, failing closed on unknown ignore status) so the two seed
    tools can never drift apart (PR #546 review)."""
    here = Path(__file__).resolve().parent
    spec = importlib.util.spec_from_file_location(
        "dispatch_sign", here / "dispatch-sign.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod._in_unignored_worktree(path)


def cmd_grant_keygen(args, _net):
    """Generate the human grant seed OFF-repo and its public key beside it."""
    out = Path(args.out).expanduser()
    pub_path = Path(str(out) + ".pub")
    if _seed_in_unignored_worktree(out) and not args.in_repo_ok:
        print("decisions: grant-keygen refuses to write a human seed inside a git "
              "work tree that does not ignore it (it is a private key — one "
              "`git add -A` would publish it; keep it with your other keys, e.g. "
              "~/.open-fleet/human-grant-key; --in-repo-ok overrides)", file=sys.stderr)
        return EXIT_VIOLATION
    if out.exists() or pub_path.exists():
        print(f"decisions: refusing to overwrite {out} or {pub_path}", file=sys.stderr)
        return EXIT_VIOLATION
    seed = os.urandom(32)
    pub = _ed25519().publickey(seed)
    try:
        out.parent.mkdir(parents=True, exist_ok=True)
        fd = os.open(out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(seed.hex() + "\n")
        pub_path.write_text(pub.hex() + "\n", encoding="utf-8")
    except OSError as err:
        raise DecisionsError(f"grant key could not be written: {err}") from err
    print(pub.hex())
    print(f"decisions: seed at {out} (never commit it, never give it to a worker); "
          f"commit {pub_path} as .orca/human-grant-pubkey to turn signed grants on",
          file=sys.stderr)
    return EXIT_OK


def cmd_sign_grant(args, _net):
    """Print the grant signature (hex only) for one exact decision line."""
    key_path = Path(args.key).expanduser()
    try:
        mode = stat.S_IMODE(key_path.stat().st_mode)
    except OSError as err:
        raise DecisionsError(f"grant key {args.key} is not a readable hex seed: {err}") from err
    if mode & 0o077:
        print(f"decisions: seed custody: {key_path} is mode {mode:04o} — readable beyond its owner; "
              "refusing (chmod 0600, or grant-keygen anew)", file=sys.stderr)
        return EXIT_VIOLATION
    if _seed_in_unignored_worktree(key_path):
        print(f"decisions: seed custody: {key_path} is inside a git work tree that does not ignore it — "
              "one `git add -A` would commit the private seed; refusing", file=sys.stderr)
        return EXIT_VIOLATION
    try:
        seed = bytes.fromhex(key_path.read_text(encoding="utf-8").strip())
    except (OSError, ValueError) as err:
        raise DecisionsError(f"grant key {args.key} is not a readable hex seed: {err}") from err
    if len(seed) != 32:
        raise DecisionsError(f"grant key {args.key} is not a 32-byte seed")
    why = args.why
    embedded = HUMAN_SOURCE_SUFFIX.search(why)
    if embedded:
        why = why[:embedded.start()].rstrip()
    ts = args.ts or _now().strftime("%Y-%m-%dT%H:%M:%SZ")
    if not TS_PREFIX.match(ts) or _instant(ts) == _UNDATED:
        print(f"decisions: --ts {ts!r} is not an ISO timestamp", file=sys.stderr)
        return EXIT_VIOLATION
    if (_instant(ts) - _now()).total_seconds() > MAX_FUTURE_SKEW_SECONDS:
        print("decisions: refusing to sign a grant stamped in the future — it would "
              "out-rank every later decision on this id (P2-3)", file=sys.stderr)
        return EXIT_VIOLATION
    source = getattr(args, "source", None)
    if source is not None:
        match = re.fullmatch(r"human:(\S+)", source)
        name = match.group(1) if match else ""
        if not HUMAN_NAME.match(name) or name.lower() in RESERVED_HUMAN_NAMES:
            print("decisions: --source must be shaped human:<name> and name a person, "
                  "not an agent role", file=sys.stderr)
            return EXIT_VIOLATION
    ed = _ed25519()
    sig = ed.signature(
        grant_payload(args.id.strip(), args.answer.strip(), why.strip(),
                      (args.task or "").strip(), ts=ts, klass="one-way",
                      source=source),
        seed, ed.publickey(seed))
    print(sig.hex())
    print(f"decisions: signed for ts={ts} — append this grant with --ts {ts}",
          file=sys.stderr)
    return EXIT_OK


def build_parser():
    p = argparse.ArgumentParser(
        prog="decisions.py",
        description="Append to, read and validate the DECISIONS log.",
        epilog="exit 0 ok / 1 validation failure / 2 could-not-run",
    )
    p.add_argument("--file", default=decisions_path(),
                   help=f"DECISIONS log path (default ${PRIMARY_DECISIONS_ENV}, ${DECISIONS_ENV}, or {DEFAULT_LOG})")
    p.add_argument("--doors", default=None, help="one-way door registry (default runtime/one-way-doors.json)")
    p.add_argument("--pin-ref", default=None,
                   help="read .orca/human-grant-pubkey from this git ref and refuse a working "
                        "tree whose pin differs; use it whenever the tree being checked could "
                        "have been written by a worker. Must be a commit id or a full "
                        "remote-tracking ref (refs/remotes/origin/main) that exists under exactly "
                        "that name, every symbolic hop remote-tracking too — no ref-name "
                        "expansion, no ~1/^/@{…} suffix — resolved once (W3-07); trustworthy "
                        "only in a clone the checked "
                        "change cannot write refs in (the coordinator's fetch, a CI checkout); "
                        "required when ORCA_PROVENANCE / OPEN_FLEET_PROVENANCE claims a sound lane")
    sub = p.add_subparsers(dest="command", required=True)

    a = sub.add_parser("append", help="validate and append one decision line")
    a.add_argument("--id", required=True, help="gate or ask id, e.g. lens-tally:security")
    a.add_argument("--class", dest="klass", required=True, choices=CLASSES, help="decision class")
    a.add_argument("--answer", required=True, help="what was decided (a finding count, for a lens tally)")
    a.add_argument("--why", required=True, help="why — never empty")
    a.add_argument("--task", default=None, help="optional task id")
    a.add_argument("--source", default=None, help="human:<name> — required for class one-way")
    a.add_argument("--grant-sig", default=None,
                   help="128-hex grant signature from sign-grant; required for one-way "
                        "once .orca/human-grant-pubkey is pinned")
    a.add_argument("--ts", default=None,
                   help="ISO timestamp (default: now, UTC; at most a few minutes ahead — "
                        "required with a grant signature, which binds it)")

    sub.add_parser("active", help="list non-superseded decisions").add_argument(
        "--json", action="store_true", help="emit JSON")

    t = sub.add_parser("tally", help="zero-finding dispatch streak for a lens")
    t.add_argument("--lens", required=True, help="lens name, e.g. security")
    t.add_argument("--json", action="store_true", help="emit JSON")

    s = sub.add_parser("check", help="validate an existing log")
    s.add_argument("--since", default=None, metavar="YYYY-MM-DD",
                   help="check only records stamped on or after this date; earlier records are "
                        "history from before the rules they would fail and are counted, not judged")
    s.add_argument("--base", default=None, metavar="REF",
                   help="git ref to compare against; every record newly added or modified relative "
                        "to this ref is checked regardless of --since (closes backdated records)")

    k = sub.add_parser("grant-keygen", help="generate the human grant keypair (seed off-repo)")
    k.add_argument("--out", required=True, help="seed path, e.g. ~/.open-fleet/human-grant-key")
    k.add_argument("--in-repo-ok", action="store_true",
                   help="allow writing the seed inside this repo (not recommended)")

    s = sub.add_parser("sign-grant", help="print the grant signature for one decision line")
    s.add_argument("--key", required=True, help="human grant seed path from grant-keygen")
    s.add_argument("--id", required=True)
    s.add_argument("--answer", required=True)
    s.add_argument("--why", required=True)
    s.add_argument("--task", default=None)
    s.add_argument("--source", default=None, metavar="human:<name>",
                   help="human:<name> bound into the signature (payload v3); prevents rewriting "
                        "the recorded signer")
    s.add_argument("--ts", default=None,
                   help="the exact ts the appended line will carry (default: now, UTC; "
                        "printed on stderr) — payload v3/v2 binds it")
    # #811 AR-79: the three ledger options are also read after the subcommand, as the native
    # engine reads them (`decisions.py append --file X ...`). Absent there, the value given
    # before the subcommand (or its default) stands; given there, it wins.
    for sp in sub.choices.values():
        for flag in ("--file", "--doors", "--pin-ref"):
            sp.add_argument(flag, default=argparse.SUPPRESS,
                            help=f"as {flag} before the subcommand")
    return p


def main(argv=None):
    args = build_parser().parse_args(argv)
    handlers = {"append": cmd_append, "active": cmd_active, "tally": cmd_tally,
                "check": cmd_check, "grant-keygen": cmd_grant_keygen,
                "sign-grant": cmd_sign_grant}
    try:
        net = load_doors(args.doors)
        return handlers[args.command](args, net)
    except DecisionsError as err:
        print(f"decisions: could not run: {err}", file=sys.stderr)
        return EXIT_CANNOT_RUN


if __name__ == "__main__":
    sys.exit(main())
