// Speech by the engine's own exe (`--speak`): the voices Windows already has, no download, no network, no cost.
import { EventEmitter } from 'node:events';
import { spawn } from 'node:child_process';
import readline from 'node:readline';

export class Speech extends EventEmitter {
  constructor(exe, { voice = '', rate = 1, volume = 100 } = {}) {
    super();
    Object.assign(this, { exe, cfg: { op: 'config', voice, rate, volume } });
  }
  configure({ voice = '', rate = 1, volume = 100 }) { this.cfg = { op: 'config', voice, rate, volume }; this.#write(this.cfg); }
  #start() {
    if (this.p) return;
    const p = this.p = spawn(this.exe, ['--speak'], { stdio: ['pipe', 'pipe', 'ignore'], windowsHide: true });
    p.stdin.on('error', () => { });
    p.on('error', () => this.#gone(p));
    p.on('exit', () => this.#gone(p));
    readline.createInterface({ input: p.stdout }).on('line', l => { let m; try { m = JSON.parse(l); } catch { return; } this.emit(m.ev, m.id, m); });
    this.#write(this.cfg);
  }
  #gone(p) { if (this.p === p) { this.p = null; this.emit('fail'); } } // started again with the next sentence
  #write(m) { this.p?.stdin.write(JSON.stringify(m) + '\n'); }
  say(id, text) { this.#start(); this.#write({ op: 'say', id, text }); }
  stop() { this.#write({ op: 'stop' }); }
  close() { this.p?.stdin.end(); }
}
