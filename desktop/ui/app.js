'use strict';

const $ = s => document.querySelector(s),
  esc = s =>
    String(s ?? '').replace(
      /[&<>"']/g,
      c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]
    );

// macOS windows are transparent with system vibrancy behind (tauri.macos.conf.json).
if (window.__TAURI__ && /Mac/.test(navigator.platform)) {
  document.documentElement.classList.add('native-glass');
}

const invoke = (cmd, args = {}) =>
  window.__TAURI__?.core.invoke(cmd, args) ??
  Promise.reject('Run this UI through the mcp2mcp desktop application.');

const rpc = command => invoke('rpc', { command }),
  fabric = (action, args = {}) => rpc({ op: 'fabric', action, args });

let page = 'Activity',
  connected = false,
  overview = {},
  tasks = [],
  peers = [],
  status = {},
  busy = false;

const AGENT_CATALOG = [
  { id: 'codex', name: 'Codex', vendor: 'OpenAI' },
  { id: 'claude', name: 'Claude Code', vendor: 'Anthropic' },
  { id: 'opencode', name: 'OpenCode', vendor: 'SST' },
  { id: 'cursor', name: 'Cursor', vendor: 'Anysphere' },
  { id: 'gemini', name: 'Gemini CLI', vendor: 'Google' },
  { id: 'aider', name: 'Aider', vendor: 'Aider' },
  { id: 'goose', name: 'Goose', vendor: 'Block' },
  { id: 'windsurf', name: 'Windsurf', vendor: 'Codeium' },
  { id: 'copilot', name: 'GitHub Copilot', vendor: 'GitHub' },
];

function agentMeta(id) {
  return (
    AGENT_CATALOG.find(a => a.id === id) || {
      id: id || 'codex',
      name: id ? id.charAt(0).toUpperCase() + id.slice(1) : 'Codex',
      vendor: 'Agent',
    }
  );
}

/* Coding-agent marks. Brand logos are from Simple Icons 15.0.0 (CC0,
   https://simpleicons.org); agents without one use a drawn glyph. */
