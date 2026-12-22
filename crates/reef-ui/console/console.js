'use strict';
const $ = id => document.getElementById(id);
// The token stays in memory only; reloading the page signs you out.
async function api(path, body) {
  const t = $('token').value.trim(), a = $('actor').value.trim();
  const headers = t ? { Authorization: 'Bearer ' + t } : a ? { 'X-Reef-Actor': a, 'X-Reef-Role': 'admin' } : {};
  const r = await fetch('/api/' + path, { headers, method: body ? 'POST' : 'GET', body: body && JSON.stringify(body) });
  const j = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(j.error || 'Request failed (' + r.status + ')');
  return j;
}
// textContent only: customer and watchlist text is never parsed as HTML.
function el(tag, text, cls) { const e = document.createElement(tag); e.textContent = text ?? ''; if (cls) e.className = cls; return e; }
function table(box, heads, rows, empty) {
  if (!rows.length) return $(box).replaceChildren(el('p', empty));
  const t = el('table');
  [heads, ...rows].forEach((row, i) => { const tr = t.insertRow(); row.forEach(v => tr.append(el(i ? 'td' : 'th', v, /^(high|critical)$/i.test(v) ? 'bad' : ''))); });
  $(box).replaceChildren(t);
}
const fail = (box, e) => $(box).replaceChildren(el('p', e.message, 'bad'));
async function load() {
  $('msg').textContent = 'Loading…';
  try {
    const o = await api('overview');
    $('tide').replaceChildren(...[['Transactions', o.txns], ['Open alerts', o.open_alerts], ['Open cases', o.open_cases], ['Approvals waiting', o.pending_approvals], ['Live rules', o.live_rules]]
      .map(([k, v]) => { const d = el('div', k); d.prepend(el('b', v)); return d; }));
    $('msg').textContent = 'Updated ' + new Date().toLocaleTimeString();
  } catch (e) { $('msg').textContent = e.message; return; }
  api('cases/queue').then(q => table('cases', ['Case', 'Subject', 'Severity', 'Priority', 'Status', 'Assignee', 'Due'],
    q.cases.map(c => [c.id, c.subject_name || c.subject, c.peak_severity, c.priority, c.status, c.assignee || 'Unassigned', !c.due_ts ? '' : new Date(c.due_ts * 1000).toLocaleDateString() + (c.due_ts < q.now && !/closed/i.test(c.status) ? ' (overdue)' : '')]), 'No cases.')).catch(e => fail('cases', e));
  api('alerts').then(l => table('alerts', ['Alert', 'Account', 'Rule', 'Severity', 'Score', 'Status'],
    (l.alerts || l).slice(0, 50).map(a => [a.id, a.account, a.rule_name, a.severity, a.score, a.status]), 'No alerts.')).catch(e => fail('alerts', e));
  api('security/status').then(s => $('sec').replaceChildren(el('p', `Failed sign-ins: ${s.failed_sign_ins}. Refused requests: ${s.refused_requests}. Blocked now: ${s.blocked.join(', ') || 'none'}.`))).catch(e => fail('sec', e));
}
$('load').onclick = load;
$('screen').onclick = () => api('screen', { name: $('name').value }).then(h => table('hits', ['Matched', 'List', 'Country', 'Score', 'Why'],
  h.map(x => [x.matched, x.list, x.country, Math.round(x.score * 100) + '%', x.why]), 'No matches. This covers only the lists loaded on this server.')).catch(e => fail('hits', e));
