// Turns Claude's streamed, user-facing text into short spoken pieces, and keeps the queue short and current.
import { EventEmitter } from 'node:events';

/** Speakable form: no markup, links, paths, code or long numbers. */
export function speakable(text) {
  return text
    .replace(/```[\s\S]*?(?:```|$)/g, ' ').replace(/`([^`]*)`/g, '$1')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1').replace(/https?:\/\/\S+/g, 'a link')
    .replace(/\b[A-Za-z]:\\(?:[^\s\\]+\\)*([^\s\\]*)/g, '$1')
    .replace(/\b(?:sk|pk|ghp|xox[a-z]|AKIA)[-_A-Za-z0-9]{12,}\b/g, 'a key')
    .replace(/\b\d(?:[ -]?\d){8,}\b/g, 'a long number')
    .replace(/^\s*(?:[-*•]|\d+[.)]|#+)\s+/gm, '').replace(/[*_#|<>~]+/g, ' ').replace(/\s+/g, ' ').trim();
}

/** Collects text deltas and gives out whole sentences, or whole clauses of a long one. */
export class Clauses {
  constructor() { this.buf = ''; }
  push(delta) {
    this.buf += delta;
    const out = [];
    for (;;) {
      if (/```/.test(this.buf) && (this.buf.match(/```/g).length % 2)) break; // inside a code block
      let m = this.buf.match(/^([\s\S]*?(?:[.!?।]+["')\]]*(?=\s)|\n))/);
      // "e.g. ", "Mr. ", "3. " are no sentence ends
      if (m && /(?:\b(?:e\.g|i\.e|mr|mrs|dr|vs|no|etc)|^\s*\d+)\.$/i.test(m[1])) {
        const rest = this.buf.slice(m[1].length).match(/^([\s\S]*?(?:[.!?।]+["')\]]*(?=\s)|\n))/);
        m = rest ? [m[1] + rest[1], m[1] + rest[1]] : null;
      }
      if (!m && this.buf.length > 90) m = this.buf.match(/^([\s\S]{40,}?[,;:](?=\s))/);
      if (!m) break;
      out.push(m[1]);
      this.buf = this.buf.slice(m[1].length);
    }
    return out.map(s => s.trim()).filter(Boolean);
  }
  flush() { const r = this.buf.trim(); this.buf = ''; return r ? [r] : []; }
}

/**
 * The queue in front of a speech provider ({ say(id, text), stop(), on('start'|'end', id) }).
 * kind: 'progress' may be dropped when speech falls behind; 'result', 'question' and 'local' are always said.
 */
export class Narrator extends EventEmitter {
  constructor(provider, { now = () => Date.now(), max = 3 } = {}) {
    super();
    this.p = provider; this.now = now; this.max = max;
    this.queue = []; this.current = null; this.id = 0; this.recent = new Map(); this.on_ = false; this.verbosity = 'normal';
    provider?.on('end', id => { if (this.current?.id === id) { this.current = null; this.#next(); } });
    provider?.on('fail', () => { this.queue = []; this.current = null; this.emit('speaking', false); });
  }
  get speaking() { return !!this.current; }
  set enabled(on) { this.on_ = !!on; if (!on) this.stop(); }
  get enabled() { return this.on_ && !!this.p; }
  say(text, kind = 'progress') {
    if (!this.enabled || (this.verbosity === 'quiet' && kind === 'progress')) return false;
    const t = speakable(text);
    if (!/[\p{L}\p{N}]/u.test(t)) return false;
    const key = t.toLowerCase().replace(/[^\p{L}\p{N} ]/gu, ''), at = this.now();
    for (const [k, when] of this.recent) if (at - when > 20000) this.recent.delete(k);
    if (this.recent.has(key)) return false;
    this.recent.set(key, at);
    this.queue.push({ id: ++this.id, text: t, kind });
    while (this.queue.length > this.max) {
      const i = this.queue.findIndex(q => q.kind === 'progress');
      if (i < 0) break;
      this.queue.splice(i, 1);
    }
    this.#next();
    return true;
  }
  #next() {
    if (this.current || !this.queue.length) { if (!this.current) this.emit('speaking', false); return; }
    this.current = this.queue.shift();
    this.p.say(this.current.id, this.current.text);
    this.emit('speaking', true);
  }
  /** Silence now; nothing that was waiting is said later. */
  stop() {
    this.queue = [];
    if (this.current) { this.current = null; this.p.stop(); this.emit('speaking', false); }
  }
}