const AGENT_BRAND = {
  codex: { color: 'currentColor', d: 'M22.2819 9.8211a5.9847 5.9847 0 0 0-.5157-4.9108 6.0462 6.0462 0 0 0-6.5098-2.9A6.0651 6.0651 0 0 0 4.9807 4.1818a5.9847 5.9847 0 0 0-3.9977 2.9 6.0462 6.0462 0 0 0 .7427 7.0966 5.98 5.98 0 0 0 .511 4.9107 6.051 6.051 0 0 0 6.5146 2.9001A5.9847 5.9847 0 0 0 13.2599 24a6.0557 6.0557 0 0 0 5.7718-4.2058 5.9894 5.9894 0 0 0 3.9977-2.9001 6.0557 6.0557 0 0 0-.7475-7.0729zm-9.022 12.6081a4.4755 4.4755 0 0 1-2.8764-1.0408l.1419-.0804 4.7783-2.7582a.7948.7948 0 0 0 .3927-.6813v-6.7369l2.02 1.1686a.071.071 0 0 1 .038.052v5.5826a4.504 4.504 0 0 1-4.4945 4.4944zm-9.6607-4.1254a4.4708 4.4708 0 0 1-.5346-3.0137l.142.0852 4.783 2.7582a.7712.7712 0 0 0 .7806 0l5.8428-3.3685v2.3324a.0804.0804 0 0 1-.0332.0615L9.74 19.9502a4.4992 4.4992 0 0 1-6.1408-1.6464zM2.3408 7.8956a4.485 4.485 0 0 1 2.3655-1.9728V11.6a.7664.7664 0 0 0 .3879.6765l5.8144 3.3543-2.0201 1.1685a.0757.0757 0 0 1-.071 0l-4.8303-2.7865A4.504 4.504 0 0 1 2.3408 7.872zm16.5963 3.8558L13.1038 8.364 15.1192 7.2a.0757.0757 0 0 1 .071 0l4.8303 2.7913a4.4944 4.4944 0 0 1-.6765 8.1042v-5.6772a.79.79 0 0 0-.407-.667zm2.0107-3.0231l-.142-.0852-4.7735-2.7818a.7759.7759 0 0 0-.7854 0L9.409 9.2297V6.8974a.0662.0662 0 0 1 .0284-.0615l4.8303-2.7866a4.4992 4.4992 0 0 1 6.6802 4.66zM8.3065 12.863l-2.02-1.1638a.0804.0804 0 0 1-.038-.0567V6.0742a4.4992 4.4992 0 0 1 7.3757-3.4537l-.142.0805L8.704 5.459a.7948.7948 0 0 0-.3927.6813zm1.0976-2.3654l2.602-1.4998 2.6069 1.4998v2.9994l-2.5974 1.4997-2.6067-1.4997Z' },
  claude: { color: '#D97757', d: 'm4.7144 15.9555 4.7174-2.6471.079-.2307-.079-.1275h-.2307l-.7893-.0486-2.6956-.0729-2.3375-.0971-2.2646-.1214-.5707-.1215-.5343-.7042.0546-.3522.4797-.3218.686.0608 1.5179.1032 2.2767.1578 1.6514.0972 2.4468.255h.3886l.0546-.1579-.1336-.0971-.1032-.0972L6.973 9.8356l-2.55-1.6879-1.3356-.9714-.7225-.4918-.3643-.4614-.1578-1.0078.6557-.7225.8803.0607.2246.0607.8925.686 1.9064 1.4754 2.4893 1.8336.3643.3035.1457-.1032.0182-.0728-.164-.2733-1.3539-2.4467-1.445-2.4893-.6435-1.032-.17-.6194c-.0607-.255-.1032-.4674-.1032-.7285L6.287.1335 6.6997 0l.9957.1336.419.3642.6192 1.4147 1.0018 2.2282 1.5543 3.0296.4553.8985.2429.8318.091.255h.1579v-.1457l.1275-1.706.2368-2.0947.2307-2.6957.0789-.7589.3764-.9107.7468-.4918.5828.2793.4797.686-.0668.4433-.2853 1.8517-.5586 2.9021-.3643 1.9429h.2125l.2429-.2429.9835-1.3053 1.6514-2.0643.7286-.8196.85-.9046.5464-.4311h1.0321l.759 1.1293-.34 1.1657-1.0625 1.3478-.8804 1.1414-1.2628 1.7-.7893 1.36.0729.1093.1882-.0183 2.8535-.607 1.5421-.2794 1.8396-.3157.8318.3886.091.3946-.3278.8075-1.967.4857-2.3072.4614-3.4364.8136-.0425.0304.0486.0607 1.5482.1457.6618.0364h1.621l3.0175.2247.7892.522.4736.6376-.079.4857-1.2142.6193-1.6393-.3886-3.825-.9107-1.3113-.3279h-.1822v.1093l1.0929 1.0686 2.0035 1.8092 2.5075 2.3314.1275.5768-.3218.4554-.34-.0486-2.2039-1.6575-.85-.7468-1.9246-1.621h-.1275v.17l.4432.6496 2.3436 3.5214.1214 1.0807-.17.3521-.6071.2125-.6679-.1214-1.3721-1.9246L14.38 17.959l-1.1414-1.9428-.1397.079-.674 7.2552-.3156.3703-.7286.2793-.6071-.4614-.3218-.7468.3218-1.4753.3886-1.9246.3157-1.53.2853-1.9004.17-.6314-.0121-.0425-.1397.0182-1.4328 1.9672-2.1796 2.9446-1.7243 1.8456-.4128.164-.7164-.3704.0667-.6618.4008-.5889 2.386-3.0357 1.4389-1.882.929-1.0868-.0062-.1579h-.0546l-6.3385 4.1164-1.1293.1457-.4857-.4554.0608-.7467.2307-.2429 1.9064-1.3114Z' },
  gemini: { color: '#8E75B2', d: 'M11.04 19.32Q12 21.51 12 24q0-2.49.93-4.68.96-2.19 2.58-3.81t3.81-2.55Q21.51 12 24 12q-2.49 0-4.68-.93a12.3 12.3 0 0 1-3.81-2.58 12.3 12.3 0 0 1-2.58-3.81Q12 2.49 12 0q0 2.49-.96 4.68-.93 2.19-2.55 3.81a12.3 12.3 0 0 1-3.81 2.58Q2.49 12 0 12q2.49 0 4.68.96 2.19.93 3.81 2.55t2.55 3.81' },
  copilot: { color: 'currentColor', d: 'M23.922 16.997C23.061 18.492 18.063 22.02 12 22.02 5.937 22.02.939 18.492.078 16.997A.641.641 0 0 1 0 16.741v-2.869a.883.883 0 0 1 .053-.22c.372-.935 1.347-2.292 2.605-2.656.167-.429.414-1.055.644-1.517a10.098 10.098 0 0 1-.052-1.086c0-1.331.282-2.499 1.132-3.368.397-.406.89-.717 1.474-.952C7.255 2.937 9.248 1.98 11.978 1.98c2.731 0 4.767.957 6.166 2.093.584.235 1.077.546 1.474.952.85.869 1.132 2.037 1.132 3.368 0 .368-.014.733-.052 1.086.23.462.477 1.088.644 1.517 1.258.364 2.233 1.721 2.605 2.656a.841.841 0 0 1 .053.22v2.869a.641.641 0 0 1-.078.256Zm-11.75-5.992h-.344a4.359 4.359 0 0 1-.355.508c-.77.947-1.918 1.492-3.508 1.492-1.725 0-2.989-.359-3.782-1.259a2.137 2.137 0 0 1-.085-.104L4 11.746v6.585c1.435.779 4.514 2.179 8 2.179 3.486 0 6.565-1.4 8-2.179v-6.585l-.098-.104s-.033.045-.085.104c-.793.9-2.057 1.259-3.782 1.259-1.59 0-2.738-.545-3.508-1.492a4.359 4.359 0 0 1-.355-.508Zm2.328 3.25c.549 0 1 .451 1 1v2c0 .549-.451 1-1 1-.549 0-1-.451-1-1v-2c0-.549.451-1 1-1Zm-5 0c.549 0 1 .451 1 1v2c0 .549-.451 1-1 1-.549 0-1-.451-1-1v-2c0-.549.451-1 1-1Zm3.313-6.185c.136 1.057.403 1.913.878 2.497.442.544 1.134.938 2.344.938 1.573 0 2.292-.337 2.657-.751.384-.435.558-1.15.558-2.361 0-1.14-.243-1.847-.705-2.319-.477-.488-1.319-.862-2.824-1.025-1.487-.161-2.192.138-2.533.529-.269.307-.437.808-.438 1.578v.021c0 .265.021.562.063.893Zm-1.626 0c.042-.331.063-.628.063-.894v-.02c-.001-.77-.169-1.271-.438-1.578-.341-.391-1.046-.69-2.533-.529-1.505.163-2.347.537-2.824 1.025-.462.472-.705 1.179-.705 2.319 0 1.211.175 1.926.558 2.361.365.414 1.084.751 2.657.751 1.21 0 1.902-.394 2.344-.938.475-.584.742-1.44.878-2.497Z' },
  windsurf: { color: 'currentColor', d: 'M23.55 5.067c-1.2038-.002-2.1806.973-2.1806 2.1765v4.8676c0 .972-.8035 1.7594-1.7597 1.7594-.568 0-1.1352-.286-1.4718-.7659l-4.9713-7.1003c-.4125-.5896-1.0837-.941-1.8103-.941-1.1334 0-2.1533.9635-2.1533 2.153v4.8957c0 .972-.7969 1.7594-1.7596 1.7594-.57 0-1.1363-.286-1.4728-.7658L.4076 5.1598C.2822 4.9798 0 5.0688 0 5.2882v4.2452c0 .2147.0656.4228.1884.599l5.4748 7.8183c.3234.462.8006.8052 1.3509.9298 1.3771.313 2.6446-.747 2.6446-2.0977v-4.893c0-.972.7875-1.7593 1.7596-1.7593h.003a1.798 1.798 0 0 1 1.4718.7658l4.9723 7.0994c.4135.5905 1.05.941 1.8093.941 1.1587 0 2.1515-.9645 2.1515-2.153v-4.8948c0-.972.7875-1.7594 1.7596-1.7594h.194a.22.22 0 0 0 .2204-.2202v-4.622a.22.22 0 0 0-.2203-.2203Z' },
};

