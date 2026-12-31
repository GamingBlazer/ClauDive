// The microphone side: the engine's exe with `--listen`. Offline recognition with what Windows has; English only.
// Other recognisers (Sarvam for Tamil and Tanglish) plug in here with the same events once a key is there.
import { EventEmitter } from 'node:events';
import { spawn } from 'node:child_process';
import readline from 'node:readline';

/** Sentences the recogniser should expect word for word; all of them are understood by router.mjs. */
export const PHRASES = ['stop', 'stop it', 'stop now', 'cancel', 'cancel the task', 'pause', 'wait', 'wait a moment', 'hold on', 'continue', 'resume', 'go on', 'go ahead', 'yes', 'no', 'be quiet', 'speak again',
  'mute the microphone', 'hide the panel', 'show the panel', 'scroll down', 'scroll up', 'scroll down a little', 'scroll down a lot'];

/** Is a recognised sentence good enough to act on? Stopping is always safe, so it needs less. */
export const isSure = (m, stop) => m.confidence >= (stop ? 0.35 : m.command ? 0.6 : 0.7);

/** Events: 'heard' ({text, final, sure}), 'speech' (someone began to speak), 'change', 'fail' (message). */
export class Ear extends EventEmitter {
  constructor(exe, { isStop, start = spawn, longest = 60000 } = {}) {
    super();
    Object.assign(this, { exe, isStop, spawn: start, longest, listening: false, level: 0, byKey: false });
  }
  #open() {
    if (this.p) return;
    const p = this.p = this.spawn(this.exe, ['--listen'], { stdio: ['pipe', 'pipe', 'ignore'], windowsHide: true });
    p.stdin.on('error', () => { });
    const gone = () => { if (this.p === p) { this.p = null; this.#set(false); } };
    p.on('error', gone); p.on('exit', gone);
    readline.createInterface({ input: p.stdout }).on('line', l => { let m; try { m = JSON.parse(l); } catch { return; } this.#on(m); });
    this.#write({ op: 'config', phrases: PHRASES, dictation: true });
  }
  #write(m) { this.p?.stdin.write(JSON.stringify(m) + '\n'); }
  #set(on) { if (!on) this.level = 0; if (this.listening !== on) { this.listening = on; this.emit('change'); } }
  #on(m) {
    if (m.ev === 'state') this.#set(m.listening);
    else if (m.ev === 'level') { this.level = m.v; this.emit('change'); }
    else if (m.ev === 'speech') this.emit('speech');
    else if (m.ev === 'heard') this.emit('heard', { text: m.text, final: true, sure: isSure(m, this.isStop(m.text)) });
    else if (m.ev === 'error') this.emit('fail', m.message);
  }
  /** `held`: push-to-talk, for as long as the key is down. Otherwise until stop(). */
  start(held = false) {
    this.byKey = held; this.#open(); this.#write({ op: 'start' });
    clearTimeout(this.limit);
    this.limit = setTimeout(() => this.stop(), held ? this.longest : 10 * 60000); // a release that never arrives must not leave the microphone open
  }
  stop() { clearTimeout(this.limit); this.#write({ op: 'stop' }); }
  close() { clearTimeout(this.limit); this.p?.stdin.end(); }
}
