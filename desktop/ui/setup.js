'use strict';

/* ==========================================================================
   First-run setup
   Welcome → System check → Agent → Project → Set up → Pair → Done.
   Each step renders into #content while the window is in onboarding mode
   (sidebar hidden, centred single column).
   ========================================================================== */

let pairSnapshot = {},
  pairPollTimer = null;

const WIZARD_STEPS = [
  ['check', 'System check'],
  ['agent', 'Agent'],
  ['project', 'Project'],
  ['install', 'Set up'],
  ['pair', 'Pair'],
];

const wizard = {
  defaults: {},
  name: '',
  runtime: '',
  project: '',
  edits: true,
  installed: false,
};


const sleep = ms => new Promise(r => setTimeout(r, ms));

async function boot() {
  if ($('#brand-mark')) $('#brand-mark').innerHTML = brandMark('idle', 22);
  const splashUntil = Date.now() + 1300; // let the logo finish weaving in
  const toLoading = setTimeout(() => {
    if (document.body.classList.contains('booting')) setMark('.splash', 'loading');
  }, 1300);
  const leaveSplash = async () => {
    await sleep(Math.max(0, splashUntil - Date.now()));
    clearTimeout(toLoading);
    document.body.classList.remove('booting');
  };
  let d = {};
  try {
    d = await invoke('setup_defaults');
    if (d.exists && d.path) {
      localStorage.fabricDir = d.path;
    } else if (d.existing_dir) {
      localStorage.fabricDir = d.existing_dir;
    }
    if (localStorage.fabricDir) {
      try {
        status = await invoke('start', {
          path: localStorage.fabricDir,
          binary: localStorage.fabricBinary || '',
        });
        connected = true;
        await leaveSplash();
        document.body.classList.remove('onboarding-mode');
        await refresh();
        return;
      } catch {
        delete localStorage.fabricDir;
      }
    }
  } catch {}
  wizard.defaults = d || {};
  await leaveSplash();
  renderWelcome();
}

/* ---------- Shell ---------- */

function enterOnboarding(title) {
  document.body.classList.add('onboarding-mode');
  if ($('#title')) $('#title').textContent = title;
  if ($('#connection')) {
    $('#connection').textContent = 'Setup';
    $('#connection').className = 'dot';
  }
}

function wizardRail(current) {
  const index = WIZARD_STEPS.findIndex(([id]) => id === current);
  return `
    <ol class="wizard-rail" aria-label="Setup progress">
      ${WIZARD_STEPS.map(([id, label], i) => {
        const state = i < index ? 'done' : i === index ? 'active' : '';
        return `<li class="${state}" ${i === index ? 'aria-current="step"' : ''}>
          <span class="rail-dot">${i < index ? ICON.check : i + 1}</span>
          <span class="rail-label">${esc(label)}</span>
        </li>`;
      }).join('')}
    </ol>`;
}

function wizardPage(step, { title, lead, body, footer, visual = '' }) {
  $('#content').innerHTML = `
    <div class="wizard fade-in" data-step="${esc(step)}">
      ${wizardRail(step)}
      <div class="wizard-card">
        <header class="wizard-head">
          ${visual ? `<div class="wizard-visual">${visual}</div>` : ''}
          <h2>${title}</h2>
          ${lead ? `<p>${lead}</p>` : ''}
        </header>
        <div class="wizard-body">${body}</div>
        <footer class="wizard-foot">${footer}</footer>
      </div>
    </div>`;
  $('#content').scrollTop = 0;
}

/* ---------- Step 0: Welcome ---------- */

function renderWelcome() {
  enterOnboarding('Welcome');
  clearInterval(pairPollTimer);
  $('#content').innerHTML = `
    <div class="welcome fade-in">
      <div class="welcome-logo">${brandMark('intro', 112)}</div>
      <h1 class="welcome-title">mcp2mcp</h1>
      <p class="welcome-lead">Your coding agents, across every computer.</p>
      <button type="button" class="primary-btn large" id="get-started">
        <span>Get Started</span>${ICON.arrow}
      </button>
      <button type="button" class="link-btn subtle" id="open-advanced">Advanced</button>
    </div>`;
  $('#get-started').onclick = renderSystemCheck;
  $('#open-advanced').onclick = advancedSetup;
  $('#get-started').focus();
}

/* ---------- Step 1: System check ---------- */