function agentLogo(id) {
  const key = (id || '').toLowerCase();
  const brand = AGENT_BRAND[key];
  if (brand) {
    return `<svg class="agent-svg ${key}" viewBox="0 0 24 24" role="img" aria-label="${esc(
      agentName(key)
    )}"><path fill="${brand.color}" d="${brand.d}"/></svg>`;
  }
  switch (key) {
    case 'opencode':
      return `<svg class="agent-svg opencode" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="7 8 3 12 7 16"/><polyline points="17 8 21 12 17 16"/><line x1="14" y1="4" x2="10" y2="20"/></svg>`;
    case 'cursor':
      return `<svg class="agent-svg cursor" viewBox="0 0 24 24" fill="currentColor"><path d="M11.9 1.5 2.8 6.75v10.5l9.1 5.25 9.1-5.25V6.75L11.9 1.5Zm0 2.3 7.1 4.1-7.1 12.3V12L4.8 7.9l7.1-4.1Z"/></svg>`;
    case 'aider':
      return `<svg class="agent-svg aider" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="3"/><path d="m8 10 3 2-3 2"/><line x1="13" y1="14" x2="16" y2="14"/></svg>`;
    case 'goose':
      return `<svg class="agent-svg goose" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3l8 4.5v9L12 21l-8-4.5v-9L12 3z"/><path d="M12 12l8-4.5M12 12v9M12 12L4 7.5"/></svg>`;
    default:
      return `<svg class="agent-svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><polyline points="5 8 9 12 5 16"/><line x1="12" y1="16" x2="19" y2="16"/></svg>`;
  }
}

const navTabs = [
  [
    'Activity',
    'Workspace',
    `<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="7" height="9" rx="1.5"/><rect x="14" y="3" width="7" height="5" rx="1.5"/><rect x="14" y="12" width="7" height="9" rx="1.5"/><rect x="3" y="16" width="7" height="5" rx="1.5"/></svg>`,
  ],
  [
    'Sessions',
    'Terminals',
    `<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="4 17 10 11 4 5"/><line x1="12" y1="19" x2="20" y2="19"/></svg>`,
  ],
  [
    'Settings',
    'Settings',
    `<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.26.604.852.997 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"/></svg>`,
  ],
];

