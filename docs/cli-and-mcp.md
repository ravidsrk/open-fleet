# Unified CLI, MCP Server & Mission Control UI

[Documentation Hub](README.md) · [Product Blueprint](product-blueprint.md) · [Install](install.md) · [Getting Started](getting-started.md)

The `open_fleet` package provides a single zero-dependency (Python 3.11+ stdlib) developer interface over the `open-fleet` catalog, verification kernel, progressive mission state machines, solo-developer review lane, reusable PR GitHub Action, and local SQLite runtime state.

---

## Install the CLI

The Python CLI is not published on PyPI: the `open-fleet` project there is unrelated, so do not run `pip install open-fleet`. Install from your clone of this repository (no third-party packages required):

```bash
# Editable install into your current Python environment:
pip install --no-build-isolation -e .

# Or build and install a standalone wheel into any venv:
python3 -m pip wheel --no-build-isolation --no-deps . -w /tmp/of-dist

# Or invoke directly from the repository root without installing:
python3 -m open_fleet --help
```

When invoking the installed `open-fleet` / `open-fleet-mcp` binaries from outside the repository clone, set `OPEN_FLEET_ROOT=/path/to/open-fleet` (or pass `--root`). The Python CLI never takes its catalog (and so the verifier scripts it runs) from the current directory: with neither set and no catalog beside the installed package, every command but `--version` and `--help` exits `2` with `no open-fleet catalog found`.

---

## 60-Second Quickstart

```bash
# 1. Check local readiness (Python, git, runtime, harnesses, hooks, pins)
open-fleet doctor

# 2. See the independent verifier catch a gamed manifest live (zero LLM spend)
open-fleet demo --include-first-run

# 3. Route any engineering goal to the right outcome mission + launch prompt
open-fleet route "harden our API against auth bypass and SQL injection"

# 4. Run a progressive <5K-token/phase mission state machine with enforced gates
open-fleet session benchmark
open-fleet session start ship-it "Add GET /healthz with tests" --base fleet/healthz

# 5. Run the honest solo-developer review lane or drop-in PR CI gate locally
open-fleet solo-review --base origin/main
open-fleet ci-check --base origin/main

# 6. Link skills, atomically merge completion hooks, and register MCP for your host
open-fleet setup --host claude --wire-hooks --wire-mcp --dry-run

# 7. Launch the interactive Mission Control web cockpit
open-fleet ui --port 8765
```

---

## Unified CLI Commands

