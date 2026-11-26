'use strict';

let activity = { grants: [], events: [], pending_approvals: 0 };

function routeDescription(peer) {
  const routes = Array.isArray(peer.routes) ? peer.routes : [];
  const preferred = routes.find(r => r.preferred && r.reachable) || routes.find(r => r.reachable);
  const src = preferred?.source || peer.route_source || '';
  if (src === 'tailscale') return peer.connected ? 'Connected via Tailscale' : 'Tailscale route';
  if (src === 'mdns' || src === 'lan') {
    return peer.connected ? 'Connected on local Wi-Fi' : 'Local network';
  }
  const addr = peer.address || peer.route || '';
  if (addr.includes('100.') || addr.includes('.ts.net')) {
    return peer.connected ? 'Connected via Tailscale' : 'Tailscale route';
  }
  return peer.connected ? 'Connected on local network' : 'Waiting to reconnect';
}

function peerTasks(peer) {
  return (tasks || []).filter(t => t.peer === peer.id || t.peer === peer.name);
}

function peerLiveSummary(peer) {
  const list = peerTasks(peer);
  const active = list.find(t =>
    [
      'working',
      'running',
      'waiting-input',
      'waiting_for_input',
      'submitted',
      'queued',
      'cancelling',
      'stop_requested',
    ].includes(t.state || t.status)
  );
  if (active) {
    const st = active.state || active.status;
    if (st === 'waiting-input' || st === 'waiting_for_input') {
      return {
        label: 'Waiting for input',
        tone: 'amber',
        sub: `${active.project} · needs input`,
        task: active,
      };
    }
    if (st === 'cancelling' || st === 'stop_requested') {
      return {
        label: 'Stop requested',
        tone: 'amber',
        sub: `${active.project} · stopping…`,
        task: active,
      };
    }
    return {
      label: 'Working',
      tone: 'mint',
      sub: `${active.project} · ${active.objective || active.prompt || 'running task'}`,
      task: active,
    };
  }
  const recent = list[0];
  if (recent && ['canceled', 'cancelled', 'stopped'].includes(recent.state || recent.status)) {
    return {
      label: 'Stopped',
      tone: peer.connected ? 'mint' : 'muted',
      sub: `${recent.project} · task stopped`,
      task: recent,
    };
  }
  if (peer.connected) {
    return { label: 'Ready', tone: 'mint', sub: routeDescription(peer), task: recent };
  }
  return { label: 'Offline', tone: 'muted', sub: 'Not currently reachable', task: recent };
}

function renderActivity() {
  const grants = overview.collaborations || [];
  const pending = grants.filter(g => g.state === 'pending');
  const activeGrants = grants.filter(g => ['approved', 'active', 'paused'].includes(g.state));
  const stream = Array.isArray(overview.activity) ? overview.activity : [];
  const events = stream.slice(0, 12);
  const approvals = (overview.approvals || []).filter(a => a.state === 'pending');

  const signature = JSON.stringify({
    peers: peers.map(p => [p.id, p.connected, p.routes]),
    tasks: (tasks || []).map(t => [t.id, t.state || t.status, t.result]),
    pending: pending.map(g => [g.id, g.state, g.digest]),
    activeGrants: activeGrants.map(g => [g.id, g.state, g.tasks]),
    events: events.map(e => [e.timestamp, e.kind, e.summary]),
    approvals: approvals.map(a => [a.id, a.digest]),
  });

  const container = $('#content');
  if (container.dataset.activitySignature === signature) return;
  container.dataset.activitySignature = signature;

  container.innerHTML = `
    <div class="workspace-stack fade-in">
      ${requestsInbox(pending, approvals)}

      ${workspaceTree()}

      ${
        activeGrants.length
          ? `<section class="minimal-card">
              <div class="section-head">
                <h2>Active access</h2>
              </div>
              <div class="peer-list">${activeGrants.map(grantCard).join('')}</div>
            </section>`
          : ''
      }

      <section class="minimal-card">
        <div class="section-head">
          <h2>Activity</h2>
        </div>
        ${
          events.length
            ? `<div class="timeline">${events.map(eventRow).join('')}</div>`
            : emptyState('pulse', 'No activity yet')
        }
      </section>
    </div>`;

  container.querySelectorAll('[data-pair]').forEach(b => (b.onclick = () => act(pairDevices)));
  if ($('#all-approvals')) {
    $('#all-approvals').onclick = () => {
      page = 'Approvals';
      render();
    };
  }
  bind('[data-decide]', d =>
    fabric('approval_decide', { approval_id: d.id, digest: d.digest, decision: d.decide })
  );

  bind('[data-grant-approve]', d =>
    fabric('collaboration_decide', {
      collaboration_id: d.grantApprove,
      digest: d.digest,
      decision: 'approve',
      duration_seconds: Number(d.duration || 3600),
      max_tasks: Number(d.maxTasks || 64),
    })
  );
  bind('[data-grant-deny]', d =>
    fabric('collaboration_decide', {
      collaboration_id: d.grantDeny,
      digest: d.digest,
      decision: 'deny',
    })
  );
  bind('[data-grant-action]', d =>
    fabric('collaboration_control', {
      collaboration_id: d.id,
      mode: d.grantAction,
    })
  );
  bind('[data-task-cancel]', d => rpc({ op: 'cancel', task_id: d.taskCancel }));
  bind('[data-task-reconcile]', d => fabric('task_reconcile', { task_id: d.taskReconcile }));
  bind('[data-edit-grants]', d => editPeerGrants(d.editGrants));
  bind('[data-remove-peer]', d => removePeer(d.removePeer));
  bind('[data-task-inspect]', async d => {
    const detail = await rpc({ op: 'task', task_id: d.taskInspect });
    modal(`Task ${d.taskInspect}`, json(detail), async () => {}, 'Close');
  });
}

