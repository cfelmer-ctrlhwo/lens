# V2 Suggestions Panel — Design Exploration

> **Purpose:** Document the 4 design directions explored for the Lens V2 "Suggestions" surface, and record which was picked + why.
> **Process:** Generated 2026-05-16 via `/design-shotgun` as part of the V2 smoke-test re-scoring. Files in this directory are HTML mockups using Lens's actual CSS tokens — opening any of them in a browser shows what the rendered surface would look like.
> **Connections:** `docs/v2-vision.md` (the strategic doc) · `src/App.css` (the source of the design tokens these mockups mirror).

---

## What you're looking at

Four variants explore WHERE the suggestion surface lives in Lens — the interaction model. Typography (monospace), palette (dark default), and component grammar (filter chips, event rows, status dots) are anchored to the existing app and identical across all variants. Only the suggestion-surface placement differs.

Open `comparison-board.html` in any browser to see all 4 side-by-side.

| File | Direction | Where suggestions live |
|---|---|---|
| `variant-A.html` | **AMBIENT INLINE** ← picked | Pattern cards interspersed in the timeline with a 3px blue left-border |
| `variant-B.html` | RIGHT DRAWER | 380px slide-out inspector with a stack of pattern cards |
| `variant-C.html` | PATTERNS TAB | New top-level destination with metric strip + featured pattern + compact list |
| `variant-D.html` | TOAST + INBOX | Bottom-right ambient toast on detection + accumulating "Suggestions" tray |

## Picked: Variant A — Ambient Inline

**Why:** lands the "Lens noticed X, want to automate?" magic moment while the user is already scanning their activity. No new navigation, no popup interruption, no separate destination. The pattern card feels like a system event — same row grammar as a regular session, just with a left-border accent and an inline action button. Maximum integration with the existing virtualized timeline, minimum new UI surface area.

**What was rejected (and why each could still come back later):**

- **B / Right Drawer** — felt too separated from observation. Suggestions become a thing you have to OPEN to see. Good for V2.1 when there are enough patterns that a "drawer of accumulating suggestions" becomes useful, but not the right introduction surface.
- **C / Patterns Tab** — too much real estate for an MVP. Builds a destination before we know users want to spend time there. Could become THE primary surface long-term (think GitHub Insights), but premature for V2 launch.
- **D / Toast + Inbox** — too easy to ignore. Toast notifications get dismissed by reflex; the inbox tray becomes a graveyard of unread suggestions. Reconsider when the suggestion volume is high enough to need an inbox, but ambient inline is the better first surface.

## Aesthetic anchors (don't drift)

All variants use Lens's existing `:root` tokens (see `../../src/App.css`):

```
--bg: #0d0d0d              dark default
--bg-elevated: #161616     pattern card background
--fg: #e5e5e5
--fg-muted: #a0a0a0
--border: #2a2a2a
--accent: #e5e5e5          monochrome (NOT a brand color)
--selected-border: #5ea5ff blue — used ONLY for selection / new-pattern accent
--success: #4ec27a
--warn: #e69138
--danger: #ff6464

--font-mono: ui-monospace, SFMono-Regular, Menlo, Monaco, "JetBrains Mono"
```

Pattern surfaces should use `--selected-border` for the accent (it's the existing "this is special" signal) and `--bg-elevated` for the card surface. No new colors, no gradients, no illustrations, no emojis. Sober builder tool aesthetic.

## How to open

```bash
# Comparison board (all 4 side-by-side)
open design/v2-suggestions-panel/comparison-board.html

# Individual variants
open design/v2-suggestions-panel/variant-A.html  # picked
open design/v2-suggestions-panel/variant-B.html
open design/v2-suggestions-panel/variant-C.html
open design/v2-suggestions-panel/variant-D.html
```

Static HTML, zero deps. Mockup data is real: drawn from the actual Lens DB on 2026-05-16, showing the detected `morning-briefing` reliability pattern (2 of last 9 runs partial, 4.7hr May 7, 20min May 6 vs typical 2-3min successes).