/* Setup progress: a ring that fills as each install step settles. */
function progressRing(total) {
  return `<div class="ring" id="step-ring" style="--p:0">
    <svg viewBox="0 0 48 48" aria-hidden="true">
      <circle class="ring-track" cx="24" cy="24" r="20"/>
      <circle class="ring-fill" cx="24" cy="24" r="20" pathLength="100"/>
    </svg>
    <span class="ring-label">0/${total}</span>
  </div>`;
}

function setRing(done, total, state = '') {
  const ring = $('#step-ring');
  if (!ring) return;
  ring.style.setProperty('--p', String(done / total));
  ring.dataset.state = state;
  ring.querySelector('.ring-label').innerHTML =
    state === 'done' ? ICON.check : state === 'fail' ? ICON.fail : `${done}/${total}`;
}

function checkRow(id, icon, label) {
  return `
    <li class="check-row pending" id="check-${id}">
      <span class="check-icon">${icon}</span>
      <span class="check-text">
        <strong>${esc(label)}</strong>
        <span class="check-detail">Checking</span>
      </span>
      <span class="check-state"><span class="spinner"></span></span>
    </li>`;
}

function queueRow(id) {
  const row = $(`#check-${id}`);
  if (!row) return;
  row.className = 'check-row queued';
  row.querySelector('.check-detail').textContent = 'Waiting';
  row.querySelector('.check-state').innerHTML = '';
}

function startRow(id, detail = 'Working…') {
  const row = $(`#check-${id}`);
  if (!row) return;
  row.className = 'check-row pending';
  row.querySelector('.check-detail').textContent = detail;
  row.querySelector('.check-state').innerHTML = '<span class="spinner"></span>';
}

function settleRow(id, tone, detail) {
  const row = $(`#check-${id}`);
  if (!row) return;
  if ($('#step-ring')) {
    const rows = [...row.parentElement.children];
    const settled = rows.filter(r => r === row || /\b(ok|warn|fail)\b/.test(r.className)).length;
    setRing(settled, rows.length, tone === 'fail' ? 'fail' : '');
  }
  row.className = `check-row ${tone}`;
  row.querySelector('.check-detail').textContent = detail;
  row.querySelector('.check-state').innerHTML =
    tone === 'ok' ? ICON.check : tone === 'warn' ? ICON.warn : ICON.fail;
}

async function renderSystemCheck() {
  enterOnboarding('System check');
  wizardPage('check', {
    title: 'System check',
    body: `
      <ul class="check-list">
        ${checkRow('name', ICON.computer, 'Computer')}
        ${checkRow('agents', ICON.agent, 'Coding agents')}
        ${checkRow('network', ICON.network, 'Network')}
        ${checkRow('port', ICON.port, 'Connection port')}
      </ul>`,
    footer: `
      <button type="button" class="quiet" id="wizard-back">Back</button>
      <button type="button" class="primary-btn" id="wizard-next" disabled><span>Continue</span></button>`,
  });
  $('#wizard-back').onclick = renderWelcome;
  $('#wizard-next').onclick = renderAgentStep;

  let d = wizard.defaults;
  const started = Date.now();
  try {
    d = await invoke('setup_defaults');
    wizard.defaults = d;
  } catch {}
  // Keep the checklist readable instead of flashing past.
  await sleep(Math.max(0, 500 - (Date.now() - started)));
  if (!$('#check-name')) return;

  const runtimes = d.runtimes || d.environment?.agents || [];
  const found = runtimes.filter(r => r.installed || r.available);
  const ts = d.tailscale || d.environment?.tailscale || {};

  wizard.name = wizard.name || d.name || 'My computer';
  settleRow('name', 'ok', wizard.name);
  await sleep(220);

  settleRow(
    'agents',
    found.length ? 'ok' : 'warn',
    found.length
      ? `${found.map(r => r.name || agentName(r.id)).join(', ')}`
      : 'None found'
  );
  await sleep(220);

  settleRow(
    'network',
    'ok',
    ts.connected ? 'Local network · Tailscale' : 'Local network'
  );
  await sleep(220);

  settleRow(
    'port',
    'ok',
    d.free_port ? `${d.free_port}` : 'Automatic'
  );

  if (d.previous_setup_found) {
    $('.check-list').insertAdjacentHTML(
      'afterend',
      `<p class="wizard-note">${ICON.sync}Previous setup found — pairings are kept</p>`
    );
  }
  const next = $('#wizard-next');
  if (next) {
    next.disabled = false;
    next.focus();
  }
}