const PLUS = `<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><line x1="12" y1="5" x2="12" y2="19"/><line x1="5" y1="12" x2="19" y2="12"/></svg>`;

const ICON = {
  check: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><polyline points="5 12.5 10 17 19 7.5"/></svg>`,
  warn: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round"><line x1="12" y1="7" x2="12" y2="13"/><line x1="12" y1="17" x2="12" y2="17.01"/></svg>`,
  fail: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round"><line x1="7" y1="7" x2="17" y2="17"/><line x1="17" y1="7" x2="7" y2="17"/></svg>`,
  computer: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="12" rx="2"/><line x1="8" y1="20" x2="16" y2="20"/><line x1="12" y1="16" x2="12" y2="20"/></svg>`,
  agent: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><polyline points="5 8 9 12 5 16"/><line x1="12" y1="16" x2="19" y2="16"/></svg>`,
  network: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3a14 14 0 0 1 0 18M12 3a14 14 0 0 0 0 18"/></svg>`,
  port: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="9" width="16" height="10" rx="2"/><path d="M8 9V6a4 4 0 0 1 8 0v3"/></svg>`,
  folder: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg>`,
  link: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="6" cy="12" r="3"/><circle cx="18" cy="12" r="3"/><line x1="9" y1="12" x2="15" y2="12"/></svg>`,
  arrow: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="5" y1="12" x2="19" y2="12"/><polyline points="13 6 19 12 13 18"/></svg>`,
  menubar: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="3" y="3" width="18" height="18" rx="3"/><line x1="3" y1="9" x2="21" y2="9"/></svg>`,
  gear: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z"/></svg>`,
  trash: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><polyline points="4 7 20 7"/><path d="M9 7V4h6v3M6 7l1 13h10l1-13"/></svg>`,
  pulse: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><polyline points="3 12 7 12 10 5 14 19 17 12 21 12"/></svg>`,
  stop: `<svg viewBox="0 0 24 24" fill="currentColor"><rect x="7" y="7" width="10" height="10" rx="1.5"/></svg>`,
  eye: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12z"/><circle cx="12" cy="12" r="3"/></svg>`,
  sync: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M20 11a8 8 0 0 0-14.3-4.9L4 8M4 13a8 8 0 0 0 14.3 4.9L20 16"/><polyline points="4 4 4 8 8 8"/><polyline points="20 20 20 16 16 16"/></svg>`,
  copy: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V6a2 2 0 0 1 2-2h9"/></svg>`,
  back: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="15 6 9 12 15 18"/></svg>`,
  terminal: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4" width="18" height="16" rx="2.5"/><polyline points="7 9 10 12 7 15"/><line x1="12" y1="15" x2="16" y2="15"/></svg>`,
  shield: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3l8 3v6c0 4.5-3.4 8.3-8 9-4.6-.7-8-4.5-8-9V6z"/><polyline points="9 12 11 14 15 10"/></svg>`,
};

/* ---------- Brand mark ----------
   The mcp2mcp logo: two weft threads (horizontal) woven over and under
   two warp threads (vertical). Each thread is its own path, so the mark can
   draw itself in, run as the loading indicator and fill thread by thread.
   Used only on the launch screen, the welcome screen and the sidebar.
   States: idle · intro · loading · live · offline. */
const WEAVE = [
  // [class, x1, y1, x2, y2] in weave order: weft 1, warp 1, weft 2, warp 2
  ['t1 weft', 12, 24, 52, 24],
  ['t2 warp', 24, 12, 24, 52],
  ['t3 weft', 12, 40, 52, 40],
  ['t4 warp', 40, 12, 40, 52],
];
// Later threads lie over earlier ones; this re-lays weft 1 over warp 2 so the
// crossings alternate like cloth: warp, weft / weft, warp. Its ink has square
// ends spanning the whole cut, so it joins its own weft without a seam.
const WEAVE_OVER = { cls: 't1 weft over', ink: [33, 24, 47, 24], gap: [36, 24, 44, 24] };

// Crossings are real cut-outs (SVG masks), not background-coloured strokes, so
// the mark stays correct on translucent glass. Each thread is masked by the
// clearance around every thread laid after it.
let markSeq = 0;

function brandMark(state = 'idle', size = 64, label = 'mcp2mcp') {
  const id = `weave${++markSeq}`;
  const line = (cls, [x1, y1, x2, y2], extra = '') =>
    `<line class="${cls}" x1="${x1}" y1="${y1}" x2="${x2}" y2="${y2}" ${extra}/>`;
  const pts = t => t.slice(1);
  const tag = t => t[0].split(' ')[0];
  const masks = WEAVE.map((t, i) => {
    const later = WEAVE.slice(i + 1).map(n => line(`cut ${tag(n)}`, pts(n)));
    if (i === WEAVE.length - 1) later.push(line('cut over', WEAVE_OVER.gap));
    return `<mask id="${id}-${i}" maskUnits="userSpaceOnUse" x="0" y="0" width="64" height="64"><rect width="64" height="64" fill="#fff"/>${later.join('')}</mask>`;
  }).join('');
  return `<svg class="mark mark-${state}" width="${size}" height="${size}" viewBox="0 0 64 64" role="img" aria-label="${esc(
    label
  )}">
    <defs>${masks}</defs>
    <g class="track">${WEAVE.map(t => line('', pts(t))).join('')}</g>
    ${WEAVE.map(
      (t, i) =>
        `<g class="thread ${t[0]}" mask="url(#${id}-${i})">${line('ink', pts(t), 'pathLength="100"')}</g>`
    ).join('')}
    <g class="thread ${WEAVE_OVER.cls}">${line('ink', WEAVE_OVER.ink)}</g>
  </svg>`;
}