/* ---------- Needs you ----------
   Everything waiting on a decision, one row each, decided in place. */
function requestSummary(a) {
  const r = a.request || {};
  const what = r.command || r.cmd || r.path || r.tool || r.summary || '';
  const where = r.project || r.cwd || '';
  return { what: String(what), where: String(where) };
}

function requestsInbox(pending, approvals) {
  const total = pending.length + approvals.length;
  if (!total) return '';
  const shownApprovals = approvals.slice(0, 3);
  const rows = [
    ...pending.map(
      g => `
      <li class="request">
        <span class="request-icon">${ICON.link}</span>
        <div class="request-text">
          <strong>${esc(g.peer_name || g.peer)} wants to work in <em>${esc(g.project)}</em></strong>
          <span>${esc(g.purpose || 'Collaborate on the current task')}</span>
        </div>
        <div class="request-actions">
          <button class="link-btn" data-grant-deny="${esc(g.id)}" data-digest="${esc(g.digest || '')}">Not now</button>
          <span class="allow-group">
          <span class="segmented-label">Allow</span>
          <div class="segmented" role="group" aria-label="Allow for">
            <button data-grant-approve="${esc(g.id)}" data-digest="${esc(g.digest || '')}" data-duration="3600" data-max-tasks="1">Once</button>
            <button data-grant-approve="${esc(g.id)}" data-digest="${esc(g.digest || '')}" data-duration="3600" data-max-tasks="64">1 hour</button>
            <button data-grant-approve="${esc(g.id)}" data-digest="${esc(g.digest || '')}" data-duration="43200" data-max-tasks="64">This task</button>
          </div>
          </span>
        </div>
      </li>`
    ),
    ...shownApprovals.map(a => {
      const { what, where } = requestSummary(a);
      return `
      <li class="request">
        <span class="request-icon">${ICON.shield}</span>
        <div class="request-text" title="${esc(JSON.stringify(a.request || {}, null, 2))}">
          <strong>${esc(a.kind || 'Approval')}</strong>
          <span>${what ? `<code>${esc(what)}</code>` : ''}${what && where ? ' in ' : ''}${where ? `<em>${esc(where)}</em>` : ''}</span>
        </div>
        <div class="request-actions">
          <button class="link-btn" data-decide="deny" data-id="${esc(a.id)}" data-digest="${esc(a.digest || '')}">Deny</button>
          <button class="primary-btn small" data-decide="approve" data-id="${esc(a.id)}" data-digest="${esc(a.digest || '')}">Approve</button>
        </div>
      </li>`;
    }),
  ];
  return `
    <section class="inbox" aria-label="Needs your decision">
      <header class="inbox-head">
        <span class="inbox-pulse"></span>
        <span>Needs you</span>
        <b>${total}</b>
        ${approvals.length > shownApprovals.length ? `<button class="link-btn" id="all-approvals">See all</button>` : ''}
      </header>
      <ul>${rows.join('')}</ul>
    </section>`;
}

