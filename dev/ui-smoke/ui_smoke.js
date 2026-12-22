// Loads the real Yew/Stylist bundle in a headless DOM against a running Reefwatch and drives it like a user.
// usage: node ui_smoke.js <base-url> <token> <dist-dir>
const { JSDOM, ResourceLoader } = require('jsdom');
const fs = require('fs'), path = require('path');
const [base, token, dist] = process.argv.slice(2);
const log = (ok, msg) => { console.log((ok ? 'ok   ' : 'FAIL ') + msg); if (!ok) process.exitCode = 1; };
const sleep = ms => new Promise(r => setTimeout(r, ms));
(async () => {
  const dom = new JSDOM('<!doctype html><html><head></head><body></body></html>', { url: base + '/', runScripts: 'outside-only', pretendToBeVisual: true });
  const w = dom.window;
  const abs = u => new URL(typeof u === 'string' ? u : u.url, base + '/').toString();
  w.fetch = async (u, o) => { const r = typeof u === 'string' ? await fetch(abs(u), o) : await fetch(u, o); if (process.env.DEBUG) console.log('  [fetch]', (typeof u === 'string' ? (o && o.method) : u.method) || 'GET', abs(u).replace(base, ''), r.status); return r; };
  class AbsRequest extends Request { constructor(u, o) { super(abs(u), o); } }
  Object.assign(w, { Response, Request: AbsRequest, Headers, AbortController, WebAssembly, TextEncoder, TextDecoder, URL, Blob, FormData });
  w.console.error = (...a) => console.log('  [browser error]', ...a);
  w.eval(fs.readFileSync(path.join(dist, 'reef_ui.js'), 'utf8') + '\n;window.wasm_bindgen = wasm_bindgen;');
  const wasm = fs.readFileSync(path.join(dist, 'reef_ui_bg.wasm'));
  await w.eval('(m) => wasm_bindgen({ module_or_path: m })')(await WebAssembly.compile(wasm));
  const $ = s => w.document.querySelector(s);
  const all = s => [...w.document.querySelectorAll(s)];
  const text = () => w.document.body.textContent.replace(/\s+/g, ' ');
  const until = async (cond, what, ms = 8000) => { const t = Date.now(); while (Date.now() - t < ms) { try { const v = cond(); if (v) return v; } catch (e) {} await sleep(50); } log(false, 'timed out waiting for ' + what); return null; };
  const type = (el, v) => { const proto = el.tagName === 'TEXTAREA' ? w.HTMLTextAreaElement.prototype : w.HTMLInputElement.prototype; Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, v); el.dispatchEvent(new w.Event('input', { bubbles: true })); };
  const click = el => el.dispatchEvent(new w.MouseEvent('click', { bubbles: true, cancelable: true }));
  const btn = label => all('button').find(b => b.textContent.trim() === label);

  log(!!(await until(() => $('#token') || /Development server/.test(text()), 'sign-in page')), 'sign-in page renders');
  const dev = token.startsWith('dev:');
  if (dev) { const who = { dana: 'Dana, analyst', omar: 'Omar, compliance officer', ines: 'Ines, administrator' }[token.slice(4)]; log(/Development server/.test(text()), 'development server offers role buttons'); click(btn(who)); }
  if (!dev) {
  type($('#token'), 'wrong-token'); await sleep(100); if (process.env.DEBUG) console.log('  [button]', btn('Sign in') && btn('Sign in').disabled); click(btn('Sign in')); await sleep(500); if (process.env.DEBUG) console.log('  [text]', text().slice(0, 300));
  log(!!(await until(() => /Could not sign in/i.test(text()), 'rejection message', 4000)), 'a wrong token is refused with a message');
  }
  if (!dev) { type($('#token'), token); await sleep(150); if (process.env.DEBUG) console.log('  [button2]', btn('Sign in') && btn('Sign in').disabled, $('#token').value.length); click(btn('Sign in')); await sleep(800); }
  const nav = await until(() => $('nav[aria-label="Sections"]'), 'navigation after sign-in');
  log(!!nav, 'signed in; navigation visible: ' + (nav ? nav.textContent.replace(/\s+/g, ' ').trim().slice(0, 120) : ''));
  const link = name => all('nav a, nav button').find(a => a.textContent.trim().startsWith(name));
  const visit = async (name, expect) => { const l = link(name); if (!l) { log(false, 'nav link ' + name); return; } click(l); log(!!(await until(() => expect.test(text()), name + ' page')), name + ' page loads'); };
  await visit('Tide', /transactions|Tide|alerts/i);
  await visit('Alerts', /Alerts/);
  await visit('Rules', /Rules/);
  await visit('Governance', /Approvals|Governance/);
  await visit('Cases', /Cases/);
  log(!!(await until(() => /\d+ active/.test(text()), 'case summary strip')), 'cases summary strip: ' + (text().match(/\d+ active.{0,90}/) || [''])[0]);
  const row = await until(() => all('button').find(b => /^#\d+ /.test(b.textContent.trim())), 'a case row');
  log(!!row, 'case queue lists a case: ' + (row ? row.textContent.replace(/\s+/g, ' ').trim().slice(0, 110) : ''));
  if (row) {
    click(row);
    log(!!(await until(() => $('h2') && /^#\d+/.test($('h2').textContent), 'case detail')), 'case detail opens');
    const take = await until(() => btn('Assign to me') || btn('Take over'), 'assignment button');
    if (take) { click(take); log(!!(await until(() => /Assigned to you|Owner: (\w+)/.test(text()) && /Assigned to \w+\./.test(text()), 'assignment shown in timeline')), 'assignment appears in the timeline'); }
    if ($('#case-priority')) { const sel = $('#case-priority'); sel.value = 'critical'; sel.dispatchEvent(new w.Event('change', { bubbles: true })); await sleep(100); type($('#case-days'), '2'); await sleep(100); click(btn('Update')); log(!!(await until(() => /Priority Critical \(was/.test(text()), 'priority change in timeline')), 'officer changes priority and deadline; timeline records it'); }
    const ta = $('#note'); if (ta) { type(ta, 'Smoke test note from the browser'); await sleep(50); click(btn('Add note')); log(!!(await until(() => /Smoke test note/.test(text()), 'note in timeline')), 'note appears in the timeline'); }
    log(/Alerts in this case/.test(text()), 'linked alerts section is present');
    const sel = $('#cf-status'); log(!!sel, 'status filter present');
    type($('input[type="search"]'), 'zzzz-no-match'); log(!!(await until(() => /No cases match these filters/.test(text()), 'empty filter state')), 'filtering to nothing shows an empty state');
    type($('input[type="search"]'), '');
  }
  process.exit(process.exitCode || 0);
})().catch(e => { console.log('FAIL harness error:', e && e.stack || e); process.exit(1); });