function setMark(target, state, progress) {
  const el = typeof target === 'string' ? $(target) : target;
  if (!el) return;
  const svg = el.matches('svg.mark') ? el : el.querySelector('svg.mark');
  if (!svg) return;
  svg.setAttribute('class', `mark mark-${state}`);
  if (progress !== undefined) svg.style.setProperty('--p', String(Math.max(0, Math.min(1, progress))));
}

const iconBtn = (icon, label, attrs = '', tone = '') =>
  `<button type="button" class="icon-action ${tone}" title="${esc(label)}" aria-label="${esc(
    label
  )}" ${attrs}>${ICON[icon]}</button>`;

function emptyState(icon, title, action = '') {
  const art = `<span class="empty-icon">${ICON[icon]}</span>`;
  return `<div class="empty-state">${art}<strong>${esc(
    title
  )}</strong>${action}</div>`;
}

function switchRow(id, label, checked, hint = '') {
  return `<label class="switch-row" ${hint ? `title="${esc(hint)}"` : ''}>
    <span>${esc(label)}</span>
    <input type="checkbox" class="switch" id="${id}" ${checked ? 'checked' : ''}>
  </label>`;
}

const badge = s => `<span class="badge ${esc(s)}">${esc(s)}</span>`,
  json = v => `<pre>${esc(JSON.stringify(v, null, 2))}</pre>`;

function notice(text, error = false) {
  const el = $('#notice');
  if (!el) return;
  el.hidden = false;
  el.className = error ? 'error' : '';
  el.textContent = text;
  clearTimeout(notice._timer);
  notice._timer = setTimeout(() => {
    if (el) el.hidden = true;
  }, 5000);
}

/* Sheet form rows: label on the left, control on the right (textareas stack). */
function input(name, label, type = 'text', value = '') {
  return type === 'textarea'
    ? `<label class="field-row stacked"><span>${esc(label)}</span><textarea name="${name}" rows="3">${esc(value)}</textarea></label>`
    : `<label class="field-row"><span>${esc(label)}</span><input name="${name}" type="${type}" value="${esc(value)}"></label>`;
}

function choose(name, label, options) {
  return `<label class="field-row"><span>${esc(label)}</span><select name="${name}">${options
    .map(([v, l]) => `<option value="${esc(v)}">${esc(l)}</option>`)
    .join('')}</select></label>`;
}

function modal(title, body, submit, label = 'Save') {
  $('#dialog-title').textContent = title;
  $('#dialog-body').innerHTML = `<div id="dialog-notice" class="meta" role="alert"></div><div class="sheet-group">${body}</div>`;
  $('#dialog-form button[type=submit]').textContent = label;
  $('#dialog-form').onsubmit = async e => {
    e.preventDefault();
    const button = e.submitter;
    button.disabled = true;
    try {
      await submit(new FormData(e.target));
      $('#dialog').close();
      await refresh(true);
    } catch (error) {
      notice(String(error), true);
      if ($('#dialog-notice')) $('#dialog-notice').textContent = String(error);
    } finally {
      button.disabled = false;
    }
  };
  $('#dialog').showModal();
}

function nav() {
  const requests = (overview.collaborations || []).filter(g => g.state === 'pending').length;
  const approvals = (overview.approvals || []).filter(a => a.state === 'pending').length;
  const totalAlerts = requests + approvals;
  const signature = `${page}:${totalAlerts}`;
  if ($('#nav').dataset.signature === signature) return;
  $('#nav').dataset.signature = signature;
  $('#nav').innerHTML = navTabs
    .map(
      ([id, label, icon]) =>
        `<button data-page="${id}" class="${page === id ? 'selected' : ''}">${icon}<span>${label}</span>${
          id === 'Activity' && totalAlerts ? `<b class="nav-count">${totalAlerts}</b>` : ''
        }</button>`
    )
    .join('');
}