/* ---------- Step 2: Agent ---------- */

function agentName(id) {
  return AGENT_CATALOG.find(a => a.id === id)?.name || id;
}

function agentStatus(probe) {
  if (!probe || !(probe.installed || probe.available)) return ['', 'Not installed'];
  if (probe.ready) return ['ready', probe.version ? `Ready · ${probe.version}` : 'Ready'];
  if (probe.status === 'sign_in_required') return ['attention', 'Sign-in required'];
  return ['ready', 'Detected'];
}

function agentOption(agent, probe, selected) {
  const [tone, label] = agentStatus(probe);
  return `
    <label class="agent-tile ${selected ? 'selected' : ''} ${tone ? '' : 'missing'}" title="${esc(
      `${agent.name} · ${label}`
    )}">
      <input type="radio" name="runtime" value="${esc(agent.id)}" ${selected ? 'checked' : ''}>
      <span class="agent-tile-logo">${agentLogo(agent.id)}</span>
      <strong>${esc(agent.name)}</strong>
      <span class="status-dot ${tone || 'off'}"></span>
    </label>`;
}

function renderAgentStep() {
  enterOnboarding('Agent');
  const d = wizard.defaults;
  const runtimes = d.runtimes || d.environment?.agents || [];
  const probe = id => runtimes.find(r => r.id === id);
  const isFound = id => Boolean(probe(id)?.installed || probe(id)?.available);
  const found = AGENT_CATALOG.filter(a => isFound(a.id));
  const rest = AGENT_CATALOG.filter(a => !isFound(a.id));
  if (!wizard.runtime) wizard.runtime = d.runtime || found[0]?.id || 'codex';
  const restOpen = !found.length || rest.some(a => a.id === wizard.runtime);

  wizardPage('agent', {
    title: 'Choose your agent',
    body: `
      <div class="input-icon">
        ${ICON.computer}
        <input id="computer-name" maxlength="80" value="${esc(wizard.name)}" autocomplete="off" aria-label="Computer name" placeholder="Computer name">
      </div>
      <div class="agent-tiles" role="radiogroup" aria-label="Coding agent">
        ${found.map(a => agentOption(a, probe(a.id), a.id === wizard.runtime)).join('')}
      </div>
      ${
        rest.length
          ? `<details class="more-agents" ${restOpen ? 'open' : ''}>
              <summary>More agents</summary>
              <div class="agent-tiles">
                ${rest.map(a => agentOption(a, probe(a.id), a.id === wizard.runtime)).join('')}
              </div>
            </details>`
          : ''
      }`,
    footer: `
      <button type="button" class="quiet" id="wizard-back">Back</button>
      <button type="button" class="primary-btn" id="wizard-next"><span>Continue</span></button>`,
  });

  $('#content').querySelectorAll('input[name=runtime]').forEach(r => {
    r.onchange = () => {
      wizard.runtime = r.value;
      $('#content')
        .querySelectorAll('.agent-tile')
        .forEach(o => o.classList.toggle('selected', o.querySelector('input').checked));
    };
  });
  $('#computer-name').oninput = e => (wizard.name = e.target.value);
  $('#wizard-back').onclick = renderSystemCheck;
  $('#wizard-next').onclick = () => {
    const name = $('#computer-name').value.trim();
    if (!name) {
      notice('Name this computer.', true);
      $('#computer-name').focus();
      return;
    }
    wizard.name = name;
    renderProjectStep();
  };
}

/* ---------- Step 3: Project ---------- */

