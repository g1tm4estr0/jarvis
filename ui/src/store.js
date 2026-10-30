// ui/src/store.js
export const SETTINGS_VERSION = 3;
const STORAGE_KEY = 'jarvis-ui-settings';
const isOverlayParam = typeof window !== 'undefined' && new URLSearchParams(window.location.search).get('overlay') === '1';

export const defaults = {
  version: SETTINGS_VERSION,
  appearance: {
    uiStyle: 'iron', projection: 'jarvis', preset: 'standard', background: 'workshop',
    hudDecoration: 'full', modernTheme: 'dark', projectionBrightness: 92, coreBrightness: 88, projectionSize: 100,
  },
  info: {
    dialogMode: 'latest', subtitles: true, statusText: true, approvals: true, tasks: true,
    serviceStatuses: true, connection: true, clock: true, seconds: false,
    sessionStats: true, greeting: true, hotkeys: false,
  },
  motion: {
    animations: isOverlayParam ? 'calm' : 'full',
    cursorResponse: !isOverlayParam,
    sounds: false,
    volume: 35,
    vibration: true,
    quality: isOverlayParam ? 'eco' : 'medium',
  },
  controls: { pttKey: 'Space' },
  developer: { debug: false, fps: false, mockMode: false },
};

const enumValues = {
  'appearance.uiStyle': ['iron', 'modern'],
  'appearance.projection': ['jarvis', 'ultron'],
  'appearance.preset': ['clean', 'minimal', 'standard', 'full', 'custom'],
  'appearance.background': ['workshop', 'grid', 'dark', 'gradient', 'black'],
  'appearance.hudDecoration': ['thin', 'full'],
  'appearance.modernTheme': ['dark', 'light'],
  'motion.animations': ['off', 'calm', 'full'],
  'motion.quality': ['auto', 'ultra', 'high', 'medium', 'eco'],
  'info.dialogMode': ['latest', 'all', 'subtitles'],
};
const allowedPaths = new Set(Object.keys(enumValues).concat([
  'appearance.projectionBrightness', 'appearance.coreBrightness', 'appearance.projectionSize',
  'info.subtitles', 'info.statusText', 'info.approvals', 'info.tasks', 'info.serviceStatuses',
  'info.connection', 'info.clock', 'info.seconds', 'info.sessionStats', 'info.greeting', 'info.hotkeys',
  'motion.cursorResponse', 'motion.sounds', 'motion.volume', 'motion.vibration', 'developer.debug', 'developer.fps', 'developer.mockMode',
]));
const clone = (v) => JSON.parse(JSON.stringify(v));

function clampNumber(value, fallback, min, max) {
  const n = Number(value);
  return Number.isFinite(n) ? Math.max(min, Math.min(max, n)) : fallback;
}
function sanitize(input) {
  const safe = clone(defaults);
  if (!input || typeof input !== 'object' || Array.isArray(input)) return safe;
  for (const [path, choices] of Object.entries(enumValues)) {
    const [group, key] = path.split('.');
    if (choices.includes(input?.[group]?.[key])) safe[group][key] = input[group][key];
  }
  for (const [path, [min, max]] of Object.entries({
    'appearance.projectionBrightness': [15, 120], 'appearance.coreBrightness': [10, 120],
    'appearance.projectionSize': [70, 125], 'motion.volume': [0, 100],
  })) {
    const [group, key] = path.split('.');
    safe[group][key] = clampNumber(input?.[group]?.[key], safe[group][key], min, max);
  }
  for (const path of allowedPaths) {
    const [group, key] = path.split('.');
    if (enumValues[path] || path.includes('Brightness') || path.includes('Size') || path.endsWith('volume')) continue;
    if (typeof safe[group][key] === 'boolean' && typeof input?.[group]?.[key] === 'boolean') safe[group][key] = input[group][key];
  }
  safe.version = SETTINGS_VERSION;
  return safe;
}

function migrate(raw) {
  if (!raw || typeof raw !== 'object') return raw;
  const copy = { ...raw };
  if (copy.version === 1) {
    copy.appearance = { ...copy.appearance, projection: copy.appearance?.projection === 'consciousness' ? 'ultron' : copy.appearance?.projection };
    copy.version = 2;
  }
  if (copy.version === 2) {
    copy.developer = { ...copy.developer, mockMode: copy.developer?.mockMode ?? false };
    copy.version = 3;
  }
  return copy;
}

export function loadSettings() {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    return sanitize(raw ? migrate(JSON.parse(raw)) : defaults);
  } catch {
    return clone(defaults);
  }
}

export function createSettingsStore() {
  let value = loadSettings();
  const listeners = new Set();
  let saveTimer = 0;
  const notify = () => listeners.forEach((listener) => listener(value));
  const persist = () => {
    clearTimeout(saveTimer);
    saveTimer = window.setTimeout(() => {
      try { localStorage.setItem(STORAGE_KEY, JSON.stringify(value)); } catch { /* storage may be unavailable */ }
    }, 180);
  };
  return {
    get: () => value,
    subscribe(listener) { listeners.add(listener); return () => listeners.delete(listener); },
    set(path, next) {
      if (!allowedPaths.has(path)) return;
      const [group, key] = path.split('.');
      if (enumValues[path] && !enumValues[path].includes(next)) return;
      if (typeof defaults[group][key] === 'boolean' && typeof next !== 'boolean') return;
      if (typeof defaults[group][key] === 'number' && !Number.isFinite(Number(next))) return;
      const nextValue = clone(value);
      nextValue[group][key] = typeof defaults[group][key] === 'number' ? Number(next) : next;
      if (path === 'appearance.uiStyle') {
        if (next === 'modern' && !['gradient', 'black', 'dark'].includes(nextValue.appearance.background)) nextValue.appearance.background = 'gradient';
        if (next === 'iron' && !['workshop', 'grid', 'dark'].includes(nextValue.appearance.background)) nextValue.appearance.background = 'workshop';
      }
      if (!path.startsWith('appearance.preset') && path.startsWith('appearance.')) nextValue.appearance.preset = 'custom';
      if (path.startsWith('info.')) nextValue.appearance.preset = 'custom';
      value = sanitize(nextValue);
      persist(); notify();
    },
    setPreset(preset) {
      const config = {
        clean: { subtitles: false, statusText: false, approvals: false, tasks: false, serviceStatuses: false, connection: false, clock: false, seconds: false, sessionStats: false, greeting: false, hotkeys: false },
        minimal: { subtitles: true, statusText: true, approvals: false, tasks: false, serviceStatuses: false, connection: false, clock: true, seconds: false, sessionStats: false, greeting: false, hotkeys: false },
        standard: { subtitles: true, statusText: true, approvals: true, tasks: true, serviceStatuses: true, connection: true, clock: true, seconds: false, sessionStats: true, greeting: true, hotkeys: false },
        full: { subtitles: true, statusText: true, approvals: true, tasks: true, serviceStatuses: true, connection: true, clock: true, seconds: true, sessionStats: true, greeting: true, hotkeys: true },
      };
      if (preset === 'custom' || !config[preset]) return;
      const nextValue = clone(value);
      nextValue.appearance.preset = preset;
      nextValue.info = { ...nextValue.info, ...config[preset] };
      value = sanitize(nextValue); persist(); notify();
    },
    replace(candidate) { value = sanitize(migrate(candidate)); persist(); notify(); },
    reset() { value = clone(defaults); persist(); notify(); },
    export() { return JSON.stringify(value, null, 2); },
  };
}