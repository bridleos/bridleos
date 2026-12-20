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
  let {charts, revision, layout, saved} = await rpc('songbook.open');
  const names = Object.keys(charts).sort();
  for (const [name, text] of saved.drafts) {
    if (names.includes(name)) continue;
    const details = document.createElement('details');
    const summary = document.createElement('summary');
    summary.textContent = `Recovered draft · missing chart: ${name}`;
    const copy = document.createElement('pre');
    copy.textContent = text;
    const remove = document.createElement('button');
    remove.textContent = 'Discard missing chart draft';
    remove.disabled = !names.length;
    remove.onclick = () => {
      if (confirm(`Discard recovery copy of ${name}?`)) update({name, details});
    };
    details.append(summary, copy, remove);
    document.body.append(details);
  }
  if (!names.length) throw new Error('Add .txt files to charts/ and reload.');
  for (const name of names) {
    charts[name] = charts[name].replace(/\r\n?/g, '\n');
    chart.add(new Option(name.slice(0, -4), name));
  }
  // Namespace the tab by gateway incarnation, not just the reusable port.
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(token));
  const key = 'songbook:' + new Uint8Array(digest).join('.');
  // Retain only the selection in browser storage; loopback ports are reused.
  const backup = JSON.parse(sessionStorage.getItem(key) || '{}');
  if (backup.revision === revision) saved.selection = backup.selection;
  const drafts = new Map((saved.drafts ?? []).filter(([name]) => names.includes(name)));
  if (names.includes(saved.selection)) chart.value = saved.selection;
  let generation = 0;
  let publishing = Promise.resolve();
  let timer;
  let rendered = -1;
  const slot = document.createElement('span');
  document.querySelector('header').append(slot);
  function install(next) {
    layout = next;
    slot.replaceChildren();
    if (!next.button) return;
    const button = document.createElement('button');
    button.textContent = next.button.label;
    button.disabled = generation !== rendered;
    button.onclick = async () => {
      const local = generation;
      button.disabled = true;
      try {
        const result = await rpc('song.preview', {client, revision, control: next.revision, text: source.value});
        if (local === generation && result.revision === revision && layout === next) {
          preview.srcdoc = result.html;
        }
      } catch {
        if (local === generation) status.textContent = 'Preview changed or unavailable. Reload to reconnect.';
      } finally {
        if (local === generation) button.disabled = false;
      }
    };
    slot.append(button);
  }
  install(layout);

  // Poll only after this generation's automatic preview has finished. A
  // pending edit must not be rendered under the previous host revision.
  async function checkPreview() {
    const local = generation;
    const previous = preview.srcdoc;
    let installed = false;
    let delay = 300;
    try {
      if (local !== rendered) return;
      const next = await rpc('control.current', {client, revision});
      if (local !== generation) return;
      if (next.revision !== layout.revision) install(next);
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

  const latest = new Map();
  const failed = new Set();
  function update(missing, typing = false) {
    const selection = chart.value;
    const text = source.value;
    const dirty = text !== charts[selection];
    if (dirty) drafts.set(selection, text);
    else drafts.delete(selection);
    discard.disabled = !dirty;
    const local = ++generation;
    latest.set(selection, local);
    if (slot.firstChild) slot.firstChild.disabled = true;
    clearTimeout(timer);
    preview.removeAttribute('srcdoc');
    let label = dirty ? 'Unsaved draft' : 'Original';
    try {
      sessionStorage.setItem(key, JSON.stringify({selection, revision}));
    } catch {
      label = 'Tab storage full. Check draft recovery before leaving';
    }
    status.textContent = label;
    // Coalesce typing per chart, never dropping the final edit on a switch.
    // Serialize compare-and-swap updates, but never queue edits behind rendering.
    publishing = publishing.then(async () => {
      if (typing) {
        if (latest.get(selection) !== local) return;
        await new Promise(resolve => setTimeout(resolve, 100));
        if (latest.get(selection) !== local) return;
      }
      const context = await rpc('context.publish', {client, selection, dirty, revision,
        draft:dirty ? text : null, discard_missing: missing?.name});
      revision = context.revision;
      if (context.recovery_failed) failed.add(selection);
      else {
        failed.delete(selection);
        missing?.details.remove();
      }
      if (local !== generation) return;
      status.textContent = failed.size ? 'Not backed up. Copy edits before leaving.' : `${label} · r${revision}`;
      timer = setTimeout(async () => {
        try {
          const result = await rpc('song.preview', {revision, text});
          if (local === generation && result.revision === revision) {
            preview.srcdoc = result.html;
            rendered = local;
            if (slot.firstChild) slot.firstChild.disabled = false;
          }
        } catch {
          if (local === generation) status.textContent = 'Preview unavailable. Check size (64 KiB) or reload.';
        }
      }, 150);
    }).catch(() => {
      failed.add(selection);
      if (local === generation) status.textContent = 'View out of sync. Copy edits, then reload to reconnect.';
    });
  }

  function select() {
    source.value = drafts.get(chart.value) ?? charts[chart.value];
    update();
  }
  chart.onchange = select;
  source.oninput = () => update(null, true);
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