async function refresh(force = false) {
  if (!connected) return;
  if (busy) {
    // A poll is already in flight; let it finish with a forced render.
    if (force) refresh.forcePending = true;
    return;
  }
  busy = true;
  force = force || refresh.forcePending;
  refresh.forcePending = false;
  try {
    const [nextStatus, nextPeers, nextTasks, nextOverview, nextTerminals] = await Promise.all([
      rpc({ op: 'status' }),
      rpc({ op: 'peers' }),
      rpc({ op: 'tasks' }),
      fabric('overview'),
      fabric('terminal_list').catch(() => []),
    ]);
    status = nextStatus;
    peers = nextPeers;
    tasks = nextTasks;
    overview = nextOverview || {};
    overview.terminals = Array.isArray(nextTerminals) ? nextTerminals : [];
    activity = overview.activity || { grants: overview.collaborations || [], events: [] };
    $('#connection').textContent = status.name || 'This computer';
    $('#connection').className = 'dot online';
    $('#connection-state').textContent = 'Online';
    setMark('#brand-mark', peers.some(p => p.connected) ? 'live' : 'idle');
    if (status.pairing_available) {
      try {
        pairSnapshot = await fabric('pairing_list');
      } catch {}
    }
    // The setup wizard and pairing view manage their own content.
    const selfManaged = document.body.classList.contains('onboarding-mode') || page === 'Pair';
    // Settings is edited in place; re-rendering it on every poll would reset inputs
    // and replay its entrance animation.
    if (!$('#dialog').open && !selfManaged && (force || page !== 'Settings')) render();
  } catch {
    $('#connection').className = 'dot';
    $('#connection-state').textContent = 'Service offline';
    setMark('#brand-mark', 'offline');
  } finally {
    busy = false;
    if (refresh.forcePending) setTimeout(() => refresh(true));
  }
}

function advancedSetup() {
  document.body.classList.add('onboarding-mode');
  $('#title').textContent = 'Advanced setup';
  $('#content').innerHTML = `
    <div class="onboarding">
      <div class="minimal-card setup-card fade-in">
        <div class="card-header">
          <h2>Advanced setup</h2>
          <p>Connect to a custom device state directory or specify a custom binary path.</p>
        </div>
        <div class="stack">
          ${input('path', 'Device directory', 'text', localStorage.fabricDir || '')}
          ${input('binary', 'Fabric executable (optional)', 'text', localStorage.fabricBinary || '')}
          <div class="consent-actions">
            <button id="connect-device" class="primary-btn">Start service</button>
            <button id="back-normal-setup" class="quiet">Back</button>
          </div>
        </div>
      </div>
    </div>`;
  $('#back-normal-setup').onclick = () => boot();
  $('#connect-device').onclick = async () => {
    const path = $('[name=path]').value,
      binary = $('[name=binary]').value;
    try {
      status = await invoke('start', { path, binary });
      connected = true;
      localStorage.fabricDir = path;
      localStorage.fabricBinary = binary;
      $('#notice').hidden = true;
      await refresh();
    } catch (e) {
      notice(String(e), true);
    }
  };
}

const bind = (selector, fn) =>
  $('#content')
    .querySelectorAll(selector)
    .forEach(b => (b.onclick = () => act(() => fn(b.dataset))));

function render() {
  document.body.classList.remove('onboarding-mode');
  nav();
  const tabLabel = navTabs.find(([id]) => id === page)?.[1] || page;
  if ($('#title')) $('#title').textContent = tabLabel;

  const content = $('#content');
  if (page !== 'Activity') delete content.dataset.activitySignature;
  if (page !== 'Approvals') delete content.dataset.approvalsSignature;

  if (page === 'Activity') {
    renderActivity();
    return;
  }

  if (page === 'Sessions') {
    renderSessions();
    return;
  }

  if (page === 'Approvals') {
    const rows = overview.approvals || [];
    const sig = JSON.stringify(rows.map(a => [a.id, a.state]));
    if (content.dataset.approvalsSignature === sig) return;
    content.dataset.approvalsSignature = sig;
    content.innerHTML = `
      <div class="workspace-stack fade-in">
        <button type="button" class="link-btn back-link" id="back-activity">${ICON.back}Workspace</button>
        <section class="minimal-card">
          <div class="section-head">
            <h2>Approvals</h2>
          </div>
          ${
            rows.length
              ? rows
                  .map(
                    a => `
                  <div class="peer-row-card">
                    <div class="peer-title-row">
                      <strong>${esc(a.kind)}</strong>
                      <span class="meta">${esc(a.state)}</span>
                    </div>
                    <details>
                      <summary>Request details</summary>
                      <pre>${esc(JSON.stringify(a.request, null, 2))}</pre>
                    </details>
                    ${
                      a.state === 'pending'
                        ? `<div class="consent-actions">
                            <button class="primary-btn small" data-decide="approve" data-id="${esc(
                              a.id
                            )}" data-digest="${esc(a.digest)}">Approve</button>
                            <button class="quiet small" data-decide="deny" data-id="${esc(
                              a.id
                            )}" data-digest="${esc(a.digest)}">Deny</button>
                          </div>`
                        : ''
                    }
                  </div>`
                  )
                  .join('')
              : emptyState('shield', 'Nothing waiting for approval')
          }
        </section>
      </div>`;
    $('#back-activity').onclick = () => {
      page = 'Activity';
      render();
    };
    bind('[data-decide]', d =>
      fabric('approval_decide', { approval_id: d.id, digest: d.digest, decision: d.decide })
    );
    return;
  }

  if (page === 'Settings') {
    renderSettings();
  }
}

