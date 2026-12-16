# Way-Ahead Product Strategy Research — 2026-12-16

> **Dated snapshot (2026-12-16).** Read against `origin/main` (`6a2cff27d1`, catalog `v1.1.0`,
> `ENGINE_VERSION` `1.1.1`). This is a primary-source strategic audit and forward plan, not a
> mission proof-tier promotion or new benchmark score.

## 1. Executive Thesis

`open-fleet` holds three genuinely differentiated verification assets trapped inside an
over-broad orchestration shell:

1. **Off-worker SHA-bound verification (`crates/of-verify`, `runtime/scripts/verify.py`)** with
   frozen acceptance denominators, content-tree-aware `reviewed_sha == head_sha`, hardened git
   custody, and executed throwaway-worktree **negative controls** (proving a fix's test turns
   `RED` on revert/mutation and stays `GREEN` before and after on clean `head_sha`).
2. **VF-Bench (`bench/vf-bench/`)**, a verifier-soundness benchmark measuring **false-done rate**
   (`0/53` public traps, `0/19` valid controls; `0/66` and `0/23` on independently held-out v1).
3. **Deterministic quality-floor guard (`crates/of-floor`, `runtime/scripts/floor_guard.py`)**
   that catches coding agents deleting tests, stripping assertions, inserting inline linter or
   type-checker suppressions, or lowering coverage/lint thresholds, with base-ref waivers.

Yet as of 2026-12-16, the repository spans **~327k LOC** (~47:1 scaffolding to the 6,955-LOC
Markdown catalog) — including **61,007 LOC in `crates/of-hook/` (55.6% of the Rust workspace)**
spent on 43 rounds of userspace Bash-emulation hardening — while sitting at **3 GitHub stars,
0 forks, 0 external-user runs**, with broken front-door installers (`install-engine.sh` 404 on
unreleased `engine-v1.1.1`, `@open-fleet/cli` 404 on npm, `open-fleet` squatted on PyPI by an
unrelated project).

**Strategic call (Option C — Wedge-First Product Inversion):** Stop leading with *"22-mission
multi-runtime fleet orchestrator + Bash PreToolUse emulator"*, which competes directly against
platform-native primitives (Claude Code Agent Teams, OpenAI Codex CLI/Cloud, Cursor Background
Agents & Automations, GitHub Copilot Coding Agent) and 84k–348k-star incumbents
(`mattpocock/skills`, `obra/superpowers`, `stablyai/orca`, `garrytan/gstack`, `OpenHands`).
Lead instead with **the deterministic anti-reward-hacking & verification gate for AI-authored
code** — a zero-config GitHub Action + single static Rust binary (`open-fleet floor`,
`open-fleet init --floor-only`, manifest-free `open-fleet verify --auto-nc`) backed by
**VF-Bench** and standard **SLSA / in-toto / Sigstore** attestations, while keeping the top 4
progressive-MCP missions (`review-it`, `ship-it`, `clean-sweep`, `harden-it`) as the power-user
expansion layer.

## 2. Empirical Baseline (2026-12-16)

| Dimension | Verified State |
|---|---|
| Codebase footprint | 327,026 LOC total: 6,955 Markdown catalog · 109,726 Rust (`of-hook` 61,007) · 97,710 Python/shell · 114,558 tests |
| Mission proof tiers | 2 `external-run` (`review-it`, `ship-it`), 6 `self-run`, 14 `doctrine-only` (63.6%); all 8 maintainer-run |
| Runtime certification | 5 / 209 cells (`2.4%`) `live-witnessed` (all Claude Code on `orca`/`posix`); 12 external adapters `fixture-tested` only |
| Ecosystem scale (GitHub API) | `mattpocock/skills` 348k★ · `obra/superpowers` 338k★ · `stablyai/orca` 186k★ · `garrytan/gstack` 144k★ · `addyosmani/agent-skills` 125k★ · `OpenHands` 95k★ · `ruvnet/ruflo` 84k★ · `ravidsrk/open-fleet` 3★ |
| Distribution gaps | `engine-v1.1.1` untagged (`install-engine.sh` 404); `@open-fleet/cli` 404 on npm (`NPM_TOKEN` unset); PyPI `open-fleet` owned by `huangshiyu13/Fleet`; `#235` plugin directories unsubmitted |

## 3. Structural Cuts Adopted

1. **Freeze `of-hook` Bash-emulation hardening** after `v1.1.1` (recorded in
   [`docs/DECISIONS.md`](../DECISIONS.md)): userspace shell parsing is explicitly best-effort
   advisory; real execution isolation delegates to OS/kernel/VM sandboxes (Seatbelt,
   Bubblewrap/Landlock, container/microVM).
2. **Tier the catalog honestly:** foreground Verification Gates + VF-Bench + Core 4
   progressive-MCP missions (`review-it`, `ship-it`, `clean-sweep`, `harden-it`); label the 14
   `doctrine-only` missions and 12 uncertified external adapters as experimental/community-certifiable.
3. **Prepare the signed human one-way gate for D9 cutover** ([`docs/ENGINE.md`](../ENGINE.md)):
   migrate `CONSTRAINTS.md` D9 coverage to Rust (`cargo-llvm-cov`) and retire duplicated Python
   runtime mirrors once authorized.
4. **Standardize binary-first distribution** (GitHub Releases + `install-engine.sh`, Homebrew
   tap, npm once `NPM_TOKEN` is provisioned, dedicated GitHub Action); drop PyPI publishing under
   the squatted `open-fleet` name.

## 4. Phased Way-Ahead Plan

- **Horizon 0 (Days 1–7):** Merge CI speedup PR (#807), publish `engine-v1.1.1` release (fixing
  `install-engine.sh` 404), invert `README.md` positioning, freeze `of-hook` bash emulation, and
  sync `docs/ENGINE.md` drift.
- **Horizon 1 (Days 8–30):** Add SARIF 2.1.0 output to `open-fleet floor`, add zero-clutter
  `open-fleet init --floor-only` hook wiring, upgrade `.github/actions/open-fleet-verify` to
  auto-download the SHA-256-verified static Rust binary with SARIF + PR summaries, and execute
  public launch + marketplace submissions (`#235`).
- **Horizon 2 (Days 31–90):** Ship manifest-free `open-fleet verify --auto-nc` (auto-diff
  production vs test paths and execute hardened throwaway-worktree revert controls on any PR),
  publish VF-Bench v1.0 public benchmark report, retire the Python mirror under signed D9
  cutover, and re-run ablation `#762` for progressive MCP missions.
- **Horizon 3 (Days 91–180+):** Emit standard `in-toto` v1 / SLSA / DSSE attestations
  (`open-fleet attest`) integrable with `actions/attest` + Sigstore keyless OIDC for EU AI Act
  Art. 50(2) (active 2026) and Art. 12/26 (Dec 2027), plus thin kernel-sandbox wrappers.