function renderProjectStep() {
  enterOnboarding('Project');
  const folderName = p => p.split(/[\\/]/).filter(Boolean).pop() || p;
  wizardPage('project', {
    title: 'Add a project',
    body: `
      <button type="button" class="folder-drop ${wizard.project ? 'chosen' : ''}" id="choose-folder">
        <span class="folder-drop-icon">${ICON.folder}</span>
        <span class="folder-drop-text">
          <strong>${wizard.project ? esc(folderName(wizard.project)) : 'Choose folder'}</strong>
          ${wizard.project ? `<span>${esc(wizard.project)}</span>` : ''}
        </span>
        <span class="folder-drop-action">${wizard.project ? 'Change' : 'Browse'}</span>
      </button>
      ${switchRow(
        'allow-edits',
        'Isolate remote changes',
        wizard.edits,
        'Tasks from other computers run in a separate Git worktree, so your working copy is never touched.'
      )}`,
    footer: `
      <button type="button" class="quiet" id="wizard-back">Back</button>
      <button type="button" class="primary-btn" id="wizard-next"><span>${
        wizard.project ? 'Continue' : 'Skip'
      }</span></button>`,
  });
  $('#choose-folder').onclick = async () => {
    try {
      const picked = await invoke('choose_project');
      if (picked) {
        wizard.project = picked;
        renderProjectStep();
      }
    } catch (e) {
      notice(String(e), true);
    }
  };
  $('#allow-edits').onchange = e => (wizard.edits = e.target.checked);
  $('#wizard-back').onclick = renderAgentStep;
  $('#wizard-next').onclick = renderInstallStep;
}

/* ---------- Step 4: Set up ---------- */

async function renderInstallStep() {
  enterOnboarding('Setting up');
  const agent = agentName(wizard.runtime);
  wizardPage('install', {
    title: 'Setting up',
    visual: progressRing(4),
    body: `
      <ul class="check-list">
        ${checkRow('identity', ICON.shield, 'Secure identity')}
        ${checkRow('service', ICON.computer, 'Background service')}
        ${checkRow('agent', ICON.agent, agent)}
        ${checkRow('login', ICON.menubar, 'Open at login')}
      </ul>
      <div id="install-error"></div>`,
    footer: `
      <button type="button" class="quiet" id="wizard-back" disabled>Back</button>
      <button type="button" class="primary-btn" id="wizard-next" disabled><span>Continue</span></button>`,
  });
  $('#wizard-back').onclick = renderProjectStep;
  $('#wizard-next').onclick = () => showPairingStep();
  ['service', 'agent', 'login'].forEach(id => queueRow(id));
  startRow('identity');

  const targetPath = wizard.defaults.path || localStorage.fabricDir || '';
  const binary = localStorage.fabricBinary || '';
  try {
    const r = await invoke('quick_setup', {
      input: {
        path: targetPath,
        binary,
        name: wizard.name || 'My computer',
        project: wizard.project,
        runtime: wizard.runtime,
        edits: wizard.edits,
      },
    });
    localStorage.fabricDir = r?.path || targetPath;
    status = r?.status || r;
    connected = true;
    wizard.installed = true;
    settleRow('identity', 'ok', status.peer_id ? `${String(status.peer_id).slice(0, 15)}…` : 'Created');
    startRow('service');
    await sleep(250);
    settleRow('service', 'ok', 'Running');
  } catch (e) {
    settleRow('identity', 'fail', 'Failed');
    settleRow('service', 'fail', 'Not started');
    $('#install-error').innerHTML = `
      <div class="wizard-error">
        ${ICON.fail}
        <span>${esc(String(e))}</span>
      </div>`;
    const back = $('#wizard-back'),
      next = $('#wizard-next');
    back.disabled = false;
    next.disabled = false;
    next.innerHTML = '<span>Try again</span>';
    next.onclick = renderInstallStep;
    return;
  }

  startRow('agent');
  try {
    await invoke('register_agent', { runtime: wizard.runtime, binary });
    settleRow('agent', 'ok', 'Connected');
  } catch (e) {
    settleRow('agent', 'warn', 'Skipped');
  }
  await sleep(180);

  startRow('login');
  try {
    await invoke('login_start', { enabled: true, binary });
    settleRow('login', 'ok', 'Enabled');
  } catch {
    settleRow('login', 'warn', 'Skipped');
  }

  setRing(4, 4, 'done');
  const next = $('#wizard-next');
  if ($('#wizard-back')) $('#wizard-back').style.visibility = 'hidden';
  if (next) {
    next.disabled = false;
    next.focus();
  }
}

/* ---------- Step 6: Done ---------- */

