// The live assistant's host process. The desktop engine starts it with the first live task (`live.host` in config.json) and
// it leaves by itself after a while without work.
import { query } from '@anthropic-ai/claude-agent-sdk';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { load, save, effective, settingsPath, voiceKeyCode } from './settings.mjs';
import { Engine } from './engine.mjs';
import { Agent, options, findClaude } from './agent.mjs';
import { Narrator } from './narrator.mjs';
import { Speech } from './speech.mjs';
import { Assistant } from './assistant.mjs';
import { Ear } from './ear.mjs';
import { isStop } from './router.mjs';

const exe = process.env.DC_LIVE_ENGINE;
if (!exe) { console.error('DC_LIVE_ENGINE is not set: this process is started by the desktop engine'); process.exit(2); }
const file = process.env.DC_LIVE_SETTINGS || settingsPath();
const read = () => effective(load(file), { memoryGB: os.totalmem() / 2 ** 30, cores: os.cpus().length });
let settings = read();

// a small rotating log: times and kinds of events, never what was said, typed or read
const logFile = process.env.DC_LIVE_LOG;
const log = (...a) => { if (!logFile) return; try { if (fs.statSync(logFile, { throwIfNoEntry: false })?.size > 1e6) fs.renameSync(logFile, logFile + '.1'); fs.appendFileSync(logFile, `${new Date().toISOString()} ${a.join(' ')}\n`); } catch { } };

const cwd = path.join(os.tmpdir(), 'computer-use-live'); // an empty folder of its own: no project is picked up by accident
fs.mkdirSync(cwd, { recursive: true });

const key = process.env.DC_LIVE_EXEC_KEY;
const engine = new Engine(exe);
for (const k of ['DC_LIVE_HOST_KEY', 'DC_LIVE_EXEC_KEY']) delete process.env[k]; // for nobody else we start
const speech = new Speech(exe, settings.narration); // its process starts with the first sentence
const narrator = new Narrator(speech);
const ear = new Ear(exe, { isStop }); // its process starts the first time the user, having allowed it, wants to speak
const claude = findClaude();
const newAgent = () => {
  const a = new Agent(query, options({ settings, exe, claude, cwd, key }), { allowOverage: settings.allowOverage });
  for (const k of ['begin', 'tool', 'tool-end', 'result', 'blocked', 'end']) a.on(k, x => log('claude', k, x?.name ?? x?.ok ?? '', k === 'blocked' || k === 'end' ? x : ''));
  return a;
};
const assistant = new Assistant({ engine, newAgent, narrator, settings, ear });
assistant.on('log', m => log('error', m));
assistant.on('route', t => log('route', t));

let leave;
const stay = () => { clearTimeout(leave); leave = setTimeout(() => (assistant.working || assistant.task ? stay() : quit()), settings.keepWarmMinutes * 60000); };
function quit() { log('leaving'); assistant.close(); speech.close(); ear.close(); engine.close(); setTimeout(() => process.exit(0), 300); }
const configure = () => {
  engine.request('live/config', { idleSeconds: settings.idleSeconds, voiceKey: assistant.mayListen ? voiceKeyCode(settings.pushToTalk) : 0, pointer: settings.pointer }).catch(e => log('config', e.message));
};
engine.on('live/hello', () => { log('connected'); configure(); });
// the gear opens the settings file; what is saved there counts at once
assistant.on('settings', () => {
  if (!fs.existsSync(file)) save(load(file), file);
  spawn(path.join(process.env.SystemRoot || 'C:\\Windows', 'notepad.exe'), [file], { detached: true, stdio: 'ignore' }).unref();
});
let again;
fs.mkdirSync(path.dirname(file), { recursive: true });
fs.watch(path.dirname(file), (_, name) => {
  if (name !== path.basename(file)) return;
  clearTimeout(again);
  again = setTimeout(() => { settings = read(); assistant.use(settings); speech.configure(settings.narration); configure(); log('settings read again'); }, 300);
});
engine.on('event', e => { log('event', e.event, e.phase ?? '', e.tool ?? '', e.ms ?? ''); stay(); });
engine.on('end', why => { log('engine', why); quit(); });
assistant.warm();
stay();
