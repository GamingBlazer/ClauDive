// The host's connection to the desktop engine: `desktop-control.exe --bridge host`, one JSON message per line.
import { EventEmitter } from 'node:events';
import { spawn } from 'node:child_process';
import readline from 'node:readline';

const META = { 'io.modelcontextprotocol/protocolVersion': '2026-07-28', 'io.modelcontextprotocol/clientInfo': { name: 'claude-live', version: '0.1' }, 'io.modelcontextprotocol/clientCapabilities': {} };

export class Engine extends EventEmitter {
  constructor(exe) {
    super();
    this.n = 0; this.open = new Map(); this.ended = false;
    this.p = spawn(exe, ['--bridge', 'host'], { stdio: ['pipe', 'pipe', 'inherit'], windowsHide: true });
    this.p.stdin.on('error', () => { });
    readline.createInterface({ input: this.p.stdout }).on('line', l => this.#line(l));
    this.p.on('error', e => this.#end(e.message));
    this.p.on('exit', () => this.#end('the engine connection ended'));
  }
  #line(l) {
    let m; try { m = JSON.parse(l); } catch { return; }
    if (m.method) return void this.emit(m.method === 'live/event' ? 'event' : m.method, m.params);
    const o = this.open.get(m.id);
    if (!o) return;
    this.open.delete(m.id);
    m.error ? o.reject(new Error(m.error.message)) : o.resolve(m.result);
  }
  #end(why) {
    if (this.ended) return;
    this.ended = true;
    for (const o of this.open.values()) o.reject(new Error(why));
    this.open.clear();
    this.emit('end', why);
  }
  request(method, params = {}) {
    return new Promise((resolve, reject) => {
      if (this.ended) return reject(new Error('no engine'));
      const id = ++this.n;
      this.open.set(id, { resolve, reject });
      this.p.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
    });
  }
  /** A desktop tool, under the same rules as Claude's own calls. */
  async tool(name, args, generation) {
    const r = await this.request('tools/call', { name, arguments: args, _meta: { ...META, ...(generation ? { 'live/generation': generation } : {}) } });
    const text = (r.content || []).filter(c => c.type === 'text').map(c => c.text).join('\n');
    if (r.isError) throw new Error(text);
    return text;
  }
  close() { this.p.stdin.end(); }
}