async function editPeerGrants(peerId) {
  const c = await fabric('config_get');
  const peer = (c.peers || []).find(p => p.id === peerId);
  if (!peer) return;
  const projects = Object.entries(c.projects || {});
  modal(
    `Projects ${peer.name} can use`,
    projects.length
      ? projects
          .map(
            ([alias, p]) => `
          <label class="field-row">
            <span class="field-with-icon">${agentLogo(p.runtime)}<span>${esc(alias)}<small>${
              p.writable ? 'Isolated changes' : 'Read-only'
            }</small></span></span>
            <input type="checkbox" class="switch" name="project" value="${esc(alias)}" ${
              (peer.allow_projects || []).includes(alias) ? 'checked' : ''
            }>
          </label>`
          )
          .join('')
      : `<p class="sheet-note">Add a project in Settings first.</p>`,
    async f => {
      peer.allow_projects = f.getAll('project');
      await saveConfig(c);
    },
    'Save access'
  );
}

async function renderSettings() {
  $('#content').innerHTML = `<div class="page-loader"><span class="loader-ring" role="status" aria-label="Loading"></span></div>`;
  const [c, env] = await Promise.all([
    fabric('config_get'),
    invoke('setup_defaults').catch(() => ({})),
  ]);
  const projects = Object.entries(c.projects || {});
  const runtimes = env.runtimes || [];

  $('#content').innerHTML = `
    <div class="workspace-stack fade-in">
      <section class="minimal-card">
        <div class="section-head">
          <h2>This computer</h2>
        </div>
        <div class="settings-group">
          <div class="settings-row">
            <span class="row-icon">${ICON.computer}</span>
            <span class="row-label">${esc(c.name)}</span>
          </div>
          <label class="settings-row" for="login-start">
            <span class="row-icon">${ICON.menubar}</span>
            <span class="row-label">Open at login</span>
            <input type="checkbox" class="switch" id="login-start" ${env.login_start ? 'checked' : ''}>
          </label>
        </div>
      </section>

      <section class="minimal-card">
        <div class="section-head">
          <h2>Coding agents</h2>
        </div>
        ${(() => {
          const chips = AGENT_CATALOG.map(a => {
            const info = runtimes.find(r => r.id === a.id) || {};
            const installed = info.installed || info.available;
            return { a, info, installed };
          });
          const ready = chips.filter(c => c.installed);
          const rest = chips.filter(c => !c.installed);
          const chip = c => `
              <div class="agent-chip ${c.installed ? 'installed' : 'dim'}">
                <div class="agent-chip-icon">${agentLogo(c.a.id)}</div>
                <div class="agent-chip-info">
                  <strong>${esc(c.a.name)}</strong>
                  <span>${c.installed ? (c.info.ready ? 'Ready' : 'Detected') : 'Not installed'}</span>
                </div>
                ${
                  c.installed
                    ? `<button type="button" class="quiet small" data-connect-agent="${esc(
                        c.a.id
                      )}">Connect</button>`
                    : ''
                }
              </div>`;
          return `
          <div class="agent-grid compact-grid">${ready.map(chip).join('')}</div>
          ${
            rest.length
              ? `<details class="minimal-card"><summary>Not installed · ${rest.length}</summary><div class="agent-grid compact-grid">${rest
                  .map(chip)
                  .join('')}</div></details>`
              : ''
          }`;
        })()}
      </section>

      <section class="minimal-card">
        <div class="section-head">
          <h2>Projects</h2>
          <button class="quiet small" id="add-project">${PLUS}Add</button>
        </div>
        ${
          projects.length
            ? `<div class="settings-group">
                ${projects
                  .map(([name, p]) => {
                    const meta = agentMeta(p.runtime);
                    return `
                  <div class="settings-row">
                    <span class="row-icon">${agentLogo(p.runtime)}</span>
                    <span class="row-label">
                      <strong>${esc(name)}</strong>
                      <span title="${esc(p.path)}">${esc(p.path)}</span>
                    </span>
                    <span class="tag" title="${esc(meta.name)}">${p.writable ? 'Isolated' : 'Read-only'}</span>
                    ${iconBtn('trash', 'Remove project', `data-remove-project="${esc(name)}"`, 'danger')}
                  </div>`;
                  })
                  .join('')}
              </div>`
            : emptyState('folder', 'No projects')
        }
      </section>

      <details class="minimal-card">
        <summary>Advanced</summary>
        <div class="stack">
          <p class="meta">Device path: <code>${esc(localStorage.fabricDir || '')}</code></p>
          <textarea id="raw-config" rows="8">${esc(JSON.stringify(c, null, 2))}</textarea>
          <div class="consent-actions">
            <button id="save-raw-config" class="quiet small">Save raw config</button>
            <button id="switch-device" class="quiet small">Switch device directory</button>
          </div>
        </div>
      </details>
    </div>`;

  if ($('#pair-from-settings')) {
    $('#pair-from-settings').onclick = () => act(pairDevices);
  }
  $('#content')
    .querySelectorAll('[data-connect-agent]')
    .forEach(b => {
      b.onclick = () =>
        act(async () => {
          await invoke('register_agent', {
            runtime: b.dataset.connectAgent,
            binary: localStorage.fabricBinary || '',
          });
          notice(`Connected ${agentMeta(b.dataset.connectAgent).name} MCP bridge.`);
        });
    });
  $('#login-start').onchange = e =>
    act(async () => {
      await invoke('login_start', {
        enabled: e.target.checked,
        binary: localStorage.fabricBinary || '',
      });
      notice(e.target.checked ? 'Login startup enabled.' : 'Login startup disabled.');
    });
  $('#add-project').onclick = () => addProject();
  bind('[data-remove-project]', d => removeProject(d.removeProject));
  $('#switch-device').onclick = () => {
    connected = false;
    delete localStorage.fabricDir;
    advancedSetup();
  };
  $('#save-raw-config').onclick = () =>
    act(() => saveConfig(JSON.parse($('#raw-config').value)));
}