function renderDoneStep() {
  clearInterval(pairPollTimer);
  enterOnboarding('All set');
  const paired = (globalThis.peers || []).length;
  const project = wizard.project ? wizard.project.split(/[\\/]/).filter(Boolean).pop() : '—';
  const tile = (icon, value, label) =>
    `<div class="stat-tile"><span class="stat-icon">${icon}</span><strong>${esc(
      value
    )}</strong><span>${esc(label)}</span></div>`;
  $('#content').innerHTML = `
    <div class="welcome done fade-in">
      <div class="done-check" aria-hidden="true">
        <svg viewBox="0 0 52 52"><circle cx="26" cy="26" r="23" pathLength="100"/><path d="M16 27l7 7 14-15" pathLength="100"/></svg>
      </div>
      <h1 class="welcome-title">You're all set</h1>
      <div class="stat-row">
        ${tile(agentLogo(wizard.runtime), agentName(wizard.runtime) || '—', 'Agent')}
        ${tile(ICON.folder, project, 'Project')}
        ${tile(ICON.link, String(paired), paired === 1 ? 'Computer' : 'Computers')}
      </div>
      <button type="button" class="primary-btn large" id="open-workspace">
        <span>Open Workspace</span>${ICON.arrow}
      </button>
      <p class="hint">${ICON.menubar}Keeps running in the menu bar</p>
    </div>`;
  $('#open-workspace').onclick = () => finishPairing();
  $('#open-workspace').focus();
}

function renderReadinessChecklist(readiness) {
  if (!readiness || !Array.isArray(readiness.checks) || !readiness.checks.length) return '';
  return `
    <div class="env-summary compact">
      ${readiness.checks
        .map(
          c => `
        <div class="env-row">
          <span class="env-key">${c.ok ? '✓' : '•'} ${esc(c.label)}</span>
          <strong class="env-val">${esc(c.detail)}</strong>
        </div>`
        )
        .join('')}
      ${
        readiness.next_action
          ? `<div class="env-row"><span class="env-key">Tip</span><strong class="env-val">${esc(
              readiness.next_action
            )}</strong></div>`
          : ''
      }
    </div>`;
}


/* ---------- Step 5: Pair (also opened from the workspace) ---------- */

function pairingBody(shortCode, localCode, readiness) {
  return `
    <div class="radar" id="pair-radar" data-state="scan" aria-hidden="true">
      <span class="radar-wave"></span><span class="radar-wave"></span>
      <span class="radar-link"></span>
      <span class="radar-node self">${ICON.computer}</span>
      <span class="radar-node peer">${ICON.computer}</span>
    </div>
    <p id="pair-live-status" class="radar-status">Searching</p>

    <div id="readiness-container">${renderReadinessChecklist(readiness)}</div>
    <div id="pair-requests" class="stack"></div>
    <div id="nearby-devices" class="device-tiles"></div>

    <details class="manual-pair">
      <summary>Use a code</summary>
      <div class="stack">
        ${
          shortCode
            ? `<div class="code-display">
                <span class="code-label">This computer</span>
                <strong id="short-pair-code-text">${esc(shortCode)}</strong>
                <input id="short-pair-code" type="hidden" value="${esc(shortCode)}">
                ${iconBtn('copy', 'Copy code', 'id="copy-short-code"')}
              </div>`
            : ''
        }
        <div class="code-row">
          <input id="remote-short-code" placeholder="Other computer's code" aria-label="Other computer's code">
          <button type="button" class="quiet" id="connect-short-code">Connect</button>
        </div>
        <details class="manual-pair nested">
          <summary>Full code</summary>
          <div class="stack">
            <div class="code-row">
              <input id="my-pair-code" readonly value="${esc(localCode)}" aria-label="This computer's full code">
              <button type="button" class="quiet" id="copy-code">Copy</button>
            </div>
            <div class="code-row">
              <input id="remote-pair-code" placeholder="FABRIC3-…" aria-label="Other computer's full code">
              <button type="button" class="quiet" id="connect-code">Connect</button>
            </div>
          </div>
        </details>
      </div>
    </details>`;
}