| Command | Purpose |
|---|---|
| `open-fleet doctor [--runtime auto\|posix\|orca] [--json]` | Diagnoses prerequisites, detected coding-agent harnesses, active runtime (`auto` recommendation), symlink/plugin stacking, completion-gate hooks, and quarantine status. |
| `open-fleet setup --host <host> [--wire-hooks] [--wire-mcp] [--dry-run] [--uninstall]` | Safely links missions for `claude`, `codex`, `gemini`, `opencode`, `antigravity`, or `cursor`; atomically merges `Stop`/`TaskCompleted` hooks without touching existing user settings; detects stacked plugin installs. |
| `open-fleet missions list [--proof ...] [--category ...] [--json]` | Lists all outcome missions with proof tier, token activation budget, and category. |
| `open-fleet missions show <name> [--json]` | Prints the mission's six-point identity contract, required capabilities, composed playbooks, and copy-ready launch prompt. |
| `open-fleet route "<goal>" [--top 5] [--json]` | Scores your goal against mission metadata and catalog synonyms to recommend the best-matching mission and prompt. |
| `open-fleet session {start,list,packet,approve,advance,benchmark}` | Runs progressive MCP-backed mission state machines (<5,000 tokens per phase, ~96% average token reduction), enforcing receipts, human one-way gate approvals (rejecting agent/bot self-approval), and `chain_check.py` terminal validation. A session is bound to the workspace that started it: from any other workspace `list` leaves it out and `packet`, `approve` and `advance` refuse it, even where workspaces with no `.git` share the one store under `~/.open-fleet/sessions`; a session file that records no workspace is refused. |
| `open-fleet solo-review --base <ref> [--contract ...] [--manifest ...] [--lighting auto\|lit\|dark-eligible] [--nc-command ...]` | Honest solo-developer verified review lane: runs `diff_scope.py` + `floor_guard.py`, enforces the irreversibility stop-list (`AUTH`/`SECURITY`/`MIGRATIONS` remain strictly `lit`), emits a build-blind review packet for cross-model reviewers, and optionally invokes `verify.py` (never spoofing GitHub approvals). Both engines refuse an empty, option-shaped (`-`…) or control-character `--base` before any git call and read git with replace refs, grafts, external diff drivers and textconv off. |
| `open-fleet ci-check --base <ref> [--sarif-out PATH] [--auto-nc --test-cmd CMD] [--manifest ...] [--workflow-snippet]` | `--sarif-out`, `--auto-nc` and `--test-cmd` need an engine newer than 1.1.1 (not released yet: build from source). Runs the composite PR verification gate (`floor_guard.py` + `diff_scope.py` + optional manifest-free `--auto-nc` or manifest-bound `verify.py`, with optional SARIF 2.1.0 output, which is not written, and a stale file at that path is removed, when the floor guard could not run) locally or prints a drop-in GitHub Actions workflow using `.github/actions/open-fleet-verify`. |
| `open-fleet readiness [--check-cert] [--probes] [--json]` | Honest proof-graduation backlog (`doctrine-only` → bound `self-run`), locally actionable harness certification matrix, a certification check (`--check-cert`: the Python wrapper runs the live `certification.py check`; the native engine checks the record's structure, coverage, evidence paths and pin freshness only, prints `certification: structure OK … not re-verified`, and reports `"bindings_verified": false`, because it does not re-verify run-report binding, receipt quotes or in-repo witness ancestry), and 5 pre-launch safety probes (`first_run.py probes`). |
| `open-fleet status [--repo DIR] [--db PATH] [--json]` | Reads live SQLite `runtime.db` (`runs`, `tasks`, `dispatches`, `gates`, `merge_queue`), `.orca/events.jsonl`, `.orca/egress.jsonl`, and `docs/DECISIONS.md`. |
| `open-fleet certify [--provider NAME] [--json]` | Prints the honest certification matrix (`live-witnessed` vs `fixture-tested` vs `source-only` vs `unsupported`). |
| `open-fleet demo [--include-first-run] [--profile ro\|rw] [--json]` | Runs the negative-control head-to-head proof demo and optional standalone `posix` inert first-run witness. |
| `open-fleet preflight ...` / `open-fleet verify ...` / `open-fleet floor ...` | Native Rust verification gates (and Python pass-through wrappers, which forward every argument after the verb, no `--` needed; the installed `open-fleet` script and `python3 -m open_fleet` hand these and the other native verbs to the native engine when one is found, through `OPEN_FLEET_BIN` or a build beside the package, unless `OPEN_FLEET_ENGINE=python`); `floor --sarif` / `--sarif-out`, `verify --auto-nc --test-cmd` and `init --floor-only` need an engine newer than 1.1.1 (not released yet: build from source): `floor` supports `--sarif` / `--sarif-out PATH` (SARIF 2.1.0 for GitHub Code Scanning), `verify` supports manifest-free `--auto-nc --base <ref> --test-cmd <cmd>` (auto-reverts changed production files to merge-base and rejects tautological tests; when there is nothing to revert, an empty diff, only docs, or only newly added files, it runs no control: it exits 0 but prints `SKIPPED (<reason>): no control was executed`, and `ci-check` reports verify status `skipped`, so a tautological test in a PR that only adds files is not caught; a `.txt` dependency or build manifest such as `requirements.txt` or `CMakeLists.txt` counts as production, not docs; `--base` is resolved by exact name only: a full commit id, a full `refs/...` name, else `refs/remotes/origin/<name>` and then the local `refs/heads/<name>`, so a tag or branch named `origin/main` cannot stand in for the remote branch), and `init --floor-only` wires only Claude `Stop`/`TaskCompleted` completion checks with zero skills installed. |
| `open-fleet mcp [--repo DIR] [--print-config <host>]` | Starts the standards-compliant MCP JSON-RPC 2.0 stdio server, or prints the exact MCP registration config for your host. |
| `open-fleet ui [--host 127.0.0.1] [--port 8765] [--repo DIR]` | Starts **open-fleet Mission Control**, a local web page that takes a goal to the right mission, tracks sessions and what waits on you, reviews your branch, and shows the evidence. |

---

## Reusable GitHub Action (`.github/actions/open-fleet-verify`)

Add `open-fleet`'s quality-floor guard, scope-gated risk lens detection, and optional SHA-bound `verify.py` gate to any pull request workflow (generate the snippet with `open-fleet ci-check --workflow-snippet`):

```yaml
- name: Run open-fleet PR verification gate
  uses: ./.github/actions/open-fleet-verify
  with:
    base-ref: origin/${{ github.base_ref }}
    run-floor-guard: "true"
    run-diff-scope: "true"
    sarif-file: open-fleet-floor.sarif
    auto-nc: "true"
    test-cmd: "pytest -q"
```

`sarif-file`, `auto-nc` and `test-cmd` need an engine newer than 1.1.1, the only release so far (build the engine from source and point `OPEN_FLEET_BIN` at it): the action asks the engine in use (`ci-check --help`) first, and when it lacks one of them it fails the step (exit 2) naming the input instead of passing a flag the engine rejects.

When the static Rust binary is not preinstalled, the action auto-downloads the SHA-256-verified release binary (`auto-download: "true"`, pinned via `engine-version`) and falls back to `open_fleet/ci_action.py` when `OPEN_FLEET_ENGINE=python` (or when no native binary is available). `auto-nc`, `test-cmd` and `sarif-file` need the native engine: when any of them is set, the fallback prints an `::error::` line naming the input(s) and exits 2 instead of grading a change it did not check. Boolean inputs read `true/false`, `1/0`, `yes/no` or `on/off` (trimmed, any case) on both paths; any other value fails the step (exit 2) naming the input. `engine-version` must be, as a whole, a release version (three dot-separated numbers, optionally one `-tag` or `.tag`); any other value fails the step (exit 2) before any download, and is not echoed. All inputs are forwarded strictly through `env:` (no shell interpolation of `${{ inputs.* }}` inside `run:`), and the action emits `$GITHUB_OUTPUT` keys (`overall-ok`, `floor-guard-status`, `diff-scope-status`, `verify-status`, `triggered-lenses`) plus a Markdown table in `$GITHUB_STEP_SUMMARY`.

---

## MCP Server (`open-fleet mcp`)

`open-fleet mcp` implements JSON-RPC 2.0 over `stdio` (supporting both newline-delimited JSON and `Content-Length` framing) with zero external dependencies. Print the ready-to-paste config for your agent host:

```bash
open-fleet mcp --print-config claude
open-fleet mcp --print-config codex
open-fleet mcp --print-config gemini
open-fleet mcp --print-config opencode
open-fleet mcp --print-config antigravity
open-fleet mcp --print-config cursor
```

### Exposed MCP Primitives

The two servers do not expose the same set. The native engine's `open-fleet mcp` serves 25 tools and 7 resources; the Python server (`python -m open_fleet.mcp_server`) serves 19 tools and 10 resources.

- **Tools in both servers (19):**
  - *Core & Verification:* `fleet_doctor`, `fleet_route_mission`, `fleet_list_missions`, `fleet_get_mission`, `fleet_preflight`, `fleet_verify_manifest`, `fleet_floor_check`, `fleet_diff_scope`, `fleet_status`, `fleet_certification`, `fleet_decisions`, `fleet_run_demo`.
  - *Progressive State Machines (<5K tok/phase):* `fleet_session_start`, `fleet_session_packet`, `fleet_session_approve_gate`, `fleet_session_advance`, `fleet_session_list`.
  - *Solo Review & Readiness:* `fleet_solo_review`, `fleet_readiness`.
- **Tools in the native server only (6):** `fleet_chain_check`, `fleet_egress_verify`, `fleet_events_report`, `fleet_proof_status`, `fleet_quarantine_check`, `fleet_run_report_check`.
- **Resources in both servers (7):** `open-fleet://catalog/overview`, `open-fleet://catalog/missions`, `open-fleet://runtime/capabilities`, `open-fleet://runtime/certification`, `open-fleet://runtime/pins`, `open-fleet://runtime/quarantine`, `open-fleet://governance/decisions` (plus `open-fleet://catalog/mission/<name>`).
- **Resources in the Python server only (3):** `open-fleet://state/status`, `open-fleet://sessions/list`, `open-fleet://readiness/report`.
- **Prompts:** `mission/<name>` for every catalog mission with a structured `goal` argument.

### MCP security boundary

Both servers (`open-fleet mcp` and the Python `python -m open_fleet.mcp_server` that `open-fleet setup --wire-mcp` registers from a checkout) apply the same boundary for an agent that only has MCP: every path argument (`repo`, `sessions_dir`, `db_path`, `contract_path`, `contract_source`, `manifest`, and the native server's other file arguments) must resolve inside the server's workspace root (`..`, outside paths and escaping symlinks are refused), a `root` override that is not the trusted catalog root is refused, `fleet_session_approve_gate` is refused unless the operator sets `OPEN_FLEET_MCP_ALLOW_HUMAN_GATE=1`, and `nc_command` execution is refused unless the operator sets `OPEN_FLEET_MCP_ALLOW_EXECUTE_NC=1`. The CLI `open-fleet session approve` stays open to any local process with a shell, by design (`CLI-CONTRACT.md`): the MCP refusal is the boundary for MCP-only agents, not for a shell.

---

## Mission Control UI (`open-fleet ui`)

Start locally with `open-fleet ui --port 8765` (binds to `127.0.0.1` by default for safety; pass `--host 0.0.0.0` only on trusted/proxied preview environments). Both the Python and the native server refuse a request whose `Host` is not a loopback name or the bound host on the bound port (403), and a `POST` without `Content-Type: application/json` (415), with a foreign `Origin` or a cross-site `Sec-Fetch-Site` (403), or without the per-process `X-Open-Fleet-Token` the served page carries in its `open-fleet-csrf` meta tag (403).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/mission-control-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="assets/mission-control-light.png">
  <img src="assets/mission-control-light.png" alt="Mission Control over a sample repo. The top asks what you want done. Below it, the decisions waiting on you, each with one button, then the sessions under way, each drawn as a route with its gates.">
</picture>

It has five sections:

1. **Launch** (`#/`): say what you want done. It names the mission that fits, checks that this machine can run it, and gives you the prompt for your agent or starts a tracked session. The same page lists what is waiting on you, what is under way, and every mission in the catalog.
2. **Sessions** (`#/sessions`): the progressive `<5K`-token sessions and where each one stands, then the tasks, workers and merge queue from the runtime database. A session's own page is where you approve its scope, record a phase, hand it to an agent, and close it in a named end state.
3. **Review** (`#/review`): compares the branch you have checked out with the one it will merge into. It says what the change touches, whether it weakens a check (`floor_guard`), and who has to look at it, and it writes the build-blind packet for that reviewer. The GitHub workflow that runs the same checks on every pull request is there too.
4. **Evidence** (`#/evidence`): the retained runs and whether each one still binds, the decisions log, what every mission has proven and what it needs next, and four self-tests: the negative control, the first run, the pre-launch safety probes, and the certification record.
5. **Setup** (`#/setup`): the machine check with a fix for each problem, the command and settings that connect your agent, how well each runtime is tested, and the MCP tools of the server you run.

Every view has its own address after the `#`, so you can link to a goal, a mission, a session or a list, and Back returns to where you were. The page follows your system's light or dark setting until you choose one. It is one self-contained file, `open_fleet/ui_assets/index.html`, which both servers send unchanged apart from the token, and it loads nothing from the network.

---

## Implementation Anchors

Every core product subsystem in `open_fleet` is bound below to its live Python `file:symbol` implementation anchor and AST-verified by `python3 -I scripts/extract_product_surface.py --check` (renaming any anchored symbol turns the claim check RED):

| Subsystem | Live `file:symbol` Anchors |
|---|---|
| Unified CLI & dispatch | `open_fleet/cli.py:build_parser`, `open_fleet/cli.py:main` |
| Catalog & goal routing | `open_fleet/catalog.py:catalog_overview`, `open_fleet/catalog.py:route_intent` |
| Local SQLite state & telemetry | `open_fleet/state.py:read_workspace_status`, `open_fleet/state.py:read_runtime_state` |
| Zero-dep MCP JSON-RPC 2.0 server | `open_fleet/mcp_server.py:OpenFleetMCPServer`, `open_fleet/mcp_server.py:serve_stdio` |
| Progressive `<5K`-token mission sessions | `open_fleet/sessions.py:start_session`, `open_fleet/sessions.py:approve_gate`, `open_fleet/sessions.py:advance_session`, `open_fleet/sessions.py:benchmark_progressive_savings` |
| Honest solo-developer review lane | `open_fleet/solo_review.py:run_solo_review` |
| Reusable PR GitHub Action runner | `open_fleet/ci_action.py:run_ci_verify` |
| Proof-graduation readiness workbench | `open_fleet/readiness.py:readiness_report` |
| Environment doctor & atomic host setup | `open_fleet/setup.py:doctor`, `open_fleet/setup.py:setup_host` |
| Mission Control HTTP UI server | `open_fleet/ui_server.py:MissionControlApp` |
