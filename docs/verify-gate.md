# The Verify Gate — Native Hooks and Off-Worker Verification

[Documentation Hub](README.md) · [Install](install.md) · [Concepts](concepts.md#independent-verification) · [Troubleshooting](troubleshooting.md#the-gate-blocks-a-turn-or-task)

`open-fleet` packages its independent verifier ([`runtime/scripts/verify.py`](../runtime/scripts/verify.py)) as a fail-closed **completion gate** ([`runtime/scripts/verify-gate.sh`](../runtime/scripts/verify-gate.sh)): a unit of work cannot be marked complete until its SHA-bound evidence manifest passes verification against authorities outside the worker's own narration.

On this page:
- [Install paths, and which ones carry the gate](#install-paths-and-which-ones-carry-the-gate)
- [Native path — plugin hooks](#native-path--plugin-hooks-set-claude_plugin_root)
- [Fallback path — CI, MCP Task, and SDK subprocess](#fallback-path--where-allowmanagedhooksonly-disables-plugin-hooks)
- [Trust boundary](#trust-boundary)
- [Signed dispatch and verifier transcripts](#signed-dispatch--what-it-binds-and-where-the-key-comes-from-135)

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/diagrams/verify-gate.jpg">
    <source media="(prefers-color-scheme: light)" srcset="assets/diagrams/verify-gate-light.jpg">
    <img src="assets/diagrams/verify-gate-light.jpg" alt="The completion gate: the coordinator sets the gate env (OPEN_FLEET_MANIFEST or ORCA_MANIFEST), a Stop or TaskCompleted hook fires verify-gate.sh, verify.py re-derives scope and review and reads the negative control, replaying it in a throwaway worktree when OPEN_FLEET_EXECUTE_NC or ORCA_EXECUTE_NC is set, then exit 0 allows or exit 2 blocks, fail-closed; the verdict is advisory inside the worker's own session and sound where CI, MCP-Task or an SDK subprocess owns the env" width="820">
  </picture>
</p>

## Install paths, and which ones carry the gate

| Install path | `${CLAUDE_PLUGIN_ROOT}` | Completion gate behavior |
|---|---|---|
| **Claude Code plugin** (`/plugin install open-fleet@open-fleet`) | Set by Claude Code | Automatically wired by [`hooks/hooks.json`](../hooks/hooks.json); confirm activation in the plugin manager |
| **Symlink install** (`sh scripts/install.sh` or `ln -s`) | **Unset** | **Off until wired:** run `sh hooks/print-settings-snippet.sh` and merge the output into `~/.claude/settings.json` |
| **Copy installer** (repo root copy) | Unset | **Unsupported from source root** — copying a single skill folder severs relative `playbooks/` and `runtime/` paths; use a published `dist/` bundle ([Install](install.md#copy-installers-and-bundles)) |

[`hooks/settings-snippet.json`](../hooks/settings-snippet.json) provides the `Stop` and `TaskCompleted` hook definitions, and [`hooks/print-settings-snippet.sh`](../hooks/print-settings-snippet.sh) resolves the absolute path to your local `open-fleet` clone (`--check` verifies the template and gate script exist on disk).

---

## Native path — plugin hooks (set `${CLAUDE_PLUGIN_ROOT}`)

[`hooks/hooks.json`](../hooks/hooks.json) binds two lifecycle events to [`runtime/scripts/verify-gate.sh`](../runtime/scripts/verify-gate.sh):

- **`TaskCompleted` (`--event task`):** Per-unit completion hook. Requires `ORCA_MANIFEST` to be set and valid; exits `2` to block completion and return feedback if the manifest is missing or fails any check.
- **`Stop` (`--event stop`):** Turn-end hook. If no unit is in progress (`ORCA_MANIFEST` is unset), it exits `0` to allow normal conversation turns. If `ORCA_MANIFEST` is set, it runs full verification and exits `2` (fail-closed) if any check fails.

Two host limits bound what the native path can promise, and the gate is built around both:

- **The hook timeout fails open.** Claude Code cancels a command hook at its timeout (600 s by default) and discards its output; on `Stop` and `TaskCompleted` only exit `2` blocks, so a verifier still replaying the negative control (up to 3 × 600 s) when the host gave up would let the turn end. `hooks/hooks.json` and the settings snippet therefore set `"timeout": 2400` on both hooks, and `verify-gate.sh` stops its own verifier at `ORCA_GATE_TIMEOUT_S` (default 2100, below the host limit) and **blocks**: a verdict that never arrived is not a pass. Keep the two numbers in that order.
- **Stop blocks are capped.** Claude Code ends the turn after 8 consecutive Stop-hook continuations whatever the hook says, so a unit that cannot pass (an unreachable `gh`, a manifest naming a missing artifact) stops the turn after eight RED rounds. The sound surfaces below have no such cap; this is one more reason the native path is advisory.

```text
Coordinator sets gate environment variables
   → TaskCompleted / Stop hook invokes verify-gate.sh
       → verify.py re-derives claims against external authorities:
          • Scope         ← Coordinator-frozen contract source & digest
          • Ancestry      ← git merge-base --is-ancestor on BASE
          • Review        ← GitHub API APPROVED review at head_sha
          • Neg. control  ← Executed replay in a throwaway worktree (when OPEN_FLEET_EXECUTE_NC / ORCA_EXECUTE_NC is set)
          • Commands      ← Worktree-bound exit-0 command records
           → exit 0 (ALLOW) · exit 2 (BLOCK, fail-closed)
```

Every exit `2` also prints `verify-gate: BLOCKING` on stdout, with the reason on stderr: Claude Code treats an exit `2` with blank stdout and a stderr that says `No such file` or `can't open` as a missing hook script and does not block on it.

### Environment variables (`OPEN_FLEET_*` and `ORCA_*`)

Every input below is read by `verify-gate.sh` under both its neutral `OPEN_FLEET_*` name and its legacy `ORCA_*` alias ([Multi-runtime guide](runtimes.md); `OPEN_FLEET_MANIFEST` also accepts `OPEN_FLEET_GATE_MANIFEST` or `ORCA_MANIFEST`). If both spellings are set to conflicting values, `verify-gate.sh` fails closed (exit `2`):

- `ORCA_MANIFEST` (`OPEN_FLEET_MANIFEST` / `OPEN_FLEET_GATE_MANIFEST`) — Path to the unit's JSON evidence manifest. Required for `TaskCompleted`; on `Stop`, unset means no unit is in flight (exit `0`), while a named-but-missing file blocks (exit `2`).
- `ORCA_CONTRACT_SOURCE` / `ORCA_CONTRACT_DIGEST` (`OPEN_FLEET_CONTRACT_SOURCE` / `OPEN_FLEET_CONTRACT_DIGEST`) — The frozen contract `path@ref` and its SHA-256 digest. Without both, scope verification fails closed.
- `ORCA_UNIT_CLASS` (`OPEN_FLEET_UNIT_CLASS`) — `mutation | report-only | planning` (defaults to `mutation` when unset or unrecognized). On an unsigned native run, a `report-only` or `planning` claim is cross-checked against `base_sha..head_sha`: if any non-prose file changed (tests count as code whatever their suffix, a rename counts both paths, and a `.txt` file is prose only inside a `docs/` or `doc/` directory and never a `requirements*.txt`, `constraints*.txt` or `CMakeLists.txt` manifest), if the range cannot be resolved, or if `base_sha == head_sha`, the check fails (`RED`). A valid prose-only (docs) commit range passes with an `(unsupervised)` label unless authorized by a signed dispatch record.
- `ORCA_REPO` (`OPEN_FLEET_REPO`) — `owner/name` for the GitHub review lookup. Approvals count only from non-author accounts with `OWNER`, `MEMBER`, or `COLLABORATOR` standing, while `CHANGES_REQUESTED` from any non-author blocks. Required on sound off-worker lanes (`ORCA_PROVENANCE` / `OPEN_FLEET_PROVENANCE` set or enforcement mode); `gh` is resolved once at startup, and every directory and symlink hop from `/` to the binary must be beyond the worker's reach: not under the work tree or the temp dir, and not owned or writable by the running user (a probe, never a list of bin-directory names).
- `ORCA_BASE` / `ORCA_SYMBOL` (`OPEN_FLEET_BASE` / `OPEN_FLEET_SYMBOL`) — Integration base branch for git ancestry verification and an optional symbol to grep on `origin/<base>` (resolved as `refs/remotes/origin/<base>`; `main`, `origin/main` and `refs/remotes/origin/main` all name `refs/remotes/origin/main` in both engines, and any other spelling (a commit id, another remote's ref) names a branch origin does not hold, so it is the missing case below; so a tag named `origin/<base>` cannot stand in for it — once, by its exact name (W3-07): with that ref absent, a local `refs/heads/refs/remotes/origin/<base>` branch never answers for it, a `<base>` carrying a revision suffix (`main~1`) is no ref, and the ancestry, base-binding and symbol reads all name the resolved commit). Missing `origin/<base>` is a `NOTE` on the advisory native path and fatal on sound off-worker lanes. Named, the base also binds the manifest's `base_sha`: it must be an ancestor of the branch, because the executed control restores production files from it and a worker-chosen base (a poison commit) would turn any test RED under the revert. A sound lane that executes the control must name the base.
- `ORCA_NC_COMMAND` (`OPEN_FLEET_NC_COMMAND`) — The authoritative criterion-bound test command that the negative control must turn `RED` (forwarded as `--nc-command`). Must match `negative_control.command` in the manifest, and is **required whenever `ORCA_EXECUTE_NC` (`OPEN_FLEET_EXECUTE_NC`) is set** so a worker cannot nominate a trivial self-chosen command.
- `ORCA_EXECUTE_NC` (`OPEN_FLEET_EXECUTE_NC`) — A switch (on: `1|true|yes|on`; off: unset, empty, `0|false|no|off`; any other spelling blocks). On, it forwards `--execute-nc`, which **executes the negative control** in a throwaway worktree rather than merely reading the manifest's description:
  - **Replay phases:** Checks out `head_sha`, applies the control (`tool: revert` restores `negative_control.paths` from `base_sha`, or `tool: hand` applies the quoted unified diff), seals the tree into a sibling commit, and executes `3 runs of the bound command` across `4 checkouts` (1 scratch worktree to apply and seal the control + 1 isolated checkout per phase) with a 600 s timeout each:
    1. Clean `head_sha` → must exit **0** (`GREEN`)
    2. Sealed control tree → must exit **non-zero** (`RED`) with a real test assertion failure
    3. Clean `head_sha` → must exit **0** (`GREEN`)
  - **Hygienic environment & git isolation:** Runs under a minimal 6-variable environment floor (`PATH`, `HOME`, `TMPDIR`/`TMP`/`TEMP`, `LANG`/`LC_*`) with fresh empty `HOME` and `TMPDIR` per phase, tag signatures stripped, `core.hooksPath=/dev/null` and `core.fsmonitor=false`. The scratch worktree is not a linked worktree of the repository: it is checked out, the control applied and the tree sealed against a git dir the verifier builds over the repository's object store, whose config defines no `clean`/`smudge` filter, `textconv` or `merge` driver (the repository's `info/attributes` and `core.attributesFile` content ride as data), so one the worker's `.gitattributes` or shared `info/attributes` selects runs nowhere — even one added to the shared config while the control is being prepared (W4 custody sweep). The repository's declared drivers are still listed and blanked as a belt; an unreadable driver list blocks.
  - **Production-code binding:** The reverted or patched paths must be production files modified in `base_sha..head_sha` (never test files discovered by `pytest`, `unittest`, `jest`, or `vitest`), and syntax/import load errors are rejected as stillborn mutants.
- `ORCA_NO_GH` (`OPEN_FLEET_NO_GH`) — A switch with the same spellings as `ORCA_EXECUTE_NC` (`ORCA_NO_GH=false` is off; it used to switch the waiver ON). On, it enables the offline **no-gh lane**, switching review verification from GitHub API lookup to a local reviewer artifact (a trust downgrade; see [Trust boundary](#trust-boundary)). **Requires `ORCA_EXECUTE_NC` (`OPEN_FLEET_EXECUTE_NC`)** and an out-of-band coordinator contract.
- `ORCA_GATE_TIMEOUT_S` (`OPEN_FLEET_GATE_TIMEOUT_S`) — Seconds the verifier may run before the gate stops it and blocks (default 2100; must stay below the host hook timeout, 2400 in `hooks/hooks.json`).
- `ORCA_UNIT_LANE` (`OPEN_FLEET_UNIT_LANE`) — `A | B | 0` lane classification from dispatch (forwarded as `--lane`). Rejects Lane-0 mutations and `dark-eligible` claims outside Lane A.
- `ORCA_LIGHTING` (`OPEN_FLEET_LIGHTING`) — Coordinator lighting classification (`lit` or `dark-eligible`). Setting `dark-eligible` waives human/build-blind review and therefore **requires `ORCA_EXECUTE_NC` (`OPEN_FLEET_EXECUTE_NC`)**.
- `ORCA_PROVENANCE` (`OPEN_FLEET_PROVENANCE`) — `ci|mcp|sdk|dispatch` asserting that the environment was populated off-worker; enables strict authority enforcement and suppresses the in-session advisory `NOTE`.
- `ORCA_DISPATCH_RECORD` (`OPEN_FLEET_DISPATCH_RECORD`) — Path (or `path@ref`) to the coordinator-signed dispatch envelope binding the contract digest, unit class, profile, and lighting.
- `ORCA_DISPATCH_PUBKEY` (`OPEN_FLEET_DISPATCH_PUBKEY`) — Ed25519 verifying public key overriding repository key discovery (trustworthy only when set off-worker). Without it the gate reads `.orca/dispatch-pubkey` as a reviewed blob at `origin/HEAD`'s remote-tracking target, else at `origin/<ORCA_BASE>`, else — on GitHub Actions — at the pull request's base (see the discovery order below); the working-tree copy is read only on the advisory native lane, never where `ORCA_PROVENANCE` claims soundness (that tree is the graded worker's to write).

`verify.py` itself also takes `--git-dir <worktree>` (the checkout to verify when it is not the process cwd), `--evidence-root <dir>` (where manifest-relative artifact paths resolve) and `--retention-pubkey <path|path@ref>` (the coordinator's trust key for the retention receipt, #608); `verify-gate.sh` forwards none of them, so a coordinator that needs them runs the verifier directly.

---

## Fallback path — where `allowManagedHooksOnly` disables plugin hooks

In enterprise environments where `allowManagedHooksOnly` disables user or plugin hooks, run the exact same verifier off-hook:

1. **CI pipeline gate (recommended):**
   ```yaml
   - name: Verify unit evidence manifest
     run: |
       git fetch origin "${ORCA_BASE:?set ORCA_BASE to the integration branch}"
       python3 -I runtime/scripts/verify.py --manifest "$ORCA_MANIFEST" \
         --contract-source "$ORCA_CONTRACT_SOURCE" --contract-digest "$ORCA_CONTRACT_DIGEST" \
         --repo "$GITHUB_REPOSITORY" --base "$ORCA_BASE" \
         --execute-nc --nc-command "$ORCA_NC_COMMAND" --provenance ci
   ```
   *(Pass `--execute-nc --nc-command "$ORCA_NC_COMMAND"` so the CI runner replays the negative control in a throwaway worktree rather than merely reading the manifest's artifact text. Require an explicit integration-branch ref `ORCA_BASE` after `git fetch origin` rather than falling back to `main` or `$GITHUB_BASE_REF`, since unit commits land on the integration `BASE` branch before promotion.)*
2. **MCP Task:** Expose `verify.py` as an MCP Task awaited by the coordinator before advancing the ledger ([Platform capabilities](platform-ride.md)).
3. **SDK subprocess:** Invoke `runtime/scripts/verify-gate.sh` directly from the coordinator process at unit boundaries.

---

## Trust boundary

`verify.py` validates worker claims against external authorities, **but those checks are only as sound as the provenance of the environment variables that configure them**:

- **In-session native hooks (`Stop` / `TaskCompleted`) are ADVISORY:** Because native hooks execute inside the worker's own shell environment, a compromised or adversarial worker could alter `ORCA_*` variables or local git refs. Native hooks catch accidental omissions and malformed manifests as defense-in-depth, and emit an advisory `NOTE` unless `ORCA_PROVENANCE` confirms off-worker execution.
- **CI, MCP Task, and coordinator subprocesses are SOUND:** When an external process owns the environment and runs against a clean fetch of the repository with system-owned binaries (`git`, `gh`, `gitleaks`), the worker cannot tamper with the contract digest, unit class, or verifying key. A `gitleaks` whose custody probe says the worker could have replaced it is **not run** on any lane claiming soundness — a `--provenance` lane, or the enforcement lane a signed dispatch record and pubkey open, the same predicate that fails a worker-writable `git` closed — and the verdict NOTE says only the built-in credential floor scanned the evidence (W3-10).
- **The `ORCA_NO_GH` lane is an explicit downgrade:** Setting `ORCA_NO_GH` replaces the independent GitHub API review check with a local review artifact corroborated by the coordinator contract. It is intended only for sanctioned offline environments and must never be enabled in shared CI templates where it would downgrade review verification.
- **The verifier's interpreter never imports the graded tree's siblings (W3-01):** `python3 <dir>/verify.py` puts `<dir>` — in a worker's checkout, the worker's own `runtime/scripts` — ahead of the standard library on `sys.path`, so a committed `runtime/scripts/json.py` used to *be* the verifier's `json` and could turn a RED verdict GREEN, bound by no toolchain hash (the toolchain lists first-party files only). Every control-plane entry point now drops its own directory from `sys.path` as its first statement, before any other import, and `verify-gate.sh` runs the verifier as `python3 -I`; prefer `-I` wherever you invoke a script yourself. The signed transcript does **not** list other `.py` files beside the verifier: with the guard none of them can load by name, the guard is part of `verify.py`'s own hashed bytes (so a toolchain match proves it ran), and a list of unrelated siblings would bind nothing `run_report.py` could judge. `tests/test_entrypoint_guard.py` names every guarded entry point and plants every stdlib module name beside them and at the repository root. No control-plane script puts the root on `sys.path` either: `preflight.py` and `orca_cli.py` register the `runtime` package by path, since a root on the path let a root-level `typing.py` or `__future__.py` answer while the provider registry loaded (`preflight.py --mode readonly` runs over graded trees). `scripts/shard-tests.py` alone still does, deliberately — it imports the checkout's own `tests/` package, the graded tree's code it runs anyway.

---

### Signed dispatch — what it binds, and where the key comes from (#135)

> [!NOTE]
> **Implemented mechanism, dormant by default:** The Ed25519 signing mechanisms below are implemented in `runtime/scripts/dispatch-sign.py`, `verify.py`, and `run_report.py`. Today, no mission or playbook signs a dispatch by default, and the **signed verifier transcript** flow is exercised by no real run yet. **Committing `.orca/dispatch-pubkey` is the enforcement switch for both**: once committed on the default branch, `verify-gate.sh` requires a valid signed dispatch record. For `run_report.py`, a report pin already in the grading branch's history reads the key at that pin, so a pin from before the key landed retains the unsigned path. A pin outside that history reads the key at the current grading branch instead, so an older fork does not avoid the signed-transcript requirement.

When `.orca/dispatch-pubkey` is active, the coordinator signs a canonical dispatch record (`runtime/scripts/dispatch-sign.py`) binding:
- **Core fields:** `manifest_id`, `contract_digest`, `unit_class`, `lighting`, `profile`, `parent_profile`, and optional lane flags (`no_gh`, `lane`, `execute_nc`).
- **Optional negative-control pins:** `nc_paths` (as a set), `nc_command`, and `nc_artifact_sha256` (when known at dispatch time, such as targeted bug-fix reruns).

**Verifying key discovery order in `verify-gate.sh`:**
1. `ORCA_DISPATCH_PUBKEY` environment variable (trustworthy when set off-worker via `ORCA_PROVENANCE=ci|mcp|sdk|dispatch`).
2. `.orca/dispatch-pubkey` read from `refs/remotes/origin/HEAD` in the target repository — at its FULL symbolic target, which must itself be a remote-tracking `refs/remotes/…` ref (W3-02: `origin/HEAD` re-pointed at a local branch the worker moves is refused with a NOTE, never read) — else from `refs/remotes/origin/<ORCA_BASE>` when a base is named (a CI clone made by `actions/checkout` carries no `origin/HEAD`), whose final target, through any symbolic chain, must likewise be remote-tracking. Each hop is looked up by its EXACT name in the clone's `refs/remotes/` listing and must exist there, and a symbolic hop's target is read on its own with `git symbolic-ref --no-recurse` (git 2.39+; without it a symbolic name names no key) — the listing's `%(symref)` is the chain's resolved end, which would hide a local bridge such as `origin/HEAD -> refs/heads/bridge -> refs/remotes/origin/<old key>` (W3-07): with `refs/remotes/origin/HEAD` absent, git's ref-name expansion would read a local branch `refs/heads/refs/remotes/origin/HEAD` the worker created, and an `ORCA_BASE` carrying a revision suffix (`main~1`, `main@{1}`) is no ref name, so neither names a key.
3. On GitHub Actions (`GITHUB_ACTIONS=true`, W3-08) — where a fresh `actions/checkout` tree has neither ref above — `refs/remotes/origin/$GITHUB_BASE_REF` when `ORCA_BASE` is unset, then the pull request's **base commit** from the runner's own event payload (`$GITHUB_EVENT_PATH` → `pull_request.base.sha`): an object id, which nothing the PR does can move. The commit must be present in the clone (`fetch-depth: 0`, or fetch that one commit); absent, nothing is read and a signed record fails closed as half-configured. To name the key's commit yourself, set `ORCA_DISPATCH_PUBKEY=.orca/dispatch-pubkey@<base sha>`.
4. `.orca/dispatch-pubkey` in the target repository's working tree — **advisory lane only.** With `ORCA_PROVENANCE` set the gate refuses to read a key from the tree the graded worker writes: a PR could swap the pin for its own key and self-sign the record. The same rule binds `verify.py` itself (W3-03): on any lane claiming soundness — `--provenance ci|mcp|sdk|dispatch`, or the enforcement lane a signed dispatch record and a *pinned* pubkey open; the same predicate decides whether a worker-writable `git`, `gh` or `gitleaks` is fatal — `--dispatch-pubkey` and `--retention-pubkey` are read only as `path@<commit id>` or `path@<ref>` whose final target is remote-tracking and exists under exactly that name — a bare path (the working tree), a local name (`@main`, `@HEAD`, `@refs/heads/…`), a `refs/remotes/…` name that is a symbolic ref to a local branch, a `refs/remotes/…` name that does not exist (git would expand it to a local `refs/heads/refs/remotes/…` branch), a revision suffix (`~1`, `^`, `@{1}`), or 64 hex digits that are a branch name in a SHA-1 clone (a commit id must name that commit object) is refused (W3-07), and an absolute path is refused everywhere as evidence outside the clone (#267). The class is what the ref RESOLVES to, never its spelling: the ref is followed through any symbolic chain once, resolved to a commit once, and the key is read at that commit. What a remote-tracking ref guarantees is exactly this: it is what the clone's own fetch wrote — and nothing more. **A `refs/remotes/*` or bare-commit key pin is trustworthy only where the worker cannot write refs: the coordinator's own fetch, or a CI checkout.** On a worker's own machine `git update-ref refs/remotes/origin/main <its own commit>` succeeds like any ref write (the 2026-10-27 re-attack did exactly that), and a commit id names whatever commit the caller chose, so there the gate and `verify.py` would trust the worker's key — which is why that lane is advisory and says so in its NOTE. A dispatch record with a working-tree or local-ref key opens no enforcement lane: the documented in-session flows (the working-tree pin above, an env key) still run and the signature is still checked, but the run claims no soundness and its NOTE says ADVISORY. On every lane the verdict NOTE names where the key (and the record) was read, so a working-tree key is never mistaken for a pinned one. The dispatch record itself may be a repo-relative file: it is authenticated by the key's signature, so where it is read from cannot raise its trust.

**Operational setup when enabling signed dispatch and signed verifier transcripts:**
1. **Generate keypair (off-worker):** `python3 runtime/scripts/dispatch-sign.py gen-key --out <secret>` and commit `<secret>.pub` as `.orca/dispatch-pubkey` on the default branch.
2. **Sign per dispatch (coordinator):**
   ```bash
   python3 runtime/scripts/dispatch-sign.py sign --key <secret> \
     --manifest-id <unit-id> --contract-digest <sha256> --unit-class mutation --lighting lit \
     --base-sha <fork-point sha> \
     > .orca/dispatch-record.json
   ```
   `--base-sha` is optional, like the negative-control pins; signed, the gate refuses a manifest whose `base_sha` moved (the commit the executed control restores from is the coordinator's choice, not the worker's).
3. **Verify at gate and emit a signed verifier transcript:** `verify.py` validates the Ed25519 dispatch signature (via vendored RFC 8032 `runtime/scripts/ed25519.py`) and fails closed on any field substitution, replay across units, or missing signature (`verify-gate.sh` forwards `ORCA_DISPATCH_RECORD` and the discovered `.orca/dispatch-pubkey`; when invoking `verify.py` directly, pass `--dispatch-record` and `--dispatch-pubkey` explicitly). Once `.orca/dispatch-pubkey` is committed, `run_report.py` also requires a signed verifier transcript (`transcript=<path>` in the report's `RUN:` header) binding the manifest digest, exit code, and argument tuple:
   - **Without `--execute-nc`:** Pass `--dispatch-record .orca/dispatch-record.json --dispatch-pubkey .orca/dispatch-pubkey@refs/remotes/origin/<base> --transcript-out <signed.json> --transcript-key <secret>` directly to `verify.py`.
   - **With `--execute-nc` (recommended two-process flow):** Because `--execute-nc` executes repository tests under the current user ID, `verify.py` refuses `--transcript-key` alongside `--execute-nc` so the private seed is never loaded into the test-execution process. Instead, write an unsigned verdict first and sign it in a separate process (which re-hashes `toolchain.files` against its sibling scripts before signing). `toolchain.files` holds the hashes taken **before** the executed control ran; `verify.py` hashes the toolchain again afterwards, and a file that changed in between fails the run (exit 2, W3-11) — worker code rewrote the verifier mid-run:
     ```bash
     python3 -I runtime/scripts/verify.py --manifest "$ORCA_MANIFEST" \
       --contract-source "$ORCA_CONTRACT_SOURCE" --contract-digest "$ORCA_CONTRACT_DIGEST" \
       --repo "$GITHUB_REPOSITORY" --base "${ORCA_BASE:?set ORCA_BASE to the integration branch}" \
       --dispatch-record .orca/dispatch-record.json \
       --dispatch-pubkey ".orca/dispatch-pubkey@refs/remotes/origin/${ORCA_BASE}" \
       --execute-nc --nc-command "$ORCA_NC_COMMAND" --provenance ci \
       --transcript-out /tmp/verdict-unsigned.json

     python3 -I runtime/scripts/dispatch-sign.py sign-transcript --key <secret> \
       --transcript /tmp/verdict-unsigned.json --out docs/runs/<run>/verifier-transcript.json
     ```
