# Changelog

All notable changes to Lens. Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Under v1.0.0, 0.x.y versions may include breaking changes between minor bumps.

## [Unreleased]

(empty — next changes land here)

## [0.1.0] — 2026-05-17

**First public release.** Pulls together the V1 build-complete milestone (originally tracked as `[0.1.0-alpha]` on 2026-05-14) plus the V1.x adapter expansion + hot-reload work shipped on Saturday 2026-05-17. Validated end-to-end on 433 real events (274 Claude Code + 159 Codex). This is the artifact the Homebrew formula activates against.

### Added

#### Adapters & ingestion (V1.x)
- **Codex CLI adapter wired into the ingestion pipeline.** Lens now backfills `~/.codex/sessions/**/*.jsonl` in addition to `~/.claude/projects/`. Added `defaults_for_claude_code_and_codex()` constructor in `PipelineConfig`.
- **Path-based adapter dispatch** via a new `handles_path()` method on the `Adapter` trait (default impl returns `true` for backward compat). ClaudeCodeAdapter claims `/.claude/projects/`, CodexAdapter claims `/.codex/sessions/`. Replaces `adapters.first()` hardcoding so multiple adapters can share one pipeline without parse-noise.
- **Codex session provenance extraction.** Adapter pulls `originator`, `source`, and `cli_version` from the `session_meta` entry and exposes them as `codex.originator` / `codex.source` / `codex.cli_version` on the event's `extra` field. `originator: codex_exec` (subprocess invocations, typically by Claude Code) is also flagged via `codex.spawned_via_shell: true` so the UI can later annotate "via claude-code" and surface dual-charge cost accounting (parent + subprocess each cost real API tokens).
- **Modern Codex token format support.** The current Codex CLI (>= ~0.110) reports token counts in `payload.type=="token_count"` → `payload.info.total_token_usage.{input_tokens, output_tokens}` (cumulative — last value wins, do NOT sum). Adapter now tries this format first, falls back to legacy per-message `payload.usage` for older Codex sessions.

#### Configuration
- **YAML hot-reload** via `notify-rs` watcher on the app data dir. Edit `projects.yaml` or `pricing.yaml` — Lens re-loads within 200ms (debounced), no restart needed. Both adapters share `Arc<RwLock<>>`-wrapped instances; `parse()` snapshots via `clone()` so the watcher's brief write lock never blocks in-flight file ingestion. Bad YAML edits are non-fatal: parse errors keep the previous value in memory + log a WARN.
- **OpenAI pricing entries** for `gpt-5`, `gpt-5-codex`, `gpt-5.1-codex`, `gpt-4o`, `gpt-4.1`, `o3`, `o4-mini`. Unlocks real cost computation across 159 Codex sessions that previously showed `$0.00`.

#### V2 vision
- **`docs/v2-vision.md`** — strategic doc capturing the V2 thesis (Lens as observation + suggestion brain on top of Composio agent-orchestrator + Ollama), the smoke-test validation summary, and the picked UI direction. Read this first when planning V2 build work.
- **`design/v2-suggestions-panel/`** — design exploration record. Four HTML variants (ambient inline, right drawer, patterns tab, toast + inbox) using Lens's actual CSS tokens + real morning-briefing pattern data. Picked: variant A (ambient inline). All variants + comparison board preserved for future reference.

#### Inherited from 0.1.0-alpha milestone (also in this release)
- **Codex CLI adapter** (Lane A parallel build, commit `dec7740`) — first second-tool support. JSONL and JSON file format handling, dedup by payload ID, status detection.
- **GitHub Actions CI** (Lane B, commit `9452191`) — macOS-14 build, cargo test, frontend type-check on push + PR. SHA-pinned actions.
- **Homebrew tap formula** at `Formula/lens.rb` — placeholder Ruby formula, activates on this first GitHub Release.
- **Auto-refresh on backfill complete** — Tauri backend emits `lens:backfill-complete`, React frontend listens + refetches without waiting for 2s poll.
- **User-editable config bootstrap** — `projects.yaml` and `pricing.yaml` written to `~/Library/Application Support/com.cfelmer.lens/` on first launch.
- **Strict Tauri CSP** — `default-src 'self'; ...`. Closes the only /cso hardening recommendation.

### Changed
- Repository at `github.com/cfelmer-ctrlhwo/lens`. Homebrew install (post-release): `brew install cfelmer-ctrlhwo/lens/lens`.
- `notify` promoted from `[dev-dependencies]` to `[dependencies]` (was dev-only for V1; production-needed for V1.x hot-reload).

### Build context
- 18 commits on `main` since 0.1.0-alpha.
- 129 unit + integration tests passing (up from 122 in alpha). +7 new dispatch + originator + token-format + V2 lock-in tests.
- 0 cargo warnings.
- Live validation: 433 events ingested (274 Claude Code + 159 Codex), `codex.originator` distribution: 151× `codex_exec` (94% — shell-spawned, almost certainly Claude Code), 7× `Codex Desktop`, 1× `codex_vscode`.

## [0.1.0-alpha] — 2026-05-14 (V1 build-complete milestone)