/* ---------- Workspace tree ----------
   This computer is the root; one thread runs down from it and branches to each
   paired computer. Live branches flow green, busy ones flow faster in teal,
   offline ones are grey and still. The last branch always offers pairing. */
const RUNNING = ['working', 'running', 'submitted', 'queued', 'waiting-input', 'waiting_for_input'];
const BRANCH = '<svg class="branch" viewBox="0 0 40 48" aria-hidden="true"><path d="M12 0 V10 Q12 24 26 24 H33" pathLength="100"/></svg>';

function workspaceTree() {
  const online = peers.filter(p => p.connected).length;
  const running = (tasks || []).filter(t => RUNNING.includes(t.state || t.status)).length;
  const terminals = (overview.terminals || []).length;
  const facts = [
    peers.length ? `${online} of ${peers.length} online` : 'No computers paired',
    running ? `${running} running` : '',
    terminals ? `${terminals} terminal${terminals === 1 ? '' : 's'}` : '',
  ].filter(Boolean);
  return `
    <section class="tree">
      <header class="tree-root">
        <span class="tree-node root"></span>
        <div class="tree-root-text">
          <h1>${esc(status.name || 'This computer')}</h1>
          <p><span class="live-label">This computer</span>${facts.map(f => `<span>${esc(f)}</span>`).join('')}</p>
        </div>
      </header>
      <ol class="tree-branches">
        ${peers.map(peerCard).join('')}
        <li class="tree-row ghost">
          ${BRANCH}
          <span class="tree-node"></span>
          <button class="tree-add" data-pair>${PLUS}${peers.length ? 'Pair another computer' : 'Pair a computer'}</button>
        </li>
      </ol>
    </section>`;
}

function peerCard(p) {
  const live = peerLiveSummary(p);
  const t = live.task;
  const st = t ? t.state || t.status : '';
  const busy = t && RUNNING.includes(st);
  const state = !p.connected ? 'off' : busy ? 'busy' : 'on';
  return `
    <li class="tree-row ${state} ${live.tone === 'amber' ? 'attention' : ''}">
      ${BRANCH}
      <span class="tree-node"></span>
      <div class="tree-text">
        <strong title="${esc(p.name)}">${esc(p.name)}</strong>
        <span><b>${esc(live.label)}</b><i>${esc(busy ? live.sub : routeDescription(p))}</i></span>
      </div>
      <div class="tile-actions">
        ${t ? iconBtn('eye', 'Output', `data-task-inspect="${esc(t.id)}"`) : ''}
        ${t ? iconBtn('sync', 'Reconcile', `data-task-reconcile="${esc(t.id)}"`) : ''}
        ${busy ? iconBtn('stop', 'Stop task', `data-task-cancel="${esc(t.id)}"`, 'danger') : ''}
        ${iconBtn('gear', 'Manage access', `data-edit-grants="${esc(p.id)}"`)}
        ${iconBtn('trash', 'Unpair', `data-remove-peer="${esc(p.id)}"`, 'danger')}
      </div>
    </li>`;
}

function grantCard(g) {
  const paused = g.state === 'paused';
  const peerLabel = g.peer_name || g.peer;
  const limits = [];
  if (g.max_tasks) limits.push(`${g.tasks || 0}/${g.max_tasks} tasks`);
  return `
    <div class="peer-row-card">
      <div>
        <div class="peer-title-row">
          <strong>${esc(peerLabel)} · ${esc(g.project)}</strong>
          <span class="meta">${paused ? 'Paused' : 'Active'}${
            limits.length ? ` · ${esc(limits.join(' · '))}` : ''
          }</span>
        </div>
        <span class="peer-sub">${esc(g.purpose)}</span>
      </div>
      <div class="grant-actions">
        <button class="quiet small" data-grant-action="${
          paused ? 'resume' : 'pause'
        }" data-id="${esc(g.id)}">${paused ? 'Resume' : 'Pause'}</button>
        <button class="link-btn" data-grant-action="stop" data-id="${esc(
          g.id
        )}">End access</button>
      </div>
    </div>`;
}

function eventRow(e) {
  return `
    <div class="timeline-row">
      <span class="timeline-dot"></span>
      <div class="timeline-body">
        <strong>${esc(e.peer || status.name || 'Fabric')}</strong>
        <p>${esc(e.summary || e.detail || e.text || '')}</p>
      </div>
    </div>`;
}
