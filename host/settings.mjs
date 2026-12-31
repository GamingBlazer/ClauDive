// Local, versioned settings of the live assistant. No secrets here: keys belong in Windows' own protected storage.
import fs from 'node:fs';
import path from 'node:path';

export const VERSION = 1;
export const DEFAULTS = {
  version: VERSION,
  activation: 'auto', // auto: speech and microphone come on with a task, once allowed below; manual: only when switched on; silent: never
  consent: { narration: false, microphone: false, cloudSpeech: false }, // nothing speaks or listens before the user said so
  model: 'claude-sonnet-5-6',
  effort: 'low',
  allowOverage: false, // stop rather than go past the plan's included use
  narration: { verbosity: 'normal', voice: '', rate: 1, volume: 100 }, // verbosity: quiet (results and questions) | normal | detailed
  followUpSeconds: 20, // after a task: how long the assistant stays for another sentence
  answerSeconds: 45, // how long a spoken question waits for an answer before it goes back to the terminal
  keepWarmMinutes: 10,
  maxContextTokens: 80000, // a new task starts a fresh conversation above this
  idleSeconds: 600, // longest silence inside a live task before the desktop is given back
  pushToTalk: 'RightCtrl',
  profile: 'auto', // auto | lite | balanced: how much of the PC the assistant may take
  handsFree: false, // experimental: listen during the whole task without the key (echo cancellation is not proven yet)
  pointer: { mode: 'animated', color: '', size: 28, opacity: 0.95, label: true, highlight: true },
};

const isObj = v => v && typeof v === 'object' && !Array.isArray(v);
/** Known keys of the right type win over the defaults; everything else is ignored. */
export function merge(base, over) {
  const out = {};
  for (const [k, v] of Object.entries(base)) {
    const o = isObj(over) ? over[k] : undefined;
    out[k] = isObj(v) ? merge(v, o) : (typeof o === typeof v ? o : v);
  }
  return out;
}

export const settingsPath = () => path.join(process.env.LOCALAPPDATA || '.', 'ComputerUseLive', 'settings.json');

export function load(file = settingsPath()) {
  let raw;
  try { raw = fs.readFileSync(file, 'utf8'); } catch { return structuredClone(DEFAULTS); }
  let v;
  try { v = JSON.parse(raw.replace(/^\uFEFF/, '')); } catch { v = null; }
  if (!isObj(v) || v.version !== VERSION) {
    // unreadable or from another version: keep the user's file, go on with what is still valid
    try { fs.copyFileSync(file, `${file}.${isObj(v) ? `v${v.version}` : 'broken'}.bak`); } catch { }
  }
  return { ...merge(DEFAULTS, v), version: VERSION };
}

export function save(s, file = settingsPath()) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const tmp = `${file}.${process.pid}.tmp`;
  fs.writeFileSync(tmp, JSON.stringify(s, null, 2));
  fs.renameSync(tmp, file);
}

/** The settings in force: 'lite' gives up what costs memory or drawing, never anything about stopping or safety. */
export function effective(s, { memoryGB, cores }) {
  const lite = s.profile === 'lite' || (s.profile === 'auto' && (memoryGB < 9 || cores <= 4));
  return lite ? { ...s, lite, keepWarmMinutes: Math.min(s.keepWarmMinutes, 2), pointer: { ...s.pointer, mode: s.pointer.mode === 'animated' ? 'instant' : s.pointer.mode } } : { ...s, lite };
}

const KEYS = { RightCtrl: 0xA3, RightShift: 0xA1, RightAlt: 0xA5, Pause: 0x13, ScrollLock: 0x91, Insert: 0x2D, Menu: 0x5D };
export const voiceKeyCode = name => KEYS[name] ?? (/^F([1-9]|1\d|2[0-4])$/.test(name) ? 0x6F + Number(name.slice(1)) : 0);