First runnable release of Lens. Not yet shipped to users; this is the internal "V1 build complete" milestone. The app launches, ingests real Claude Code session logs from `~/.claude/projects/**/*.jsonl`, and renders them in a virtualized timeline. Smoke-tested against 97 of Clay's real session files.

### Added

#### Architecture
- **`agent-activity.v1` schema** (DRAFT 0.1.1, OpenTelemetry GenAI-aligned) — published as `docs/agent-activity-v1.md`. 5 event types, ~25 fields, full producer + consumer contracts, parser failure taxonomy. The wire-format moat per the project thesis.
- **Tauri 2 + Rust + React + TypeScript** desktop app. macOS-native, ~10 MB binary, no cloud account required.
- **SQLite + FTS5** local store at `~/Library/Application Support/com.cfelmer.lens/lens.db`. WAL mode, single-writer task pattern, hybrid storage (hot columns + raw_event JSON blob).

#### Adapters
- **Claude Code adapter** — parses `~/.claude/projects/**/*.jsonl`. Handles 5 entry types (user, assistant, attachment, queue-operation, last-prompt). Aggregates tokens, tool counts, files modified, git ops. Tolerates control-char contamination via strip-and-retry. Dedupe by `message.id` and `tool_use.id` (prevents 20-40% overcounting).
- **ProjectResolver** — `projects.yaml`-driven cwd → project name mapping. First-prefix-match wins. Path-boundary-safe (no `/foo` matching `/foobar`).
- **PricingTable** — `pricing.yaml`-driven token cost lookup. Exact match takes precedence over wildcard. Last-updated staleness warning.

#### Storage
- **R1A UPSERT-on-content-change** — re-parsing the same source file produces the same event_id (deterministic ULID); content_hash dedup avoids no-op writes. `ingest_seq` autoincrement is preserved across UPSERTs for stable cursor pagination.
- **Cursor-paginated timeline reads** — page size 200, max 500. Filters by project / tool / status. AND-combined.
- **Separate `ingestion_issues` table** per R2B — parser errors live in their own table so timeline queries stay clean and FTS5 indexes stay unpolluted.
- **Schema migrations** — `_meta` table tracks schema version; init refuses to open if schema is too new (downgrade protection).

#### Ingestion
- **Backfill mode** — walks `~/.claude/projects/**/*.jsonl`, skips files in `subagents/` and modified within last hour, parses via adapter, UPSERTs into storage. Runs on app launch in background thread; emits `lens:backfill-complete` event when done.
- **`notify`-based watch mode** — declared in API but returns `NotImplemented` in V1; lands in V1.x.

#### UI
- **Virtualized timeline** via `@tanstack/react-virtual` — handles 100k events smoothly at 60fps.
- **Filter chips** — project, tool, status (single-select; multi-select needs backend widening planned for V1.x).
- **Event detail panel** — slide-in from right, full pretty-printed JSON, 160ms CSS animation.
- **Empty state**, **error banner** (dismissible, IPC-aware), **dev panel** (Insert demo event button gated by `import.meta.env.DEV`).
- **Monospace builder aesthetic** with token-driven dark mode (`prefers-color-scheme: dark` flips CSS variables).

#### Distribution
- **MIT license**, LICENSE file at repo root.
- **README** with V1 scope, V1.1 deferral note (causal stitching), related-projects positioning, schema spec link.

### Build context

- 16 commits, ~4,400 lines of Rust, ~1,800 lines of React/TS.
- 111 unit + integration tests passing.
- 0 compiler warnings.
- /cso security audit (daily mode, 8/10 confidence gate): **zero findings**. Four informational items below the bar (CSP=null since fixed, hardcoded test-fixture path, no CI yet, no cargo-audit installed).
- Real-data smoke test (`cargo run --example smoke_real_data 25`): **PASS** — 24/25 OK, 1/25 Recoverable (cost warning), 0/25 Fatal across 25 real Claude Code session files.

### Not in V1 (deferred to V1.1+)

- **Causal stitching** — the morning-replay killer feature. Day 1 spike found Codex per-session usable cwd at 31.1% (below the 85% R3A threshold), so stitching ships as V1.1 work via LLM-based methods (Phi-3.5-mini or Qwen2.5-Coder-3B running locally).
- **Codex CLI adapter** — in flight as Lane A of this session's parallel build.
- **Hot-reload of projects.yaml + pricing.yaml** — currently requires restart.
- **Filesystem watch mode** — currently backfill-on-launch only.
- **Code signing + Apple Developer ID notarization** — Homebrew handles Gatekeeper quarantine for tap installs; direct binary downloads will need notarization.
- **Multi-machine sync** — V2 paid feature.
- **MCP server emitting agent-activity.v1 natively** — V1.1 leverage move.

### Schema policy

`agent-activity.v1` is in **DRAFT** status. Schema version `0.x.y`: additive changes allowed without consumer breakage; breaking changes bump the minor version. The wire format promotes to STABLE `1.0.0` once ≥2 independent adapters have operated against it for one continuous week without rewrite.

[Unreleased]: https://github.com/cfelmer-ctrlhwo/lens/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/cfelmer-ctrlhwo/lens/releases/tag/v0.1.0
[0.1.0-alpha]: https://github.com/cfelmer-ctrlhwo/lens/compare/3eb96a1...v0.1.0
