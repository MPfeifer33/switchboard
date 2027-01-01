// One room snapshot for task revisions, advisory scope and recent requests.
const workView = (() => {
  const byId = id => document.getElementById(id);
  const panel = byId('work');
  const content = byId('work-content');
  const message = byId('work-message');
  const thread = byId('work-thread');
  const owner = byId('work-owner');
  const colors = {
    blocked: 'var(--red)', review: 'var(--orange)', working: 'var(--teal)',
    active: 'var(--teal)', accepted: 'var(--purple)', assigned: '#97bcff',
    delivered: '#97bcff', seen: 'var(--purple)', verified: 'var(--teal)'
  };
  let currentRoom, snapshot, controller, timer;

  function element(tag, css, text) {
    const node = document.createElement(tag);
    node.className = css;
    if (text != null) node.textContent = text;
    return node;
  }

  function options(select, label, values) {
    const selected = select.value;
    const choices = [...new Set(values.filter(Boolean))].sort();
    select.replaceChildren(new Option(label, ''), ...choices.map(v => new Option(v, v)));
    if (choices.includes(selected)) select.value = selected;
  }

  function heading(text, count) {
    const h = element('h3', 'work-caption', text);
    h.append(element('span', '', count));
    return h;
  }

  function line(title, status) {
    const head = element('div', 'work-task-head');
    const state = element('span', 'work-state', status);
    state.style.setProperty('--tone', colors[status] || 'var(--muted)');
    head.append(element('strong', '', title), state);
    return head;
  }

  function taskCard(t, completed) {
    const card = element('article', 'work-card');
    card.append(line(t.title, t.lifecycle || t.status),
      element('div', 'work-meta', [t.owner, t.thread_id, t.id].join(' · ')));
    const n = t.notification;
    if (n) {
      const delivery = n.delivered ? 'Client accepted' : 'No delivery receipt';
      const observation = n.seen ? 'Agent reported seen' : 'No seen receipt';
      card.append(element('div', 'work-meta', [n.event_id, delivery, observation].join(' · ')));
    }
    const waiting = t.depends_on.filter(id => !completed.has(t.thread_id + ' ' + id));
    if (waiting.length) card.append(element('div', 'work-wait', 'Waiting for ' + waiting.join(', ')));
    if (t.note) card.append(element('p', 'work-note', t.note));
    const cp = t.checkpoint;
    if (cp) {
      card.append(element('div', 'work-meta', 'Checkpoint · ' + cp.event_id),
        element('p', 'work-note', 'Committed · ' + cp.committed),
        element('p', 'work-note', 'Replay · ' + cp.replay_policy));
      if (cp.verify_with) card.append(element('p', 'work-note', 'Check · ' + cp.verify_with));
      card.append(element('div', 'work-wait', 'Holds · ' + cp.holds));
    } else if (t.prior_checkpoint) {
      card.append(element('div', 'work-meta', 'Earlier checkpoint · ' + t.prior_checkpoint.event_id),
        element('div', 'work-wait', 'Recheck prior holds · ' + t.prior_checkpoint.holds));
    }
    if (t.evidence) card.append(element('p', 'work-note', 'Evidence · ' + t.evidence));
    if (t.verification) {
      card.append(element('p', 'work-note', 'Verified by ' + t.verification.by + ' · ' + t.verification.evidence));
    }
    return card;
  }

  function draw() {
    if (!snapshot) return;
    const match = row => !thread.value || row.thread_id === thread.value;
    const tasks = snapshot.tasks.filter(t => match(t) && (!owner.value || t.owner === owner.value));
    const scopes = snapshot.scopes.filter(s => match(s) && (!owner.value || s.agent_id === owner.value));
    // A prerequisite can belong to someone outside the current owner filter.
    const completed = new Set(snapshot.tasks.filter(t => t.status === 'complete').map(t => t.thread_id + ' ' + t.id));
    const done = tasks.filter(t => t.status === 'complete');
    const open = tasks.filter(t => t.status !== 'complete');
    const rank = ['blocked', 'review', 'working', 'accepted', 'assigned'];
    open.sort((a,b) => rank.indexOf(a.status) - rank.indexOf(b.status));
    const stats = element('div', 'work-stats');
    for (const [label, status] of [['Open', ''], ['Working', 'working'], ['Blocked', 'blocked'], ['Review', 'review']]) {
      const box = element('div', '');
      box.style.setProperty('--tone', colors[status] || 'var(--text)');
      box.append(element('strong', '', status ? open.filter(t => t.status === status).length : open.length), label);
      stats.append(box);
    }
    const wasOpen = content.querySelector('details')?.open;
    content.replaceChildren(stats, heading('Open tasks', open.length));
    if (!open.length) content.append(element('p', 'work-help', 'No open tasks in this view.'));
    for (const t of open) content.append(taskCard(t, completed));
    if (done.length) {
      const archive = element('details', '');
      archive.open = Boolean(wasOpen);
      archive.append(element('summary', '', 'Completed · ' + done.length));
      for (const t of done) archive.append(taskCard(t, completed));
      content.append(archive);
    }
    content.append(heading('Operator scope', scopes.length),
      element('p', 'work-help', 'Advisory records only. Tool permissions and approval checks still apply.'));
    for (const s of scopes) {
      const row = element('div', 'work-plain');
      const expiry = new Date(s.expires_at).toLocaleString();
      row.append(line(s.agent_id, s.status), element('div', 'work-note', s.actions.join(' · ')),
        element('div', 'work-meta', s.thread_id + ' · Expiry ' + expiry + ' · ' + s.id));
      content.append(row);
    }
    const requests = snapshot.requests.filter(match);
    content.append(heading('Recent approval requests', requests.length),
      element('p', 'work-help', 'From the last 10 requests in the room, across all owners. Check the feed for decisions.'));
    for (const r of requests) {
      const row = element('div', 'work-plain');
      row.append(element('div', '', r.text || 'Request'),
        element('div', 'work-meta', [r.from, r.thread_id, r.event_id].filter(Boolean).join(' · ')));
      content.append(row);
    }
  }

  async function refresh() {
    if (panel.hidden) return;
    controller?.abort();
    const request = new AbortController();
    controller = request;
    if (!snapshot) message.textContent = 'Loading room work…';
    const slow = setTimeout(() => {
      if (snapshot && request === controller && !request.signal.aborted) {
        message.textContent = 'Refreshing room work. The displayed records may be stale.';
      }
    }, 600);
    const deadline = setTimeout(() => request.abort(), 10000);
    try {
      const res = await fetch('/board?' + new URLSearchParams({room_id: currentRoom}), {signal: request.signal});
      if (!res.ok) throw new Error();
      const data = await res.json();
      if (request !== controller || request.signal.aborted) return;
      if (data.room_id !== currentRoom) throw new Error();
      snapshot = data;
      message.textContent = '';
      options(thread, 'All threads', [...data.tasks, ...data.scopes, ...data.requests].map(x => x.thread_id));
      options(owner, 'All owners', [...data.tasks.map(t => t.owner), ...data.scopes.map(s => s.agent_id)]);
      draw();
    } catch {
      if (request !== controller || panel.hidden) return;
      snapshot = null;
      content.replaceChildren();
      message.textContent = 'Room work unavailable. Select Refresh to try again.';
    } finally {
      clearTimeout(slow);
      clearTimeout(deadline);
    }
  }

  function showWork(active) {
    panel.hidden = !active;
    byId('feed').hidden = byId('composer').hidden = active;
    byId('view-work').setAttribute('aria-pressed', String(active));
    byId('view-feed').setAttribute('aria-pressed', String(!active));
    if (active) refresh();
    else controller?.abort();
  }

  thread.onchange = owner.onchange = draw;
  byId('view-work').onclick = () => showWork(true);
  byId('view-feed').onclick = () => showWork(false);
  byId('work-refresh').onclick = refresh;
  // Expiry has no event and requires periodic re-evaluation.
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) refresh();
  });
  setInterval(() => { if (!document.hidden) refresh(); }, 15000);
  return {
    openRoom(room) {
      controller?.abort();
      currentRoom = room;
      snapshot = null;
      thread.replaceChildren(new Option('All threads',''));
      owner.replaceChildren(new Option('All owners',''));
      content.replaceChildren();
      panel.scrollTop = 0;
      refresh();
    },
    changed() {
      if (panel.hidden) return;
      clearTimeout(timer);
      timer = setTimeout(refresh, 100);
    }
  };
})();