async function showPairingStep() {
  const inWizard = document.body.classList.contains('onboarding-mode');
  delete document.querySelector('#content')?.dataset.activitySignature;
  let localCode = '';
  let shortCode = '';
  let readiness = null;

  try {
    const invite = await fabric('pairing_invite');
    localCode = invite.code || '';
    shortCode = invite.compact_code || invite.short_code || '';
  } catch {}
  try {
    pairSnapshot = await fabric('pairing_list');
    readiness = pairSnapshot.readiness || null;
  } catch {}

  if (inWizard) {
    enterOnboarding('Pair');
    wizardPage('pair', {
      title: 'Pair a computer',
      body: pairingBody(shortCode, localCode, readiness),
      footer: `
        <span></span>
        <button type="button" class="primary-btn" id="pair-continue"><span>Skip for now</span></button>`,
    });
    $('#pair-continue').onclick = renderDoneStep;
  } else {
    page = 'Pair';
    nav();
    if ($('#title')) $('#title').textContent = 'Pair a computer';
    $('#content').innerHTML = `
      <div class="workspace-stack fade-in">
        <button type="button" class="link-btn back-link" id="pair-back">${ICON.back}Workspace</button>
        <section class="minimal-card pair-panel">
          ${pairingBody(shortCode, localCode, readiness)}
        </section>
      </div>`;
    $('#pair-back').onclick = () => finishPairing();
  }

  if ($('#copy-short-code')) {
    $('#copy-short-code').onclick = async () => {
      await navigator.clipboard?.writeText($('#short-pair-code').value);
      notice('Pairing code copied.');
    };
  }
  $('#copy-code').onclick = async () => {
    await navigator.clipboard?.writeText($('#my-pair-code').value);
    notice('Connection code copied.');
  };
  const connectWith = async args => {
    try {
      await fabric('pairing_connect', args);
      notice('Pairing request sent. Confirm the 3-word phrase on both screens.');
      await refreshPairingStatus();
    } catch (e) {
      notice(String(e), true);
    }
  };
  $('#connect-short-code').onclick = () => {
    const code = $('#remote-short-code').value.trim();
    if (code) connectWith({ short_code: code });
  };
  $('#connect-code').onclick = () => {
    const code = $('#remote-pair-code').value.trim();
    if (code) connectWith({ code });
  };

  await refreshPairingStatus();
  clearInterval(pairPollTimer);
  pairPollTimer = setInterval(refreshPairingStatus, 1800);
}

async function refreshPairingStatus() {
  if (!$('#pair-live-status')) return;
  try {
    const fetchPair =
      typeof fabric === 'function' ? fabric('pairing_list') : Promise.resolve({});
    const [nextStatus, nextPeers, nextPair] = await Promise.all([
      rpc({ op: 'status' }),
      rpc({ op: 'peers' }),
      fetchPair.catch(() => ({})),
    ]);
    globalThis.status = nextStatus;
    globalThis.peers = nextPeers;
    pairSnapshot = nextPair || {};
    $('#connection').textContent = nextStatus.name || 'Ready';
    $('#connection').className = 'dot online';
    if (pairSnapshot.readiness && $('#readiness-container')) {
      $('#readiness-container').innerHTML = renderReadinessChecklist(pairSnapshot.readiness);
    }
    renderPairingLists();
  } catch (e) {
    $('#connection').textContent = 'Local service unavailable';
    $('#connection').className = 'dot';
    $('#pair-live-status').textContent = String(e);
  }
}

function getSelectedAllowanceProjects(container) {
  return Array.from(
    container.querySelectorAll('input[name="allow-project"]:checked')
  ).map(el => el.value);
}

function renderProjectCheckboxes() {
  const localProjects =
    pairSnapshot.local_projects ||
    (pairSnapshot.environment && pairSnapshot.environment.projects) ||
    [];
  if (!localProjects.length) return '';
  return `
    <div class="stack project-allow">
      <span class="meta">Allow access to</span>
      ${localProjects
        .map(
          alias => `
        <label class="toggle-row">
          <input type="checkbox" name="allow-project" value="${esc(alias)}" checked>
          <span>${esc(alias)}</span>
        </label>`
        )
        .join('')}
    </div>`;
}

