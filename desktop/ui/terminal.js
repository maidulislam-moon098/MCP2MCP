'use strict';

let activeTerminalId = '',
  terminalPeer = '',
  terminalCursor = 0,
  terminalMountId = '',
  terminalPoll = null,
  xterm = null,
  fitAddon = null;

function terminalHostLabel(session) {
  const host = session.host || session.peer || '';
  if (!host || host === status.peer_id || host === 'local') {
    return status.name || 'This Mac';
  }
  const found = (peers || []).find(p => p.id === host || p.name === host);
  return found ? found.name : host;
}

function terminalStatus(session) {
  return session.state || session.status || 'running';
}

function terminalKey(session) {
  return `${session.host || session.peer || 'local'}:${session.id}`;
}

function selectedTerminal(list) {
  return (
    list.find(t => t.id === activeTerminalId) ||
    list.find(t => ['starting', 'running', 'connecting'].includes(terminalStatus(t))) ||
    list[0]
  );
}

function renderSessions() {
  const list = overview.terminals || [],
    current = selectedTerminal(list);
  if (current) {
    activeTerminalId = current.id;
    terminalPeer = current.host || current.peer || '';
  } else {
    activeTerminalId = '';
    terminalPeer = '';
  }

  const key = current ? terminalKey(current) : '';
  const signature = JSON.stringify(
    list.map(t => [t.host || t.peer, t.id, t.project, t.runtime, terminalStatus(t)])
  );
  const existing = $('#session-shell');

  if (!existing || existing.dataset.key !== key) {
    disposeTerminalView();
    const curState = current ? terminalStatus(current) : '';
    const isLive = ['starting', 'running', 'connecting'].includes(curState);
    $('#content').innerHTML = `
      <div id="session-shell" class="terminal-workspace fade-in" data-key="${esc(key)}">
        <div class="terminal-header-bar">
          <div id="session-tabs" class="session-tabs"></div>
          <div class="session-controls">
            ${current ? `<button class="quiet small" id="start-session">${PLUS}New</button>` : ''}
            ${
              current
                ? `<button class="quiet small" id="stop-session" ${
                    !isLive ? 'disabled' : ''
                  }>Stop</button>`
                : ''
            }
          </div>
        </div>
        ${
          current
            ? `<div class="terminal-card">
                <div class="terminal-bar">
                  <div class="with-icon">
                    ${typeof agentLogo === 'function' ? agentLogo(current.runtime) : ''}
                    <strong>${esc(terminalHostLabel(current))} / ${esc(current.project)}</strong>
                    <span class="meta">${esc(agentMeta(current.runtime).name)}</span>
                  </div>
                  <div class="row">
                    ${badge(curState)}
                  </div>
                </div>
                <div id="terminal-host" class="terminal-host"></div>
              </div>`
            : emptyState('terminal', 'No terminals', `<button class="primary-btn small" id="start-empty">${PLUS}New terminal</button>`)
        }
      </div>`;
    if ($('#start-session')) $('#start-session').onclick = () => act(terminalForm);
    if ($('#start-empty')) $('#start-empty').onclick = () => act(terminalForm);
    if ($('#stop-session') && current) {
      $('#stop-session').onclick = () =>
        act(() => fabric('terminal_close', { session_id: current.id }));
    }
    if (current) mountTerminal(current);
  }

  const tabs = $('#session-tabs');
  if (tabs && tabs.dataset.signature !== signature) {
    tabs.dataset.signature = signature;
    tabs.innerHTML = list
      .map(
        t => `
      <button class="session-tab ${
        t.id === activeTerminalId ? 'selected' : ''
      }" data-session="${esc(t.id)}" data-peer="${esc(t.host || t.peer || '')}">
        ${typeof agentLogo === 'function' ? agentLogo(t.runtime) : ''}
        <span>${esc(terminalHostLabel(t))}/${esc(t.project)}</span>
        ${badge(terminalStatus(t))}
      </button>`
      )
      .join('');
    tabs.querySelectorAll('[data-session]').forEach(b => {
      b.onclick = () => {
        activeTerminalId = b.dataset.session;
        terminalPeer = b.dataset.peer;
        renderSessions();
      };
    });
  }
}

function disposeTerminalView() {
  if (terminalPoll) clearInterval(terminalPoll);
  terminalPoll = null;
  terminalMountId = '';
  terminalCursor = 0;
  if (xterm) xterm.dispose();
  xterm = null;
  fitAddon = null;
}

