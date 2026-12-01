const TOKEN = document.querySelector('meta[name="tine-token"]').content;
const $ = (s) => document.querySelector(s);
let repo = '';
let logOp = null;

async function api(path, opts = {}) {
  const init = { ...opts, headers: { 'content-type': 'application/json', 'x-tine-token': TOKEN, ...(opts.headers || {}) } };
  const r = await fetch(path, init);
  const j = await r.json().catch(() => ({ ok: false, error: r.statusText }));
  if (!j.ok) throw new Error(j.error || r.statusText);
  return j.data;
}

function el(tag, attrs = {}, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) { if (k === 'class') e.className = v; else if (k.startsWith('on')) e.addEventListener(k.slice(2), v); else e.setAttribute(k, v); }
  for (const k of kids) e.append(k instanceof Node ? k : document.createTextNode(k ?? ''));
  return e;
}
const badge = (s, extra) => el('span', { class: `badge ${s}` }, extra ? `${s} · ${extra}` : s);
const age = (ms) => { const s = Math.max(0, (Date.now() - ms) / 1000); return s < 60 ? `${s | 0}s` : s < 3600 ? `${(s / 60) | 0}m` : s < 86400 ? `${(s / 3600) | 0}h` : `${(s / 86400) | 0}d`; };
const status = (t) => { $('#status').textContent = t; };

async function loadRepos() {
  const repos = await api('/api/v1/repos');
  const sel = $('#repo');
  sel.replaceChildren(...repos.map((r) => el('option', { value: r.id }, `${r.slug} — ${r.path}`)));
  if (!repo && repos[0]) repo = repos[0].id;
  sel.value = repo;
}

async function loadForks() {
  const forks = await api(`/api/v1/forks?repo=${encodeURIComponent(repo)}`);
  $('#forks tbody').replaceChildren(...forks.map((f) => el('tr', {},
    el('td', {}, f.name),
    el('td', {}, badge(f.state, f.detail !== 'None' ? f.detail : '')),
    el('td', {}, f.driver),
    el('td', {}, f.branch),
    el('td', {}, age(f.created_at)),
    el('td', { class: 'path', title: f.error || '' }, f.path),
    el('td', {},
      el('button', { onclick: () => navigator.clipboard.writeText(f.path) }, 'copy'), ' ',
      (f.state === 'Broken' || f.state === 'Ready') ? el('button', { onclick: () => act(`/api/v1/forks/${repo}/${f.name}/repair`, 'POST', `repairing ${f.name}`) }, 'repair') : '', ' ',
      el('button', { onclick: () => confirm(`Remove fork ${f.name}?`) && act(`/api/v1/forks/${repo}/${f.name}`, 'DELETE', `removing ${f.name}`) }, 'rm')),
  )));
  if (!forks.length) $('#forks tbody').replaceChildren(el('tr', {}, el('td', { colspan: 7, class: 'muted' }, 'No forks yet.')));
}

async function loadBases() {
  const bases = await api(`/api/v1/bases?repo=${encodeURIComponent(repo)}`);
  $('#bases tbody').replaceChildren(...bases.map((b) => el('tr', { title: b.error || '' },
    el('td', {}, b.id.slice(0, 13)), el('td', {}, badge(b.state)), el('td', {}, b.commit_sha.slice(0, 12)), el('td', {}, b.driver || '-'), el('td', {}, String(b.forks)))));
}

async function loadStack() {
  try {
    const s = await api(`/api/v1/detect?repo=${encodeURIComponent(repo)}`);
    $('#stack tbody').replaceChildren(...s.facets.map((f) => el('tr', {}, el('td', {}, f.id), el('td', {}, f.layer), el('td', {}, f.root), el('td', {}, f.capabilities.join(', ')))));
    $('#recipe').textContent = `recipe ${s.recipe_hash}` + (s.warnings.length ? ` · ${s.warnings.join('; ')}` : '');
  } catch (e) { $('#recipe').textContent = e.message; }
}

async function loadOps() {
  const ops = await api('/api/v1/ops');
  $('#ops tbody').replaceChildren(...ops.map((o) => el('tr', { onclick: () => showLog(o.id), class: 'clickable' },
    el('td', {}, o.kind), el('td', {}, o.target), el('td', {}, badge(o.state)), el('td', {}, age(o.started_at)), el('td', { class: 'muted' }, o.error || ''))));
}

async function showLog(id) {
  logOp = id;
  const d = await api(`/api/v1/ops/${id}/log`);
  const pre = $('#log'); pre.hidden = false; pre.textContent = d.text || '(empty log)';
}

async function act(path, method, label, body) {
  status(label + '…');
  try {
    const d = await api(path, { method, body: body ? JSON.stringify(body) : undefined });
    status('');
    if (d && d.op_id) setTimeout(() => showLog(d.op_id), 300); // follow the new operation's log
  } catch (e) { status(`error: ${e.message}`); }
  refresh();
}

let lastSeq = 0;
async function poll() {
  try {
    const e = await api(`/api/v1/events?since=${lastSeq}`);
    if (e.last !== lastSeq) { lastSeq = e.last; await refresh(); }
    if (logOp) await showLog(logOp);
  } catch (err) { status(`disconnected: ${err.message}`); }
  setTimeout(poll, 2000);
}

async function refresh() {
  if (!repo) { await loadRepos(); }
  if (!repo) { status('No repos yet. Run `tine base refresh` in a repo.'); return; }
  await Promise.all([loadForks(), loadBases(), loadOps()]);
}

$('#repo').addEventListener('change', (e) => { repo = e.target.value; loadStack(); refresh(); });
$('#new-fork').addEventListener('submit', (e) => {
  e.preventDefault();
  const name = $('#fork-name').value.trim();
  act('/api/v1/forks', 'POST', `creating ${name}`, { repo, name, no_hooks: $('#no-hooks').checked });
  $('#fork-name').value = '';
});
$('#refresh-base').addEventListener('click', () => act('/api/v1/bases/refresh', 'POST', 'refreshing base', { repo }));
$('#gc').addEventListener('click', () => act('/api/v1/gc', 'POST', 'gc'));

loadRepos().then(() => { loadStack(); refresh(); poll(); }).catch((e) => status(e.message));
