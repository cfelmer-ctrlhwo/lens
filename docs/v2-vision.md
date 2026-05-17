# Lens V2 — Vision

> **Purpose:** Capture the V2 strategic thesis, the four-piece architecture, the smoke-test validation, and the picked UI direction. Single source of truth for "what Lens V2 is" so future sessions don't re-derive it.
> **Process:** Read by anyone planning Lens V2 build work, evaluating a Lens contribution, or trying to understand why Lens exists beyond observation. Drafted after the 2026-05-16 V2 smoke test ([handoff](https://github.com/cfelmer-ctrlhwo/lens/blob/main/CHANGELOG.md)). Not a spec — a North Star.
> **Connections:** `design/v2-suggestions-panel/` (the picked UI direction, variant A) · `docs/agent-activity-v1.md` (the schema V2 builds on) · `README.md` Related Projects (the dispatchers V2 stacks on top of) · `CHANGELOG.md`.

---

## TL;DR

**Lens V1 is observation: parses session logs from Claude Code, Codex, and other AI coding tools into a unified timeline.**

**Lens V2 adds the brain: detects recurring patterns in observed activity, then offers one-click execution via Composio's agent-orchestrator + local LLMs (Ollama Phi-3.5-mini for cheap pattern detection, Claude/Codex for actual work).**

Don't compete with Composio. Stack on top. Lens's unique value is the observation foundation that nobody else has — that data feeds the suggestion engine, the suggestion engine feeds workflows back to Composio, the resulting work shows up in observation again. Loop closes.

## The four-piece architecture

```
USER
  │
  ▼
LENS UI: workflow gallery + suggestions + one-click run
  "You launched Codex 5× to fix CI failures this week.
   Want to save this as a workflow?"
  │
  ▼
LENS BRAIN: pattern detection over agent-activity.v1 events
  + Ollama local LLM (Phi-3.5-mini) for suggestion synthesis
  │
  ▼
EXECUTION BACKENDS (use, don't build):
  - Composio agent-orchestrator for parallel sessions
  - parallel-code for solo-dev side-by-side
  - Tauri shell-out for direct single-agent runs
  │
  ▼
OBSERVATION FEEDBACK (V1, already shipped):
  agent-activity.v1 events flow back into Lens. Loop closes.
```

**Why this works:**
- You don't compete with Composio. You make their plumbing usable for solo devs.
- You don't build orchestration. They already did (3,288 tests).
- Lens's observation data is the moat. Schema-as-moat compounds.
- 3× time compression: 2-3 months instead of 6-9 to ship V2.

**Honest risks:**
- Composio could build the workflow layer themselves. Counter: enterprise-focused, no observation foundation, not their natural path.
- Install friction. Counter: bundle as single install script in V2.1.
- UX coherence. Counter: Tauri webview hides backend; users never see Composio's dashboard directly.

## Smoke test validation — 2026-05-16

Wizard-of-Oz prototype run for ~3 hours validated the loop end-to-end on real data:

1. **Observation** ✓ 97 ClaudeCode-workspace events sitting in Lens DB
2. **Pattern detection** ✓ Phi-3.5-mini ran on 10 events in 6.5s, correctly identified "morning-briefing scheduled task fires daily ~11am with occasional partial runs" + auto-generated a workflow prompt
3. **Orchestration** ✓ `ao spawn --agent claude-code --prompt "..."` launched `as-1` session in a git worktree on its own branch
4. **Execution** ✓ Agent produced 4 real artifacts (Python scheduler + HTTP trigger + CSV log + README) and committed with conventional commit message
5. **Re-observation** ✓ Lens picked up the AO-spawned session's JSONL on next backfill, event count 99 → 100, cost $0.244, status success

**The mechanical loop works.** The remaining V2 build is:
- Pattern detector module (Rust, native to Lens — replaces wizard-of-Oz)
- Suggestion UI surface (see picked direction below)
- AO integration (shell-out vs MCP server — open question)

## Picked UI direction — Variant A: Ambient Inline

After exploring 4 interaction-model variants ([design/v2-suggestions-panel/](../design/v2-suggestions-panel/)), the picked direction is **AMBIENT INLINE**: pattern cards interspersed in the timeline as pinned rows with a 3px blue left-border accent. Reads as a natural extension of observation — not a separate destination, not a popup, not a toast.

Rationale: low UI surface change, maximum integration with the existing virtualized timeline. The "magic moment" lands while the user is already scanning their activity, not when they navigate to a Patterns tab. The other three variants (right drawer, patterns tab, toast+inbox) are filed but not picked — see design dir for the full board.

## Open questions for V2 build phase

1. **Pattern detector architecture:** Run Phi-3.5 in-process via [ollama-rs](https://crates.io/crates/ollama-rs), or shell-out to local Ollama daemon? Performance tradeoff.
2. **Suggestion persistence:** When user dismisses a pattern, never show again, or re-surface after N more occurrences?
3. **Cost annotation:** When AO orchestrates Claude Code calling Codex, both LLM calls are real API charges. Lens already tags `codex.spawned_via_shell` on the Codex side; UI needs to surface "dual-charge" visually.
4. **AO integration depth:** Shell-out to `ao spawn` (current), MCP server (future), or first-class Composio platform integration (V2.1)? Each unlocks different capabilities.
5. **Activity titles:** Smarter row labels (skill used, scheduled-task name, branch, prompt summary) + user-named labels with learning loop. Separate but adjacent V2 feature.
6. **Pattern naming:** Users should be able to rename a detected pattern ("morning-briefing reliability" → "AM briefing watch"). Where does that label live?

## Files of record

- This doc: `docs/v2-vision.md`
- Picked UI mockup: `design/v2-suggestions-panel/variant-A.html`
- All variants + comparison board: `design/v2-suggestions-panel/`
- Smoke-test handoff (private, not in repo): `~/.gstack/projects/ClaudeCode/checkpoints/2026-05-16-saturday-handoff.md`
- Schema spec: `docs/agent-activity-v1.md`

## V2 build start condition

Don't start V2 build until:
1. V1 is tagged (v0.1.0+, currently in flight)
2. Codex adapter validated against real data (✓ done — 159 sessions ingested, originator tagging works)
3. A specific Lens user (Clay) has a recurring pattern of pain that V2 would obviously solve. The morning-briefing reliability case is one example. Need 2-3 more before V2 build is grounded.

Until then: more V1.x polish (hot-reload ✓ done, watch mode, activity titles, more adapters), more pattern data accumulating, more design exploration. The V2 wedge needs to be SO obvious that the build is just typing what's already in everyone's head.