function mountTerminal(session) {
  const host = $('#terminal-host');
  if (!host || !window.Terminal) return;
  terminalMountId = terminalKey(session);
  terminalCursor = 0;
  xterm = new window.Terminal({
    cursorBlink: true,
    fontFamily:
      'ui-monospace, SFMono-Regular, "SF Mono", Menlo, JetBrains Mono, Consolas, monospace',
    fontSize: 12.5,
    lineHeight: 1.4,
    scrollback: 5000,
    theme: {
      background: '#0c0c0e',
      foreground: '#e4e4e7',
      cursor: '#e4e4e7',
      cursorAccent: '#0c0c0e',
      selectionBackground: 'rgba(255, 255, 255, 0.16)',
      black: '#18181b',
      red: '#f87171',
      green: '#4ade80',
      yellow: '#facc15',
      blue: '#60a5fa',
      magenta: '#c084fc',
      cyan: '#22d3ee',
      white: '#e4e4e7',
      brightBlack: '#52525b',
    },
  });
  if (window.FitAddon?.FitAddon) {
    fitAddon = new window.FitAddon.FitAddon();
    xterm.loadAddon(fitAddon);
  }
  xterm.open(host);
  fitTerminal(session);
  xterm.focus();
  xterm.onData(data => {
    const inputId =
      typeof crypto !== 'undefined' && crypto.randomUUID
        ? crypto.randomUUID()
        : '00000000-0000-4000-8000-' + String(Date.now()).padStart(12, '0').slice(-12);
    fabric('terminal_input', {
      session_id: session.id,
      input_id: inputId,
      data: toBase64(data),
    }).catch(e => notice(String(e), true));
  });
  window.onresize = () => fitTerminal(session);
  pollTerminal(session);
  terminalPoll = setInterval(() => pollTerminal(session), 220);
}

function fitTerminal(session) {
  if (!xterm || !fitAddon || page !== 'Sessions') return;
  try {
    fitAddon.fit();
    fabric('terminal_resize', {
      session_id: session.id,
      cols: xterm.cols,
      rows: xterm.rows,
    }).catch(() => {});
  } catch {}
}

async function pollTerminal(session) {
  if (page !== 'Sessions' || terminalMountId !== terminalKey(session) || !xterm) return;
  try {
    const out = await fabric('terminal_read', {
      session_id: session.id,
      after: terminalCursor,
    });
    if (out.truncated && terminalCursor < out.start) xterm.reset();
    const b64 = out.data || out.data_base64;
    if (b64) xterm.write(fromBase64(b64));
    terminalCursor = out.cursor ?? out.next ?? terminalCursor;
    const stop = $('#stop-session');
    if (stop && out.session) {
      stop.disabled = !['starting', 'running', 'connecting'].includes(terminalStatus(out.session));
    }
  } catch {}
}

function toBase64(text) {
  const bytes = new TextEncoder().encode(text);
  let binary = '';
  bytes.forEach(b => (binary += String.fromCharCode(b)));
  return btoa(binary);
}

function fromBase64(encoded) {
  const binary = atob(encoded),
    out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i);
  return out;
}

async function terminalForm() {
  const cfg = await fabric('config_get');
  const localName = status.name || 'This computer';
  const computers = [['local', `${localName} (this computer)`]].concat(
    peers.map(p => [p.name, `${p.name}${p.connected ? '' : ' — offline'}`])
  );
  const projectsFor = target =>
    target === 'local'
      ? Object.keys(cfg.projects || {})
      : ((overview.cards || []).find(c => c.name === target)?.projects || []).map(p => p.alias);

  modal(
    'New terminal',
    choose('peer', 'Computer', computers) +
      `<label class="field-row"><span>Project</span><select name="project" id="terminal-project"></select></label>
       <p class="sheet-note" id="terminal-project-hint" hidden></p>` +
      input('prompt', 'First instruction (optional)', 'textarea'),
    async f => {
      const peer = f.get('peer'),
        project = f.get('project');
      if (!project) throw new Error('Choose a project for this terminal.');
      const created = await fabric('terminal_open', {
        peer: peer === 'local' ? 'local' : peer,
        project,
        objective: f.get('prompt') || '',
        cols: xterm?.cols || 100,
        rows: xterm?.rows || 30,
      });
      const nextTerminals = await fabric('terminal_list').catch(() => []);
      overview.terminals = Array.isArray(nextTerminals) ? nextTerminals : [created];
      activeTerminalId = created.id;
      terminalPeer = created.host || created.peer || '';
      page = 'Sessions';
      render();
    },
    'Open terminal'
  );

  const peerSelect = $('#dialog-form [name=peer]');
  const fillProjects = () => {
    const list = projectsFor(peerSelect.value);
    $('#terminal-project').innerHTML = list
      .map(a => `<option value="${esc(a)}">${esc(a)}</option>`)
      .join('');
    $('#terminal-project').disabled = !list.length;
    const hint = $('#terminal-project-hint');
    hint.hidden = list.length > 0;
    hint.textContent =
      peerSelect.value === 'local'
        ? 'No projects yet — add one in Settings.'
        : 'This computer hasn’t shared any projects with you.';
  };
  peerSelect.onchange = fillProjects;
  fillProjects();
}
