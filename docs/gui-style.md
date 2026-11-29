# GUI style rules (#168)

The GUI is plain, dependency-free HTML/CSS/TS (`src/gui/`). Keep it that way.
These rules keep every view consistent; PRs touching `src/gui/` should
follow them (owner reviews the result before merge).

## Layout

- Shell: top bar + sidebar (nav, project picker, status filter) + content
  column (`max-width: 60rem`, centered). Cards are `var(--card)` on
  `var(--bg)` with a `var(--border)` 1px border and 6px radius.
- One toolbar per list view: search grows, the primary action sits at the
  right end (`.list-toolbar`).

## Controls

- **Buttons** share `.btn` (padding, radius, border). Variants:
  - `.btn-primary` — accent background, white text: the main action of a
    view/form (Create issue, Create release, Save settings, Save token,
    Create project).
  - `.btn` — secondary/default (Cancel-adjacent actions, toggles).
  - `.btn-ghost` — quiet (sidebar "+ New project", Clear).
  - `.btn-approve` / `.btn-reject` — proposal decisions only (green/red).
  - `.btn-danger` — destructive.
  - `:disabled` dims (opacity 0.5, no pointer).
- **Text controls** (`input[type=text|password|search|number]`, `select`,
  `textarea`) share one look: card background, border, 6px radius, same
  padding; `:focus` gets a 2px accent outline. Every interactive element
  (links, buttons, summaries, controls) shows a visible `:focus-visible`
  ring — keyboard navigation must be obvious.
- **Forms**: label above control (wrapped `<label>`), controls full width,
  validation errors inline in `.edit-result` (aria-live) right under the
  form, plus the human-readable message.

## States

- Empty: `.placeholder` — dashed-border card, muted text.
- Loading: `.loading` — centered muted text.
- Error: `.error` — banner (light red bg, red border, left-aligned); used
  for full-view failures and inline failures alike.
- Status/last-touch badges: pill with `currentColor` border; review badge
  uses the amber `--badge-review*` pair.

## Design tokens + theming (#269)

`src/gui/style.css` starts with the token blocks — the only place raw hex
values may appear:

- **Palette**: `--bg`, `--bg-subtle`, `--card`, `--text`, `--muted`,
  `--border`, `--border-strong`, `--accent`, `--accent-hover`,
  `--accent-contrast`, `--accent-bg`, `--accent-alt(+ -bg)`.
- **Semantic**: `--success(+ -bg)`, `--warn(+ -bg)`, `--danger(+ -bg,
  -border)`, plus the `--status-*` workflow colors (#211).
- **Scales**: `--space-1..5`, `--radius-sm/radius/radius-lg/pill`,
  `--shadow-card/pop`, `--text-xs/sm/md/lg/xl` (12/14/16/20/24), one
  `--focus-ring`.

Components consume tokens only — no raw hex outside the `:root` blocks.
**Dark theme** is a pure token override under
`@media (prefers-color-scheme: dark)` (zero JS); keep both palettes
readable (accent flips light, `--accent-contrast` flips with it).
Polish rules: type scale on headings, `font-variant-numeric: tabular-nums`
on ids/timestamps, cards get `--shadow-card`, list rows hover-wash,
status pills get a tinted bg + dot (`::before`), badges tint per kind,
tabs are an underline indicator and stick on the detail view, empty
states are centered dashed cards, proposal diffs tint current (muted) vs
proposed (success), body cards cap at `min(70ch, 100%)`. The #239 mobile
media queries keep working unchanged — tokens adapt automatically.

## Out of scope

No frameworks, no behavior changes, no new features (the Dioxus rewrite
is the separate #188 trial) — CSS + small markup only. Dark mode landed
via #269 as a token override; anything beyond tokens is out of scope.
