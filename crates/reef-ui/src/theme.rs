//! Design tokens. The look is a nautical survey chart: cool sea-glass paper, harbour-ink type, depth as risk.
//! Severity is never colour alone: every mark is paired with a text label.
pub const GLOBAL_CSS: &str = r#"
:root {
  --paper: #E6EEEC;
  --panel: #F4F8F7;
  --ink: #0A2533;
  --ink-soft: #46626E;
  --line: #BFD0CD;
  --shallow: #1D7F86;
  --sev-low: #2A7F5F;
  --sev-med: #A66F00;
  --sev-high: #B01E4B;
  --focus: #0B5FA5;
  --radius: 6px;
  --serif: "Iowan Old Style", "Palatino Linotype", Palatino, "Book Antiqua", Georgia, serif;
  --sans: system-ui, -apple-system, "Segoe UI", Roboto, "Helvetica Neue", sans-serif;
}
@media (prefers-color-scheme: dark) {
  :root {
    --paper: #06212E;
    --panel: #0B2E3F;
    --ink: #E2EEEC;
    --ink-soft: #9CB7BF;
    --line: #1B4557;
    --shallow: #53BCC2;
    --sev-low: #5CCB9F;
    --sev-med: #F0B93A;
    --sev-high: #FF7092;
    --focus: #8CCBFF;
  }
}
* { box-sizing: border-box; }
html, body { margin: 0; background: var(--paper); color: var(--ink); font: 15px/1.5 var(--sans); }
h1, h2, h3 { font-family: var(--serif); font-weight: 600; letter-spacing: 0.005em; margin: 0 0 0.4em; }
h1 { font-size: 1.7rem; }
h2 { font-size: 1.25rem; }
h3 { font-size: 1.05rem; }
p { margin: 0 0 0.8em; max-width: 68ch; }
a { color: var(--shallow); }
table { border-collapse: collapse; width: 100%; font-variant-numeric: tabular-nums; }
th { text-align: left; font-weight: 600; color: var(--ink-soft); font-size: 0.85rem; padding: 6px 10px 6px 0; border-bottom: 1px solid var(--line); }
td { padding: 6px 10px 6px 0; border-bottom: 1px solid var(--line); vertical-align: top; }
button, input, select, textarea { font: inherit; color: inherit; }
input, select, textarea { background: var(--panel); border: 1px solid var(--line); border-radius: var(--radius); padding: 7px 9px; width: 100%; }
textarea { min-height: 7em; resize: vertical; }
button { cursor: pointer; border-radius: var(--radius); border: 1px solid var(--ink); background: var(--ink); color: var(--paper); padding: 7px 14px; font-weight: 600; }
button.quiet { background: transparent; color: var(--ink); border-color: var(--line); }
button.danger { background: var(--sev-high); border-color: var(--sev-high); color: #fff; }
button:disabled { opacity: 0.45; cursor: not-allowed; }
:focus-visible { outline: 3px solid var(--focus); outline-offset: 2px; }
.sev-low { --sev: var(--sev-low); }
.sev-medium { --sev: var(--sev-med); }
.sev-high { --sev: var(--sev-high); }
.muted { color: var(--ink-soft); }
.num { font-variant-numeric: tabular-nums; }
.row { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; }
.stack > * + * { margin-top: 12px; }
@media (prefers-reduced-motion: reduce) { * { animation: none !important; transition: none !important; } }
"#;