async function saveConfig(config) {
  await fabric('config_set', config);
  status = await invoke('restart_device', {
    binary: localStorage.fabricBinary || '',
  });
  notice('Settings saved.');
  await refresh();
}

async function addProject() {
  const c = await fabric('config_get');
  modal(
    'Add project',
    `<label class="field-row">
      <span>Folder</span>
      <span class="field-inline">
        <input id="new-project-path" name="path" required placeholder="None chosen">
        <button type="button" class="quiet small" id="pick-project-folder">Choose…</button>
      </span>
    </label>` +
      choose(
        'runtime',
        'Coding agent',
        AGENT_CATALOG.map(a => [a.id, a.name])
      ) +
      `<label class="field-row" title="Tasks from other computers run in a separate Git worktree, so your working copy is never touched.">
        <span>Isolate changes</span>
        <input name="writable" type="checkbox" class="switch" checked>
      </label>`,
    async f => {
      const p = await invoke('add_project', {
        input: {
          path: f.get('path'),
          runtime: f.get('runtime'),
          edits: f.get('writable') === 'on',
        },
      });
      c.projects[p.alias] = p.config;
      for (const peer of c.peers || []) {
        if (!peer.allow_projects.includes(p.alias)) peer.allow_projects.push(p.alias);
      }
      await saveConfig(c);
    },
    'Add project'
  );
  $('#pick-project-folder').onclick = async () => {
    const p = await invoke('choose_project');
    if (p) $('#new-project-path').value = p;
  };
}

async function removeProject(name) {
  if (!(await confirmDanger(`Remove “${name}”?`, 'Paired computers will no longer be able to work in this project. The folder itself is not touched.', 'Remove project'))) return;
  const c = await fabric('config_get');
  delete c.projects[name];
  for (const peer of c.peers || []) {
    peer.allow_projects = (peer.allow_projects || []).filter(p => p !== name);
  }
  await saveConfig(c);
}

async function removePeer(id) {
  const name = peers.find(p => p.id === id)?.name || 'this computer';
  if (!(await confirmDanger(`Unpair ${name}?`, 'It loses access to your projects. You can pair it again later with a new 3-word phrase.', 'Unpair'))) return;
  const c = await fabric('config_get');
  c.peers = (c.peers || []).filter(p => p.id !== id);
  await saveConfig(c);
}

/* Ask before anything destructive. Resolves true only on the danger button. */
function confirmDanger(title, message, label) {
  return new Promise(resolve => {
    let decided = false;
    modal(title, `<p class="sheet-note">${esc(message)}</p>`, async () => {
      decided = true;
      resolve(true);
    }, label);
    const submit = $('#dialog-form button[type=submit]');
    submit.classList.add('danger');
    $('#dialog').addEventListener(
      'close',
      () => {
        submit.classList.remove('danger');
        if (!decided) resolve(false);
      },
      { once: true }
    );
  });
}

async function act(fn) {
  try {
    await fn();
    await refresh(true);
  } catch (e) {
    notice(String(e), true);
  }
}

$('#nav').onclick = e => {
  const b = e.target.closest('button[data-page]');
  if (b) {
    page = b.dataset.page;
    render();
  }
};
$('#cancel-dialog').onclick = () => $('#dialog').close();

if (window.__TAURI__?.event?.listen) {
  window.__TAURI__.event.listen('fabric-navigate', ev => {
    const target = ev?.payload;
    const known = target === 'Approvals' || navTabs.some(([id]) => id === target);
    if (known && connected && !document.body.classList.contains('onboarding-mode')) {
      page = target;
      render();
    }
  });
}

setInterval(() => {
  if (connected && !$('#dialog').open) refresh();
}, 2500);