function renderPairingLists() {
  const statusEl = $('#pair-live-status');
  if (!statusEl) return;

  const peerList = globalThis.peers || [];
  const connectedPeers = peerList.filter(p => p.connected);
  const waiting = (pairSnapshot.requests || []).some(
    r => !['paired', 'declined', 'expired'].includes(r.state)
  );
  if (connectedPeers.length) {
    statusEl.textContent = `Connected · ${connectedPeers.map(p => p.name).join(', ')}`;
  } else if (peerList.length) {
    statusEl.textContent = `Paired · ${peerList.map(p => p.name).join(', ')}`;
  } else {
    statusEl.textContent = waiting ? 'Confirm the phrase' : 'Searching';
  }
  const radar = $('#pair-radar');
  if (radar) radar.dataset.state = connectedPeers.length ? 'live' : waiting ? 'waiting' : 'scan';

  const continueLabel = $('#pair-continue span');
  if (continueLabel) continueLabel.textContent = peerList.length ? 'Continue' : 'Skip for now';

  const reqEl = $('#pair-requests');
  const devEl = $('#nearby-devices');
  if (!reqEl || !devEl) return;

  const requests = (pairSnapshot.requests || []).filter(
    r => !['paired', 'declined', 'expired'].includes(r.state)
  );
  document.body.classList.toggle('has-pair-request', requests.length > 0);
  reqEl.innerHTML = requests
    .map(
      r => `
      <div class="consent-card">
        <h3>${ICON.computer}${esc(r.name || r.from?.name || 'Computer')}</h3>
        <p>Matches the other screen?</p>
        <div class="verification-code">${esc(
          r.verification_phrase || r.verification || r.verification_code
        )}</div>
        ${r.approved_here ? '' : renderProjectCheckboxes()}
        ${
          r.approved_here
            ? `<p class="meta waiting"><span class="spinner"></span>Waiting for ${esc(
                r.name || 'the other computer'
              )}</p>`
            : `<div class="consent-actions">
                <button type="button" class="primary-btn" data-approve="${esc(
                  r.id
                )}" data-digest="${esc(r.digest || '')}">Confirm</button>
                <button type="button" class="quiet" data-reject="${esc(
                  r.id
                )}" data-digest="${esc(r.digest || '')}">Decline</button>
              </div>`
        }
      </div>`
    )
    .join('');

  const discovered = pairSnapshot.nearby || pairSnapshot.discovered || [];
  const pendingIds = new Set(requests.map(r => r.peer_id || r.from?.id).filter(Boolean));
  devEl.innerHTML = discovered
    .map(d => {
      const id = d.id || d.card?.id || '';
      const name = d.name || d.card?.name || 'Computer';
      const alreadyPaired = d.Paired || peerList.some(p => p.id === id);
      const via = d.source === 'tailscale' ? 'Tailscale' : 'Local';
      return `
        <div class="device-tile ${alreadyPaired ? 'paired' : ''}">
          <span class="device-icon">${ICON.computer}</span>
          <span class="device-text">
            <strong>${esc(name)}</strong>
            <span class="tag">${via}</span>
          </span>
          ${
            alreadyPaired
              ? `<span class="paired-check" title="Paired">${ICON.check}</span>`
              : pendingIds.has(id)
              ? `<span class="spinner"></span>`
              : `<button type="button" class="primary-btn small" data-request="${esc(id)}">Pair</button>`
          }
        </div>`;
    })
    .join('');

  reqEl.querySelectorAll('[data-approve]').forEach(b => {
    b.onclick = async () => {
      b.disabled = true;
      try {
        const card = b.closest('.consent-card');
        const projects = card ? getSelectedAllowanceProjects(card) : [];
        await fabric('pairing_decide', {
          id: b.dataset.approve,
          digest: b.dataset.digest,
          decision: 'approve',
          verified: true,
          projects,
        });
        await refreshPairingStatus();
      } catch (e) {
        notice(String(e), true);
        b.disabled = false;
      }
    };
  });
  reqEl.querySelectorAll('[data-reject]').forEach(b => {
    b.onclick = async () => {
      await fabric('pairing_decide', {
        id: b.dataset.reject,
        digest: b.dataset.digest,
        decision: 'deny',
      });
      await refreshPairingStatus();
    };
  });
  devEl.querySelectorAll('[data-request]').forEach(b => {
    b.onclick = async () => {
      b.disabled = true;
      b.innerHTML = '<span class="spinner"></span>';
      try {
        await fabric('pairing_connect', { peer_id: b.dataset.request });
        await refreshPairingStatus();
      } catch (e) {
        notice(String(e), true);
        b.disabled = false;
        b.textContent = 'Pair';
      }
    };
  });
}

async function finishPairing() {
  clearInterval(pairPollTimer);
  document.body.classList.remove('onboarding-mode');
  document.body.classList.remove('has-pair-request');
  page = 'Activity';
  await refresh();
  render();
}

async function pairDevices() {
  await showPairingStep();
}

boot();
