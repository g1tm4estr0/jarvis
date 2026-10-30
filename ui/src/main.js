import { ru } from './i18n.js';
import { createSettingsStore } from './store.js';
import { createAssistantStore } from './assistantStore.js';
import { ProjectionRenderer } from './visualization/projection.js';

const launchParams = new URLSearchParams(location.search);
const store = createSettingsStore();
const assistantStore = createAssistantStore();
const stateLabels = {
  Disabled: ru.disabled,
  Standby: ru.waiting,
  SpeechDetected: ru.speechDetected,
  WakeScanning: ru.wakeScanning,
  WakeConfirmed: ru.wake,
  CapturingQuery: ru.listening,
  Finalizing: ru.finalizing,
  Thinking: ru.thinking,
  Speaking: ru.speaking,
  Training: ru.training,
  DeviceError: ru.error,
};
const iconPaths = {
  settings: '<circle cx="12" cy="12" r="3"/><path d="m19.4 15 .1.1a1.7 1.7 0 0 1-2.4 2.4l-.1-.1a1.7 1.7 0 0 0-2.9 1.2v.2a1.7 1.7 0 0 1-3.4 0v-.2a1.7 1.7 0 0 0-2.9-1.2l-.1.1a1.7 1.7 0 0 1-2.4-2.4l.1-.1a1.7 1.7 0 0 0-1.2-2.9H4a1.7 1.7 0 0 1 0-3.4h.2a1.7 1.7 0 0 0 1.2-2.9l-.1-.1a1.7 1.7 0 0 1 2.4-2.4l.1.1a1.7 1.7 0 0 0 2.9-1.2V2a1.7 1.7 0 0 1 3.4 0v.2a1.7 1.7 0 0 0 2.9 1.2l.1-.1a1.7 1.7 0 0 1 2.4 2.4l-.1.1a1.7 1.7 0 0 0 1.2 2.9h.2a1.7 1.7 0 0 1 0 3.4h-.2a1.7 1.7 0 0 0-1.2 2.9Z"/>',
  mic: '<rect x="9" y="2" width="6" height="12" rx="3"/><path d="M5 10v2a7 7 0 0 0 14 0v-2M12 19v3m-4 0h8"/>',
  keyboard: '<rect x="2" y="5" width="20" height="14" rx="2"/><path d="M6 9h.01M10 9h.01M14 9h.01M18 9h.01M6 12h.01M10 12h.01M14 12h.01M18 12h.01M8 15h8"/>',
  stop: '<rect x="5" y="5" width="14" height="14" rx="3"/>',
  history: '<path d="M3 12a9 9 0 1 0 2.6-6.4L3 8"/><path d="M3 3v5h5m4-1v5l3 2"/>',
  chevron: '<path d="m9 18 6-6-6-6"/>',
  close: '<path d="m18 6-12 12M6 6l12 12"/>',
  arrow: '<path d="M5 12h14m-7-7 7 7-7 7"/>',
  wifi: '<path d="M5 12.55a11 11 0 0 1 14.08 0M1.42 9a16 16 0 0 1 21.16 0M8.53 16.11a6 6 0 0 1 6.95 0M12 20h.01"/>',
  spark: '<path d="m12 3 1.9 5.8L20 11l-6.1 2.2L12 19l-1.9-5.8L4 11l6.1-2.2L12 3Z"/><path d="m19 14 1 2.5 2.5 1-2.5 1L19 21l-1-2.5-2.5-1 2.5-1 1-2.5Z"/>',
  clock: '<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>',
  shield: '<path d="M12 22s8-4 8-11V5l-8-3-8 3v6c0 7 8 11 8 11Z"/><path d="m9 12 2 2 4-4"/>',
  circle: '<circle cx="12" cy="12" r="9"/>',
  sun: '<circle cx="12" cy="12" r="4"/><path d="M12 2v2m0 16v2M4.93 4.93l1.42 1.42m11.3 11.3 1.42 1.42M2 12h2m16 0h2M4.93 19.07l1.42-1.42m11.3-11.3 1.42-1.42"/>',
};
const icon = (name, size = 18) => `<svg width="${size}" height="${size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${iconPaths[name] || iconPaths.spark}</svg>`;
const safe = (text = '') => String(text).replace(/[&<>"']/g, (ch) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[ch]);
const root = document.querySelector('#app');

function mount() {
  root.innerHTML = `
    <div class="app-shell" data-style="iron" data-theme="dark" data-background="workshop" data-decoration="full" data-preset="standard">
      <div class="ambient ambient-a"></div><div class="ambient ambient-b"></div><div class="floor-glow"></div>
      <div class="frame-corner corner-tl"></div><div class="frame-corner corner-tr"></div><div class="frame-corner corner-bl"></div><div class="frame-corner corner-br"></div>
      <header class="topbar">
        <div class="brand-lockup">
          <div class="brand-mark"><span>J</span><i></i></div>
          <div class="brand-copy"><div class="brand-name">${ru.brand}</div><div class="brand-tagline">${ru.tagline}</div></div>
        </div>
        <div class="top-center">
          <div class="top-time" id="top-clock"><span class="clock-value">10:36</span><span class="clock-date">СРЕДА · 29 ОКТЯБРЯ</span></div>
          <div class="system-chip"><span class="status-dot"></span><span id="top-connection">${ru.connected}</span></div>
        </div>
        <div class="top-actions">
          <button class="connection-button icon-button" id="connection-button" aria-label="${ru.details}" title="${ru.details}">${icon('wifi', 17)}<span class="connection-dot"></span></button>
          <button class="settings-button" data-action="open-settings" aria-label="${ru.settings}" title="Настройки · Ctrl+,">${icon('settings', 17)}<span class="settings-button-label">${ru.settings}</span><kbd>⌘ ,</kbd></button>
        </div>
      </header>

      <div class="connection-popover" id="connection-popover" hidden>
        <div class="popover-title"><span class="status-dot"></span> ${ru.localMode}</div>
        <p id="connection-popover-desc">Подключено к локальному ядру Jarvis по протоколу v1 (loopback + ui_token).</p>
        <div class="popover-meta"><span>WebGL</span><b id="render-status">LOW-POWER</b></div>
        <div class="popover-meta"><span>Состояние</span><b id="connection-state">${ru.online}</b></div>
      </div>

      <main class="console-layout">
        <aside class="left-rail" aria-label="Состояние системы">
          <div class="rail-heading"><span class="eyebrow">01 / CORE</span><span class="tiny-live"><i></i> ONLINE</span></div>
          <div class="core-meter">
            <div class="meter-ring"><div class="meter-ring-inner"><span>98</span><small>%</small></div></div>
            <div class="meter-caption">МОЩНОСТЬ ЯДРА</div>
          </div>
          <div class="rail-divider"></div>
          <div class="readout"><span>ОТКЛИК</span><b>12<small> ms</small></b><i class="readout-line"><em style="width:72%"></em></i></div>
          <div class="readout"><span>ЗАДЕРЖКА РЕЧИ</span><b>24<small> ms</small></b><i class="readout-line"><em style="width:48%"></em></i></div>
          <div class="rail-divider"></div>
          <div class="service-stack" id="service-stack"></div>
          <div class="rail-foot"><span class="eyebrow">PROTOCOL</span><span class="protocol-value">${ru.uplink}</span></div>
        </aside>

        <section class="stage-column" aria-label="Голосовой ассистент">
          <div class="stage-topline">
            <div class="state-label" role="status" aria-live="polite" aria-atomic="true">
              <span class="state-pulse"></span>
              <span id="state-text">${ru.waiting}</span>
              <span class="wake-badge" id="wake-badge" hidden></span>
              <span class="simulation-tag" id="simulation-tag" hidden>SIM</span>
            </div>
            <div class="stage-index"><span>HOLOGRAM</span><span class="stage-index-dot">·</span><span>01—04</span></div>
          </div>
          <div class="projection-stage" id="projection-stage">
            <div class="projection-halo"></div>
            <canvas id="projection-canvas" aria-label="Анимированная голографическая проекция Джарвиса"></canvas>
            <div class="projection-vignette"></div>
            <div class="orbit-label orbit-label-left"><span class="crosshair">⌖</span><span>НЕЙРОННАЯ СЕТЬ</span></div>
            <div class="orbit-label orbit-label-right"><span>CORE <b>01</b></span><span class="mini-signal"><i></i><i></i><i></i><i></i><i></i></span></div>
            <div class="projection-id"><span id="projection-name">J.A.R.V.I.S.</span><span id="projection-subname">ENERGY SPHERE</span></div>
            <div class="projection-bracket bracket-one"></div><div class="projection-bracket bracket-two"></div>
            <div class="reticle reticle-top">+</div><div class="reticle reticle-bottom">+</div>
          </div>
          <div class="assistant-caption" id="assistant-caption" aria-live="polite">
            <div class="caption-user" id="caption-user"></div>
            <div class="caption-answer"><span class="caption-avatar">J</span><span id="caption-answer">Готов к работе. Скажите «Джарвис» или введите запрос ниже.</span><span class="stream-caret" hidden></span></div>
            <div class="caption-meta" id="caption-meta"></div>
            <div id="assistant-plan-container"></div>
          </div>
          <div class="state-hint" id="state-hint">${ru.voiceReady}</div>
          <div class="stage-bottom-meta"><span><i class="tiny-dot"></i> ${ru.systemNormal}</span><span id="session-uptime">Сессия 00:00:00</span></div>
        </section>

        <aside class="right-rail" aria-label="Уведомления и задачи">
          <div class="rail-heading"><span class="eyebrow" id="activity-heading">02 / ACTIVITY</span><button class="text-link" data-action="open-history">${ru.history} ${icon('arrow', 13)}</button></div>
          <div class="widget-card approval-card" id="approval-card" hidden></div>
          <div class="widget-card task-card" id="task-card" hidden></div>
          <div class="session-card" id="session-card"></div>
          <div class="services-card" id="service-card"></div>
          <div class="right-rail-bottom"><span class="eyebrow">ПЕРСОНАЛЬНЫЙ ИНТЕЛЛЕКТ</span><span class="version-mark">v. 06.5A</span></div>
        </aside>
      </main>

      <footer class="command-area">
        <div class="command-context"><span class="command-context-line"></span><span id="command-status" role="status" aria-live="polite" aria-atomic="true">${ru.waiting}</span><span class="command-context-line"></span></div>
        <div class="control-dock" id="control-dock">
          <button class="round-control keyboard-trigger" data-action="focus-input" aria-label="Ввести текст" title="Ввести текст">${icon('keyboard', 18)}</button>
          <button class="mic-control" id="mic-control" data-action="toggle-training" aria-label="${ru.trainingBtn}" title="${ru.trainingBtn}"><span class="mic-ripple"></span><span class="mic-icon">${icon('mic', 22)}</span><span class="mic-control-text" id="mic-control-text">TRAINING</span></button>
          <form class="command-input" id="command-form">
            <label for="command-text" class="visually-hidden">${ru.sendPlaceholder}</label>
            <input id="command-text" type="text" autocomplete="off" maxlength="1000" placeholder="${ru.sendPlaceholder}" aria-label="${ru.sendPlaceholder}" />
            <button type="submit" aria-label="${ru.send}" title="${ru.send}" disabled>${icon('arrow', 18)}</button>
          </form>
          <button class="round-control stop-control" id="stop-control" data-action="stop" aria-label="${ru.stop}" title="${ru.stop}">${icon('stop', 16)}<span class="stop-control-label">СТОП</span></button>
        </div>
        <div class="command-footnote"><span>${ru.hotkeys} <kbd>ESC</kbd> Стоп</span><button data-action="open-history">${icon('history', 13)} <span>ЖУРНАЛ</span></button></div>
      </footer>
      <div class="fps-badge" id="fps-badge" hidden>FPS 60 <span>FRAME 16.7MS</span></div>
      <div class="debug-widget" id="debug-widget" hidden></div>

      <div class="sheet-backdrop" id="sheet-backdrop" hidden></div>
      <section class="history-sheet" id="history-sheet" aria-label="${ru.history}" aria-hidden="true">
        <div class="sheet-grabber"></div>
        <div class="sheet-header"><div><span class="eyebrow" id="history-eyebrow">LIVE TRANSCRIPT</span><h2>${ru.history}</h2></div><button class="icon-button" data-action="close-history" aria-label="Закрыть историю">${icon('close', 18)}</button></div>
        <div class="history-list" id="history-list" aria-live="polite"></div>
        <div class="sheet-footer"><span class="status-dot"></span><span>Демонстрационный диалог хранится только в этой сессии</span></div>
      </section>

      <div class="settings-overlay" id="settings-overlay" hidden>
        <button class="settings-scrim" data-action="close-settings" aria-label="Закрыть настройки"></button>
        <aside class="settings-panel" id="settings-panel" role="dialog" aria-modal="true" aria-labelledby="settings-title" tabindex="-1">
          <div class="settings-header"><div><span class="eyebrow" id="settings-eyebrow">J.A.R.V.I.S. · CONFIGURATION</span><h1 id="settings-title">${ru.settingsTitle}</h1><p>Настройте личное пространство ассистента</p></div><button class="icon-button settings-close" data-action="close-settings" aria-label="${ru.close}">${icon('close', 19)}</button></div>
          <div class="settings-scroll" id="settings-scroll"></div>
          <div class="settings-footer"><span><i class="save-dot"></i> Настройки сохраняются автоматически</span><button data-action="reset-settings" class="reset-button">${ru.reset}</button></div>
        </aside>
      </div>
      <input type="file" id="settings-file" accept="application/json,.json" hidden />
      <div class="toast" id="toast" role="status" aria-live="polite"></div>
    </div>`;
}

function optionButton(path, value, label, description, selected) {
  return `<button class="choice-card ${selected ? 'is-selected' : ''}" data-action="setting" data-path="${path}" data-value="${value}" aria-pressed="${selected}"><span class="choice-radio"></span><span class="choice-copy"><b>${label}</b>${description ? `<small>${description}</small>` : ''}</span></button>`;
}
function toggleRow(path, title, description, checked) {
  return `<label class="toggle-row"><span class="toggle-copy"><b>${title}</b>${description ? `<small>${description}</small>` : ''}</span><input type="checkbox" data-action="setting-check" data-path="${path}" ${checked ? 'checked' : ''}><span class="toggle-ui"></span></label>`;
}
function rangeRow(path, label, value, min = 0, max = 100) {
  return `<label class="range-row"><span class="range-label">${label}<b data-range-value="${path}">${value}%</b></span><input type="range" min="${min}" max="${max}" value="${value}" data-action="setting-range" data-path="${path}" style="--range-progress:${value}%"></label>`;
}
function selectRow(path, label, value, options) {
  return `<label class="select-row"><span>${label}</span><select data-action="setting-select" data-path="${path}">${options.map(([v, l]) => `<option value="${v}" ${v === value ? 'selected' : ''}>${l}</option>`).join('')}</select></label>`;
}
function renderSettings(settings) {
  const appearance = settings.appearance; const info = settings.info; const motion = settings.motion; const dev = settings.developer;
  document.querySelector('#settings-scroll').innerHTML = `
    <section class="settings-section"><div class="section-heading"><span class="section-number">01</span><div><h2>${ru.appearance}</h2><p>Образ и окружение проекции</p></div></div>
      <div class="setting-group"><h3>${ru.uiStyle}</h3><div class="choice-grid">${optionButton('appearance.uiStyle','iron','Железный человек','Кинематографичный голубой HUD',appearance.uiStyle==='iron')}${optionButton('appearance.uiStyle','modern','Модерн','Чистый голосовой интерфейс',appearance.uiStyle==='modern')}</div></div>
      <div class="setting-group"><h3>${ru.projection}</h3><div class="projection-choices">${optionButton('appearance.projection','jarvis','Джарвис','Золотая сфера',appearance.projection==='jarvis')}${optionButton('appearance.projection','ultron','Альтрон','Голубое сознание',appearance.projection==='ultron')}</div></div>
      <div class="setting-group"><h3>${ru.preset}</h3><div class="preset-grid">${[['clean','Чистый'],['minimal','Минимал'],['standard','Стандарт'],['full','Полный']].map(([v,l])=>`<button class="preset-option ${appearance.preset===v?'is-selected':''}" data-action="preset" data-value="${v}" aria-pressed="${appearance.preset===v}"><span class="preset-mini mini-${v}"><i></i><i></i><i></i></span>${l}</button>`).join('')}</div>${appearance.preset==='custom'?'<div class="custom-note">Свой пресет · изменён вручную</div>':''}</div>
      <div class="conditional-setting iron-setting">${selectRow('appearance.background',ru.background,appearance.background,[['workshop','Мастерская'],['grid','HUD-сетка'],['dark','Тёмный']])}${selectRow('appearance.hudDecoration',ru.hud,appearance.hudDecoration,[['thin','Тонкий'],['full','Полный']])}</div>
      <div class="conditional-setting modern-setting">${selectRow('appearance.background',ru.background,appearance.background,[['gradient','Мягкий градиент'],['black','Почти чёрный'],['dark','Глубокий тёмный']])}${selectRow('appearance.modernTheme',ru.theme,appearance.modernTheme,[['dark','Тёмная'],['light','Светлая']])}</div>
      <div class="setting-group range-stack">${rangeRow('appearance.projectionBrightness',ru.brightness,appearance.projectionBrightness,15,120)}${rangeRow('appearance.coreBrightness',ru.coreBrightness,appearance.coreBrightness,10,120)}${rangeRow('appearance.projectionSize',ru.projectionSize,appearance.projectionSize,70,125)}</div>
    </section>
    <section class="settings-section"><div class="section-heading"><span class="section-number">02</span><div><h2>${ru.information}</h2><p>Что показывать на главном экране</p></div></div>
      ${selectRow('info.dialogMode',ru.dialogMode,info.dialogMode,[['latest','Только последний ответ'],['all','Лента диалога'],['subtitles','Только субтитры']])}
      <div class="toggle-list">${toggleRow('info.subtitles',ru.subtitles,'Последняя реплика под проекцией',info.subtitles)}${toggleRow('info.statusText',ru.statusText,'«Слушаю…», «Думаю…»',info.statusText)}${toggleRow('info.approvals',ru.approvals,'Карточки запросов на подтверждение',info.approvals)}${toggleRow('info.tasks',ru.tasks,'Фоновые задачи ассистента',info.tasks)}${toggleRow('info.serviceStatuses',ru.serviceStatuses,'Состояние подключённых сервисов',info.serviceStatuses)}${toggleRow('info.connection',ru.connection,'Индикатор соединения и подробности',info.connection)}${toggleRow('info.clock',ru.clock,'Время и дата в шапке',info.clock)}${toggleRow('info.seconds',ru.seconds,'Показывать секунды',info.seconds)}${toggleRow('info.sessionStats',ru.sessionStats,'Запросы и время ответа',info.sessionStats)}${toggleRow('info.greeting',ru.greeting,'Приветствие по времени суток',info.greeting)}${toggleRow('info.hotkeys',ru.hotkeys,'Подсказки клавиш внизу экрана',info.hotkeys)}</div>
    </section>
    <section class="settings-section"><div class="section-heading"><span class="section-number">03</span><div><h2>${ru.motion}</h2><p>Плавность, отклик и производительность</p></div></div>
      ${selectRow('motion.animations',ru.animations,motion.animations,[['off','Выкл'],['calm','Спокойные'],['full','Полные']])}
      <div class="toggle-list">${toggleRow('motion.cursorResponse',ru.cursorResponse,'Лёгкий параллакс и подсветка',motion.cursorResponse)}${toggleRow('motion.sounds',ru.sounds,'Мягкие сигналы интерфейса',motion.sounds)}${toggleRow('motion.vibration',ru.vibration,'Тактильный отклик на поддерживаемых устройствах',motion.vibration)}</div>
      ${rangeRow('motion.volume',ru.volume,motion.volume,0,100)}
      ${selectRow('motion.quality',ru.quality,motion.quality,[['auto','Авто'],['ultra','Ультра'],['high','Высокий'],['medium','Средний'],['eco','Эко']])}
      <p class="quality-note">Автоматическая настройка снижает детализацию при высокой нагрузке и возвращает её постепенно.</p>
    </section>
    <section class="settings-section"><div class="section-heading"><span class="section-number">04</span><div><h2>${ru.controls}</h2><p>Быстрые команды и перенос настроек</p></div></div>
      <div class="hotkey-row"><span>Push-to-talk</span><kbd>SPACE</kbd><small>Удерживать вне поля ввода</small></div><div class="hotkey-row"><span>Отменить / закрыть</span><kbd>ESC</kbd></div><div class="hotkey-row"><span>Открыть настройки</span><kbd>CTRL + ,</kbd></div>
      <div class="settings-actions"><button data-action="export-settings">${icon('arrow',14)} ${ru.export}</button><button data-action="import-settings">${icon('arrow',14)} ${ru.import}</button></div>
    </section>
    <section class="settings-section developer-section"><div class="section-heading"><span class="section-number">05</span><div><h2>${ru.developer}</h2><p>Инструменты тестирования сцены</p></div></div>
      <div class="toggle-list">${toggleRow('developer.debug',ru.debug,'Ручной выбор состояний и сигнала',dev.debug)}${toggleRow('developer.fps',ru.fps,'Нагрузка и частота кадров',dev.fps)}${toggleRow('developer.mockMode',ru.mock,'Эмулировать диалог и события',dev.mockMode)}</div>
      ${dev.debug?'<div class="debug-note">Ручная симуляция включена. Реальные события клиента имеют приоритет.</div>':''}
    </section>
  `;
}

mount();
const app = document.querySelector('.app-shell');
const canvas = document.querySelector('#projection-canvas');
const renderer = new ProjectionRenderer(canvas, ({ fps, frameMs, scale }) => {
  const badge = document.querySelector('#fps-badge');
  badge.innerHTML = `FPS ${fps}<span>FRAME ${frameMs.toFixed(1)}MS · ${Math.round(scale * 100)}%</span>`;
});
let snapshot = assistantStore.getSnapshot();
let settingsOpen = false;
let historyOpen = false;
let pttDown = false;
let pointerX = 0;
let pointerY = 0;
let toastTimer = 0;
let activeToast = 0;
let currentSettings = store.get();
let audioContext = null;
function playUiCue() {
  if (!currentSettings.motion.sounds || currentSettings.motion.volume <= 0) return;
  try {
    const Audio = window.AudioContext || window.webkitAudioContext; if (!Audio) return;
    audioContext ||= new Audio();
    if (audioContext.state === 'suspended') audioContext.resume();
    const now = audioContext.currentTime; const oscillator = audioContext.createOscillator(); const gain = audioContext.createGain();
    const iron = currentSettings.appearance.uiStyle === 'iron';
    oscillator.type = iron ? 'triangle' : 'sine'; oscillator.frequency.setValueAtTime(iron ? 740 : 520, now);
    oscillator.frequency.exponentialRampToValueAtTime(iron ? 1060 : 680, now + 0.055);
    gain.gain.setValueAtTime(0.0001, now); gain.gain.exponentialRampToValueAtTime((currentSettings.motion.volume / 100) * 0.035, now + 0.012);
    gain.gain.exponentialRampToValueAtTime(0.0001, now + (iron ? 0.13 : 0.17));
    oscillator.connect(gain); gain.connect(audioContext.destination); oscillator.start(now); oscillator.stop(now + 0.18);
  } catch { /* Audio is optional and may be blocked by the browser. */ }
}
function tactileFeedback() {
  if (currentSettings.motion.vibration && 'vibrate' in navigator) navigator.vibrate(12);
}

function applySettings(settings) {
  currentSettings = settings;
  const { appearance, info, motion, developer } = settings;
  app.dataset.style = appearance.uiStyle;
  app.dataset.theme = appearance.uiStyle === 'modern' ? appearance.modernTheme : 'dark';
  app.dataset.background = appearance.background;
  app.dataset.decoration = appearance.hudDecoration;
  app.dataset.preset = appearance.preset;
  app.dataset.projection = appearance.projection;
  app.style.setProperty('--projection-scale', `${appearance.projectionSize / 100}`);
  app.style.setProperty('--projection-brightness', `${appearance.projectionBrightness / 92}`);
  app.style.setProperty('--projection-core', `${appearance.coreBrightness / 88}`);
  const motionProfile = {
    off: { duration: '0.01s', slow: '0.01s', easing: 'linear' },
    calm: { duration: '0.95s', slow: '1.15s', easing: 'cubic-bezier(.22,1,.36,1)' },
    full: { duration: '0.58s', slow: '0.86s', easing: 'cubic-bezier(.16,1,.3,1)' },
  }[motion.animations] || { duration: '0.58s', slow: '0.86s', easing: 'cubic-bezier(.16,1,.3,1)' };
  app.style.setProperty('--motion-duration', motionProfile.duration);
  app.style.setProperty('--motion-slow-duration', motionProfile.slow);
  app.style.setProperty('--motion-ease', motionProfile.easing);
  if (!motion.cursorResponse) {
    app.style.setProperty('--pointer-x', '0');
    app.style.setProperty('--pointer-y', '0');
  }
  renderer.setSettings(settings);
  const d = document.querySelector('#settings-overlay');
  d.hidden = !settingsOpen;
  document.querySelector('#fps-badge').hidden = !developer.fps;
  document.querySelector('#debug-widget').hidden = !developer.debug;
  document.querySelector('#top-clock').hidden = !info.clock;
  document.querySelector('#connection-button').hidden = !info.connection;
  document.querySelector('.system-chip').hidden = !info.connection;
  document.querySelector('.left-rail').classList.toggle('is-hidden-by-preset', appearance.preset === 'clean' || appearance.preset === 'minimal');
  document.querySelector('.right-rail').classList.toggle('is-hidden-by-preset', appearance.preset === 'clean' || appearance.preset === 'minimal');
  document.querySelector('.control-dock').classList.toggle('is-hidden-by-preset', appearance.preset === 'clean');
  document.querySelector('.command-context').hidden = !info.statusText;
  document.querySelector('.command-footnote').hidden = !info.hotkeys;
  document.querySelector('.assistant-caption').hidden = !info.subtitles;
  document.querySelector('.stage-bottom-meta').hidden = !info.sessionStats && !info.serviceStatuses;
  document.querySelector('.stage-index').hidden = appearance.uiStyle === 'modern';
  document.querySelector('#activity-heading').textContent = appearance.uiStyle === 'modern' ? 'Активность' : '02 / ACTIVITY';
  document.querySelector('#history-eyebrow').textContent = appearance.uiStyle === 'modern' ? 'Текущий диалог' : 'LIVE TRANSCRIPT';
  document.querySelector('#settings-eyebrow').textContent = appearance.uiStyle === 'modern' ? 'Настройки ассистента' : 'J.A.R.V.I.S. · CONFIGURATION';
  document.querySelector('#render-status').textContent = appearance.uiStyle === 'modern' ? 'Активен' : 'АКТИВЕН';
  const sessionHeading = document.querySelector('#session-heading');
  if (sessionHeading) sessionHeading.textContent = appearance.uiStyle === 'modern' ? 'Обзор сессии' : 'SESSION OVERVIEW';
  document.querySelectorAll('.orbit-label,.projection-id,.projection-bracket,.reticle,.frame-corner').forEach((el) => el.classList.toggle('iron-only', appearance.uiStyle === 'modern'));
  const pName = appearance.projection === 'ultron' ? 'СОЗНАНИЕ' : 'J.A.R.V.I.S.';
  document.querySelector('#projection-name').textContent = appearance.projection === 'ultron' ? 'АЛЬТРОН' : 'J.A.R.V.I.S.';
  document.querySelector('#projection-subname').textContent = appearance.projection === 'ultron' ? pName : 'ENERGY SPHERE';
  document.querySelector('.projection-stage').style.setProperty('--projection-scale', `${appearance.projectionSize / 100}`);
  if (settingsOpen) {
    const activeRange = document.activeElement?.matches('input[type="range"]');
    if (!activeRange) renderSettings(settings);
  }
  if (developer.debug) renderDebug(); else document.querySelector('#debug-widget').innerHTML = '';
  renderSnapshot(snapshot);
}

function getPresetSettings() { return currentSettings.appearance.preset; }
function verificationBadgeMarkup(message) {
  if (!message || message.role !== 'assistant' || !message.verificationState) return '';
  const vs = message.verificationState;
  const sp = message.speechPolicy;
  const vsLabel = ru.verificationLabels?.[vs] || vs;
  const spLabel = sp ? (ru.speechPolicyLabels?.[sp] || sp) : '';
  return `<div class="verification-row"><span class="verification-badge is-${safe(vs.toLowerCase())}">${safe(vsLabel)}</span>${spLabel ? `<span class="speech-policy-badge">${safe(spLabel)}</span>` : ''}</div>`;
}

function sourcesMarkup(sources) {
  if (!Array.isArray(sources) || !sources.length) return '';
  const items = sources.map((src) => {
    const url = safe(src.final_url || '');
    const meta = src.snippet_only || !src.fetched_at
      ? `<span class="source-tag is-snippet">${safe(src.note || ru.snippetNotFetched)}</span>`
      : `<span class="source-tag is-fetched">загружено: ${safe(src.fetched_at)}</span>`;
    return `<li class="source-item"><a href="${url}" target="_blank" rel="noopener noreferrer">${url}</a> ${meta}</li>`;
  }).join('');
  return `<div class="sources-block"><div class="sources-title">${ru.sourcesHeading}:</div><ul class="sources-list">${items}</ul></div>`;
}

function renderSnapshot(next) {
  if (!next) return;
  snapshot = next;
  renderer.setVoiceState(next.speechState, next.signalLevel);
  const label = stateLabels[next.speechState] || ru.waiting;
  const stateNode = document.querySelector('#state-text');
  stateNode.textContent = label;
  app.dataset.voiceState = next.speechState;
  document.querySelector('#simulation-tag').hidden = !next.simulated;

  const wakeBadge = document.querySelector('#wake-badge');
  if (next.lastWake?.source) {
    const wakeLabel = ru.wakeSourceLabels?.[next.lastWake.source] || next.lastWake.source;
    wakeBadge.textContent = `WAKE: ${wakeLabel}`;
    wakeBadge.hidden = false;
  } else {
    wakeBadge.hidden = true;
  }

  document.querySelector('#command-status').textContent = next.simulated ? `${label} · ${ru.simulated}` : label;

  // Кнопка «Стоп» всегда видна и активна (п. 4 `6.5.md`)
  const stopBtn = document.querySelector('#stop-control');
  stopBtn.hidden = false;
  stopBtn.classList.toggle('is-active', Boolean(next.activeRequest));

  const commandForm = document.querySelector('#command-form');
  commandForm.setAttribute('aria-busy', String(Boolean(next.activeRequest)));
  commandForm.querySelector('[type="submit"]').disabled = !document.querySelector('#command-text').value.trim() || Boolean(next.activeRequest);

  const micBtn = document.querySelector('#mic-control');
  const isTraining = Boolean(next.trainingMode || next.speechState === 'Training');
  micBtn.classList.toggle('is-listening', next.speechState === 'CapturingQuery' || isTraining);
  micBtn.classList.toggle('is-speaking', next.speechState === 'Speaking');
  const micLabel = document.querySelector('#mic-control-text');
  if (micLabel) micLabel.textContent = isTraining ? 'STOP TRN' : 'TRAINING';
  micBtn.title = isTraining ? ru.trainingStopBtn : ru.trainingBtn;

  document.querySelector('.state-hint').textContent = isTraining
    ? 'Режим Training активен: произнесите ключевое слово «Джарвис»'
    : next.speechState === 'CapturingQuery'
    ? 'Слушаю ваш голосовой запрос после слова «Джарвис»'
    : next.speechState === 'Thinking'
    ? 'Ядро Jarvis обрабатывает запрос'
    : next.speechState === 'Speaking'
    ? 'Джарвис отвечает'
    : ru.voiceReady;

  document.querySelector('#top-connection').textContent = next.connection?.label || ru.noConnection;
  document.querySelector('#connection-state').textContent = next.connection?.status === 'connected' ? ru.online : ru.noConnection;
  app.classList.toggle('has-device-error', next.speechState === 'DeviceError');

  const messages = next.transcript || [];
  const latestUserIndex = messages.findLastIndex((m) => m.role === 'user');
  const latestAssistantIndex = messages.findLastIndex((m) => m.role === 'assistant');
  const latestUser = messages[latestUserIndex];
  const latestAssistant = messages[latestAssistantIndex];

  // PartialTranscript показывается только после wake (п. 4 `6.5.md`)
  const captionUserNode = document.querySelector('#caption-user');
  if (next.partialTranscript) {
    captionUserNode.textContent = `🎙 «${next.partialTranscript}…»`;
  } else {
    captionUserNode.textContent = latestUser ? `«${latestUser.text}»` : '';
  }

  document.querySelector('#caption-answer').textContent = latestAssistant?.text || 'Готов к работе. Скажите «Джарвис» или введите запрос ниже.';
  document.querySelector('.stream-caret').hidden = !latestAssistant?.streaming;

  const captionMetaNode = document.querySelector('#caption-meta');
  if (captionMetaNode) {
    captionMetaNode.innerHTML = latestAssistant
      ? `${verificationBadgeMarkup(latestAssistant)}${sourcesMarkup(latestAssistant.sources)}`
      : '';
  }

  const currentPlan = latestAssistantIndex > latestUserIndex ? latestAssistant?.plan : null;
  const planContainer = document.querySelector('#assistant-plan-container');
  planContainer.innerHTML = planMarkup(currentPlan);
  planContainer.hidden = !currentPlan;
  renderHistory(messages);
  renderWidgets(next);
  const active = getPresetSettings() !== 'clean' && getPresetSettings() !== 'minimal';
  document.querySelector('.left-rail').hidden = !active;
  document.querySelector('.right-rail').hidden = !active;
  document.querySelector('#assistant-caption').hidden = !currentSettings.info.subtitles;
}

function planMarkup(plan, className = 'assistant-plan') {
  if (!plan || !Array.isArray(plan.steps) || !plan.steps.length) return '';
  const count = plan.steps.length;
  const countLabel = count === 1 ? 'ШАГ' : count < 5 ? 'ШАГА' : 'ШАГОВ';
  return `<details class="${className}" open><summary><span class="plan-summary-copy"><span class="plan-kicker">ПЛАН ДЕЙСТВИЙ</span><b>${safe(plan.title || 'План действий')}</b></span><span class="plan-step-count">${count} ${countLabel}</span></summary><ol>${plan.steps.map((step) => `<li>${safe(step)}</li>`).join('')}</ol></details>`;
}

function renderHistory(messages) {
  const list = document.querySelector('#history-list');
  if (!messages.length) { list.innerHTML = `<div class="empty-state">${icon('spark',20)}<p>${ru.historyEmpty}</p></div>`; return; }
  list.innerHTML = messages.slice(-80).map((message) => {
    const time = new Date(message.time || Date.now()).toLocaleTimeString('ru-RU', { hour: '2-digit', minute: '2-digit' });
    return `<article class="message-row ${message.role === 'user' ? 'from-user' : 'from-assistant'}"><span class="message-avatar">${message.role === 'user' ? 'В' : 'J'}</span><div class="message-body"><div class="message-meta"><b>${message.role === 'user' ? ru.user : ru.assistant}</b><time>${time}</time>${message.streaming ? '<i class="streaming-label">ПЕЧАТАЕТ</i>' : ''}</div><p>${safe(message.text)}${message.streaming ? '<span class="inline-caret"></span>' : ''}</p>${message.role === 'assistant' ? `${verificationBadgeMarkup(message)}${sourcesMarkup(message.sources)}${planMarkup(message.plan, 'assistant-plan history-plan')}` : ''}</div></article>`;
  }).join('');
  if (historyOpen) list.scrollTop = list.scrollHeight;
}

function renderWidgets(data) {
  const info = currentSettings.info;
  const approvals = data.approvals || [];
  const approvalCard = document.querySelector('#approval-card');
  approvalCard.hidden = !info.approvals || !approvals.length;
  approvalCard.innerHTML = approvals.map((item) => {
    const p = item.preview || {};
    const details = [
      p.recipient ? `<div class="approval-field"><span>Получатель:</span> <b>${safe(p.recipient)}</b></div>` : '',
      p.targetPath ? `<div class="approval-field"><span>Путь:</span> <code>${safe(p.targetPath)}</code></div>` : '',
      p.scheduledTime ? `<div class="approval-field"><span>Время:</span> <b>${safe(p.scheduledTime)} ${safe(p.timezone || '')}</b></div>` : '',
      p.diffPreview ? `<pre class="approval-diff">${safe(p.diffPreview)}</pre>` : '',
    ].filter(Boolean).join('');
    return `<div class="approval-item"><div class="widget-topline"><span class="widget-icon approval-icon">${icon('shield',16)}</span><span class="eyebrow">${ru.approval}</span><span class="notification-dot"></span></div><div class="widget-main"><h3>${safe(item.title)}</h3><p>${safe(item.detail)}</p>${details}</div><div class="widget-source">${safe(item.source || 'Система')} <span>·</span> ${currentSettings.appearance.uiStyle === 'modern' ? 'Одноразовый токен' : 'NONCE VERIFIED'}</div><div class="approval-actions"><button data-action="respond-approval" data-id="${safe(item.id)}" data-approved="true">${ru.approve}</button><button data-action="respond-approval" data-id="${safe(item.id)}" data-approved="false">${ru.reject}</button></div></div>`;
  }).join('');
  const tasks = data.tasks || [];
  const taskCard = document.querySelector('#task-card');
  taskCard.hidden = !info.tasks || !tasks.length;
  taskCard.innerHTML = tasks.length ? `<div class="widget-topline"><span class="widget-icon task-icon">${icon('spark',15)}</span><span class="eyebrow">${ru.backgroundTask}</span><span class="task-progress-number">${tasks[0].progress}%</span></div><div class="widget-main"><h3>${safe(tasks[0].title)}</h3><p>${safe(tasks[0].detail)}</p></div><div class="progress-track"><i style="width:${Math.min(100, tasks[0].progress)}%"></i></div>` : '';
  const session = data.session || { requests: 0, averageSeconds: 0, uptime: '00:00:00' };
  document.querySelector('#session-uptime').textContent = `Сессия ${session.uptime}`;
  const sessionCard = document.querySelector('#session-card');
  sessionCard.hidden = !info.sessionStats;
  sessionCard.innerHTML = `<div class="session-heading"><span class="eyebrow" id="session-heading">${currentSettings.appearance.uiStyle === 'modern' ? 'Обзор сессии' : 'SESSION OVERVIEW'}</span><span class="session-dot"></span></div><div class="session-metrics"><div><b>${session.requests}</b><span>${currentSettings.appearance.uiStyle === 'modern' ? 'Запросов' : 'ЗАПРОСОВ'}</span></div><div><b>${Number(session.averageSeconds).toFixed(1)}<small>с</small></b><span>${currentSettings.appearance.uiStyle === 'modern' ? 'Средний ответ' : 'СРЕДНИЙ ОТВЕТ'}</span></div></div>`;
  const serviceCard = document.querySelector('#service-card');
  serviceCard.hidden = !info.serviceStatuses;
  serviceCard.innerHTML = `<div class="session-heading"><span class="eyebrow">${ru.services}</span><span class="all-good">${ru.systemNormal}</span></div>${(data.services || []).map((service) => `<div class="service-line"><span class="service-indicator ${service.online ? '' : 'is-offline'}"></span><span>${safe(service.name)}</span><b>${service.online ? 'OK' : 'OFF'}</b></div>`).join('')}`;
  document.querySelector('.right-rail').classList.toggle('has-no-widgets', approvalCard.hidden && taskCard.hidden && sessionCard.hidden && serviceCard.hidden);
}

function openSettings() {
  settingsOpen = true;
  const overlay = document.querySelector('#settings-overlay'); overlay.hidden = false;
  renderSettings(currentSettings);
  requestAnimationFrame(() => document.querySelector('#settings-panel').focus());
  document.body.classList.add('modal-open');
}
function closeSettings() {
  settingsOpen = false; document.querySelector('#settings-overlay').hidden = true;
  document.body.classList.remove('modal-open');
  document.querySelector('[data-action="open-settings"]').focus({ preventScroll: true });
}
function openHistory() {
  historyOpen = true;
  document.querySelector('#history-sheet').classList.add('is-open');
  document.querySelector('#history-sheet').setAttribute('aria-hidden', 'false');
  document.querySelector('#sheet-backdrop').hidden = false;
  renderHistory(snapshot.transcript || []);
  document.body.classList.add('sheet-open');
}
function closeHistory() {
  historyOpen = false; document.querySelector('#history-sheet').classList.remove('is-open');
  document.querySelector('#history-sheet').setAttribute('aria-hidden', 'true');
  document.querySelector('#sheet-backdrop').hidden = true;
  document.body.classList.remove('sheet-open');
}
function toast(message) {
  const node = document.querySelector('#toast'); clearTimeout(toastTimer);
  node.textContent = message; node.classList.add('is-visible');
  toastTimer = window.setTimeout(() => node.classList.remove('is-visible'), 2300);
}

function renderDebug() {
  const widget = document.querySelector('#debug-widget');
  widget.innerHTML = `<div class="debug-head" data-drag-handle><span><i></i> DEBUG <small>SIMULATION</small></span><button data-action="collapse-debug" aria-label="${ru.hide}">−</button></div><div class="debug-body"><label>Состояние<select id="debug-state"><option value="Standby">Standby</option><option value="WakeConfirmed">WakeConfirmed</option><option value="CapturingQuery">CapturingQuery</option><option value="Thinking">Thinking</option><option value="Speaking">Speaking</option><option value="DeviceError">DeviceError</option></select></label><label>Сигнал <span id="debug-signal-value">0.32</span><input id="debug-signal" type="range" min="0" max="100" value="32"></label><button class="debug-reset" data-action="clear-debug">Сбросить симуляцию</button></div>`;
}

store.subscribe((settings) => applySettings(settings));
assistantStore.subscribe((data) => renderSnapshot(data));
applySettings(store.get());

// Interaction handlers remain separate from rendering and never know about any transport.
document.addEventListener('click', (event) => {
  const button = event.target.closest('[data-action]'); if (!button) return;
  const action = button.dataset.action;
  if (['open-settings','open-history','respond-approval','stop','setting','preset','export-settings'].includes(action)) playUiCue();
  if (action === 'open-settings') openSettings();
  else if (action === 'close-settings') closeSettings();
  else if (action === 'open-history') openHistory();
  else if (action === 'close-history') closeHistory();
  else if (action === 'stop') assistantStore.cancel();
  else if (action === 'toggle-training') assistantStore.toggleTraining();
  else if (action === 'focus-input') document.querySelector('#command-text').focus();
  else if (action === 'setting') store.set(button.dataset.path, button.dataset.value);
  else if (action === 'preset') store.setPreset(button.dataset.value);
  else if (action === 'respond-approval') assistantStore.respondApproval(button.dataset.id, button.dataset.approved === 'true');
  else if (action === 'reset-settings') {
    if (window.confirm(ru.resetConfirm)) { store.reset(); toast('Настройки восстановлены'); }
  } else if (action === 'export-settings') {
    const blob = new Blob([store.export()], { type: 'application/json' }); const link = document.createElement('a');
    link.href = URL.createObjectURL(blob); link.download = 'jarvis-settings.json'; link.click(); URL.revokeObjectURL(link.href); toast(ru.exportDone);
  } else if (action === 'import-settings') document.querySelector('#settings-file').click();
  else if (action === 'collapse-debug') button.closest('.debug-widget').classList.toggle('is-collapsed');
  else if (action === 'clear-debug') { assistantStore.clearManualState(); document.querySelector('#debug-widget').classList.remove('is-collapsed'); }
  else if (action === 'toggle-connection') document.querySelector('#connection-popover').hidden = !document.querySelector('#connection-popover').hidden;
});

document.querySelector('#sheet-backdrop').addEventListener('click', closeHistory);

document.querySelector('#connection-button').addEventListener('click', () => {
  document.querySelector('#connection-popover').hidden = !document.querySelector('#connection-popover').hidden;
});

document.querySelector('#settings-scroll').addEventListener('change', (event) => {
  const el = event.target;
  if (el.matches('[data-action="setting-check"]')) store.set(el.dataset.path, el.checked);
  else if (el.matches('[data-action="setting-select"]')) store.set(el.dataset.path, el.value);
  else if (el.matches('[data-action="setting-range"]')) store.set(el.dataset.path, Number(el.value));
});
document.querySelector('#settings-scroll').addEventListener('input', (event) => {
  const el = event.target;
  if (!el.matches('[data-action="setting-range"]')) return;
  const value = Number(el.value); el.style.setProperty('--range-progress', `${(value - Number(el.min)) / (Number(el.max) - Number(el.min)) * 100}%`);
  const output = document.querySelector(`[data-range-value="${el.dataset.path}"]`); if (output) output.textContent = `${value}%`;
  store.set(el.dataset.path, value);
});

const commandInput = document.querySelector('#command-text');
const commandForm = document.querySelector('#command-form');
commandInput.addEventListener('input', () => {
  commandForm.querySelector('[type="submit"]').disabled = !commandInput.value.trim() || Boolean(snapshot.activeRequest);
});
commandInput.addEventListener('keydown', (event) => {
  if (event.key === 'Enter' && !event.isComposing) {
    event.preventDefault();
    commandForm.requestSubmit();
  }
});
commandForm.addEventListener('submit', (event) => {
  event.preventDefault(); const input = document.querySelector('#command-text');
  if (!input.value.trim() || snapshot.activeRequest) return;
  assistantStore.sendText(input.value);
  input.value = '';
  input.dispatchEvent(new Event('input', { bubbles: true }));
  input.focus({ preventScroll: true });
});
const mic = document.querySelector('#mic-control');
function pushStart(event) {
  if (event.button !== undefined && event.button !== 0) return;
  event.preventDefault(); if (pttDown) return;
  pttDown = true; mic.classList.add('is-pressed'); playUiCue(); tactileFeedback();
  try { mic.setPointerCapture(event.pointerId); } catch { /* Pointer capture not supported */ }
  assistantStore.pushToTalk(true);
}
function pushEnd() {
  if (!pttDown) return; pttDown = false; mic.classList.remove('is-pressed'); tactileFeedback(); assistantStore.pushToTalk(false);
}
mic.addEventListener('pointerdown', pushStart);
window.addEventListener('pointerup', pushEnd);
window.addEventListener('pointercancel', pushEnd);

document.querySelector('#settings-file').addEventListener('change', async (event) => {
  const file = event.target.files?.[0]; if (!file) return;
  try { store.replace(JSON.parse(await file.text())); toast(ru.importDone); }
  catch { toast(ru.importInvalid); }
  event.target.value = '';
});

window.addEventListener('keydown', (event) => {
  const target = event.target;
  const typing = target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement || target instanceof HTMLSelectElement || target?.isContentEditable;
  if (event.ctrlKey && event.shiftKey && event.code === 'Space' && app.dataset.overlay === 'true') { event.preventDefault(); app.classList.toggle('overlay-expanded'); return; }
  if ((event.ctrlKey || event.metaKey) && event.key === ',') { event.preventDefault(); settingsOpen ? closeSettings() : openSettings(); return; }
  if (event.key === 'Escape') {
    if (settingsOpen) { closeSettings(); return; }
    if (historyOpen) { closeHistory(); return; }
    if (snapshot.activeRequest) { assistantStore.cancel(); return; }
  }
  if (event.code === 'Space' && !typing && !event.repeat && !settingsOpen) { event.preventDefault(); pushStart({ button: 0, preventDefault() {}, pointerId: -1 }); }
});
window.addEventListener('keyup', (event) => { if (event.code === 'Space') pushEnd(); });

window.addEventListener('pointermove', (event) => {
  const rect = document.querySelector('#projection-stage').getBoundingClientRect();
  if (!rect.width || !rect.height) return;
  pointerX = Math.max(-1, Math.min(1, ((event.clientX - rect.left) / rect.width - 0.5) * 2));
  pointerY = Math.max(-1, Math.min(1, ((event.clientY - rect.top) / rect.height - 0.5) * 2));
  renderer.pointerX = pointerX; renderer.pointerY = pointerY;
  if (currentSettings.motion.cursorResponse) {
    app.style.setProperty('--pointer-x', pointerX.toFixed(3));
    app.style.setProperty('--pointer-y', pointerY.toFixed(3));
  }
});

// The debug panel is intentionally absent until explicitly enabled in settings.
let drag = null;
document.querySelector('#debug-widget').addEventListener('pointerdown', (event) => {
  if (!event.target.closest('[data-drag-handle]') || event.target.closest('button')) return;
  const rect = event.currentTarget.getBoundingClientRect(); drag = { x: event.clientX - rect.left, y: event.clientY - rect.top };
  event.currentTarget.setPointerCapture(event.pointerId);
});
document.querySelector('#debug-widget').addEventListener('pointermove', (event) => {
  if (!drag) return; const el = event.currentTarget; el.style.left = `${event.clientX - drag.x}px`; el.style.top = `${event.clientY - drag.y}px`; el.style.right = 'auto'; el.style.bottom = 'auto';
});
document.querySelector('#debug-widget').addEventListener('pointerup', () => { drag = null; });
document.querySelector('#debug-widget').addEventListener('change', (event) => {
  if (event.target.id === 'debug-state') assistantStore.setManualState(event.target.value, Number(document.querySelector('#debug-signal').value) / 100);
});
document.querySelector('#debug-widget').addEventListener('input', (event) => {
  if (event.target.id === 'debug-signal') {
    document.querySelector('#debug-signal-value').textContent = (Number(event.target.value) / 100).toFixed(2);
    const state = document.querySelector('#debug-state').value;
    if (state !== 'Standby') assistantStore.setManualState(state, Number(event.target.value) / 100);
  }
});

function updateClock() {
  const now = new Date(); const settings = currentSettings.info;
  const clock = document.querySelector('#top-clock');
  if (clock.hidden) return;
  const timeOptions = { hour: '2-digit', minute: '2-digit', hour12: false };
  if (settings.seconds) timeOptions.second = '2-digit';
  timeOptions.timeZone = 'Europe/Moscow';
  clock.querySelector('.clock-value').textContent = new Intl.DateTimeFormat('ru-RU', timeOptions).format(now);
  clock.querySelector('.clock-date').textContent = new Intl.DateTimeFormat('ru-RU', { weekday: 'long', day: 'numeric', month: 'long', timeZone: 'Europe/Moscow' }).format(now).replace(' г.', '').trim();
}
updateClock(); window.setInterval(updateClock, 1000);

// Keep a useful first-frame appearance: settings are read synchronously before the projection loop starts.
if (launchParams.get('overlay') === '1') { app.dataset.overlay = 'true'; document.body.classList.add('overlay-mode'); }
if (launchParams.get('display') === '1') app.dataset.display = 'true';
if (launchParams.get('mock') === '1') {
  app.dataset.demo = 'true';
  window.setTimeout(() => {
    assistantStore.setMockState({ speechState: 'WakeConfirmed' });
    window.setTimeout(() => assistantStore.setMockState({ speechState: 'Standby' }), 1250);
  }, 900);
}

let wakeLock = null;
async function requestDisplayWakeLock() {
  if (app.dataset.display !== 'true' || !('wakeLock' in navigator) || document.hidden) return;
  try { wakeLock = await navigator.wakeLock.request('screen'); } catch { /* Browser or platform may not allow wake lock. */ }
}
if (app.dataset.display === 'true') {
  window.addEventListener('pointerdown', requestDisplayWakeLock, { once: true });
  document.addEventListener('visibilitychange', () => { if (!document.hidden) requestDisplayWakeLock(); });
}
window.addEventListener('beforeunload', () => { renderer.destroy(); assistantStore.destroy(); wakeLock?.release(); audioContext?.close(); });