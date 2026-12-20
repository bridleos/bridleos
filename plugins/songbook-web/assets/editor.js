const chart = document.querySelector('select');
const source = document.querySelector('textarea');
const preview = document.querySelector('iframe');
const status = document.querySelector('output');
const discard = document.querySelector('button');
const token = new URLSearchParams(location.search).get('token');
const client = crypto.randomUUID();

async function rpc(method, params = {}) {
  const response = await fetch('/api/rpc', {
    method: 'POST',
    headers: {Authorization: `Bearer ${token}`, 'Content-Type': 'application/json'},
    body: JSON.stringify({method, params})
  });
  const reply = await response.json();
  if (!reply.ok) throw new Error(reply.error);
  return reply.result;
}

async function openEditor() {
  let {charts, revision} = await rpc('songbook.open');
  const names = Object.keys(charts).sort();
  if (!names.length) throw new Error('Add .txt files to charts/ and reload.');
  for (const name of names) {
    charts[name] = charts[name].replace(/\r\n?/g, '\n');
    chart.add(new Option(name.slice(0, -4), name));
  }
  // Namespace the tab by gateway incarnation, not just the reusable port.
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(token));
  const key = 'songbook:' + new Uint8Array(digest).join('.');
  const saved = JSON.parse(sessionStorage.getItem(key) || '{}');
  const drafts = new Map((saved.drafts ?? []).filter(([name]) => names.includes(name)));
  if (names.includes(saved.selection)) chart.value = saved.selection;
  let generation = 0;
  let publishing = Promise.resolve();
  let timer;
  let rendered = -1;

  // Poll only after this generation's automatic preview has finished. A
  // pending edit must not be rendered under the previous host revision.
  async function checkPreview() {
    const local = generation;
    const previous = preview.srcdoc;
    let installed = false;
    let delay = 300;
    try {
      if (local !== rendered) return;
      const pending = await rpc('preview.pending', {client, revision});
      if (!pending || local !== generation || revision !== pending.revision) return;
      const target = {client, revision, ticket: pending.ticket};
      const result = await rpc('song.preview', {...target, text: source.value});
      if (local !== generation || result.revision !== revision) return;
      preview.srcdoc = result.html;
      installed = true;
      await rpc('preview.applied', target);
      if (local === generation) status.textContent += ' · Preview applied';
    } catch {
      if (installed && local === generation) preview.srcdoc = previous;
      delay = 2000;
    } finally {
      setTimeout(checkPreview, delay);
    }
  }

  function update() {
    const selection = chart.value;
    const text = source.value;
    const dirty = text !== charts[selection];
    if (dirty) drafts.set(selection, text);
    else drafts.delete(selection);
    discard.disabled = !dirty;
    const local = ++generation;
    clearTimeout(timer);
    preview.removeAttribute('srcdoc');
    let label = dirty ? 'Unsaved draft' : 'Original';
    try {
      sessionStorage.setItem(key, JSON.stringify({selection, drafts: [...drafts]}));
    } catch {
      label = 'Draft storage full. Copy your work before leaving';
    }
    status.textContent = label;
    // Serialize compare-and-swap updates, but never queue edits behind rendering.
    publishing = publishing.then(async () => {
      if (local !== generation) return;
      const context = await rpc('context.publish', {client, selection, dirty, revision});
      revision = context.revision;
      if (local !== generation) return;
      status.textContent = `${label} · r${revision}`;
      timer = setTimeout(async () => {
        try {
          const result = await rpc('song.preview', {revision, text});
          if (local === generation && result.revision === revision) {
            preview.srcdoc = result.html;
            rendered = local;
          }
        } catch {
          if (local === generation) status.textContent = 'Preview unavailable. Check size (64 KiB) or reload.';
        }
      }, 150);
    }).catch(() => {
      if (local === generation) status.textContent = 'View out of sync. Reload to reconnect.';
    });
  }

  function select() {
    source.value = drafts.get(chart.value) ?? charts[chart.value];
    update();
  }
  chart.onchange = select;
  source.oninput = update;
  discard.onclick = () => {
    if (confirm('Discard this chart’s unsaved changes?')) {
      drafts.delete(chart.value);
      select();
    }
  };
  window.addEventListener('beforeunload', event => {
    if (drafts.size) {
      event.preventDefault();
      event.returnValue = true;
    }
  });
  chart.disabled = source.disabled = false;
  select();
  checkPreview();
}

openEditor().catch(error => { status.textContent = error.message; });
