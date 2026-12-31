// The coordinator: one task at a time, one Claude session, and everything the user says about it while it runs.
import { EventEmitter } from 'node:events';
import { route, isStop } from './router.mjs';
import { Clauses } from './narrator.mjs';

const sleep = ms => new Promise(r => setTimeout(r, ms));
const NOTE = {
  question: '[The user asks this while you work. Answer in one sentence, then go on with the task.]',
  addition: '[The user adds this to the same task while you work.]',
  correction: '[The user corrects you. What you were doing is wrong: change course now. Look at the screen first if something may be half done.]',
  redirect: '[The user drops what you were doing and wants this instead. Do not go on with the old work. Look at the screen first.]',
  answer: '[The user answers your question.]',
  relayed: '[The session that gave you this task passes on what the user answered to your question. It counts for that question only, not as leave for anything else.]',
  task: '[The user says this after the last task. Look at the screen first if you need to know what is there.]',
  resume: '[The user says: go on. The screen may have changed: look at it first, check what is already done, and do only the rest.]',
};

export class Assistant extends EventEmitter {
  /** `newAgent()` makes a Claude session; `ear` (optional) is the microphone side, see ear.mjs. */
  constructor({ engine, newAgent, narrator, settings, ear = null, grace = 400, patience = 1500 }) {
    super();
    Object.assign(this, { engine, newAgent, narrator, settings, ear, grace, patience });
    this.agent = null; this.task = null; this.generation = 0;
    this.working = false; this.paused = false; this.stopped = false; this.asked = null; this.cutting = null;
    this.notes = []; this.actions = []; this.clauses = new Clauses(); this.spoken = '';
    this.view = { visible: false, transcript: '', partial: false, assistant: '', task: '', app: '', error: '' };
    this.use(settings);
    narrator.on('speaking', on => { if (!on) this.quietSince = Date.now(); this.ui(); });
    ear?.on('change', () => this.ui());
    ear?.on('fail', m => { this.view.error = m.slice(0, 120); this.ui(); });
    ear?.on('heard', h => this.#heard(h).catch(err => this.emit('log', `heard: ${err.message}`)));
    engine.on('event', e => this.onEvent(e).catch(err => this.emit('log', `event ${e.event}: ${err.message}`)));
  }

  /** Settings, at the start and again whenever the user changed them. */
  use(settings) {
    this.settings = settings;
    this.narrator.verbosity = settings.narration.verbosity;
    this.narrator.enabled = settings.activation === 'auto' && settings.consent.narration;
    if (!this.mayListen) this.ear?.stop();
  }

  // ---------- Claude ----------

  /** A session that is there before it is needed: its start is most of the waiting time. */
  warm() {
    if (this.barred && Date.now() < this.barred.until && !this.settings.allowOverage) return null;
    this.barred = null;
    if (this.agent && !this.agent.closed) return this.agent;
    const a = this.agent = this.newAgent();
    a.on('begin', () => { if (!this.cutting) { this.spoken = ''; this.ui(); } });
    a.on('text', t => this.#text(a, t));
    a.on('text-end', () => { if (a === this.agent && !this.cutting) for (const c of this.clauses.flush()) this.#speak(c); });
    a.on('result', r => this.#result(a, r).catch(err => this.emit('log', `result: ${err.message}`)));
    a.on('blocked', (why, until) => {
      if (a !== this.agent) return;
      this.agent = null;
      this.barred = { why, until: until || Date.now() + 15 * 60000 }; // no new session that would run into (or be charged for) the same
      if (this.working || this.task) this.#fail(`it cannot work now: ${why}`);
    });
    a.on('end', why => { if (a === this.agent) { this.agent = null; if (this.working) this.#fail(why); } });
    return a;
  }

  #text(a, t) {
    if (a !== this.agent || this.cutting) return; // from a turn the user has ended
    this.spoken += t;
    this.view.assistant = this.spoken.replace(/\bASK:\s*/g, '').slice(-300);
    for (const c of this.clauses.push(t)) this.#speak(c);
    this.ui();
  }

  #speak(clause) {
    if (this.ear?.byKey && this.ear.listening) return; // the user is talking: our voice would end up in their sentence. The panel shows it
    const q = clause.match(/^ASK:\s*([\s\S]+)$/);
    this.narrator.say(q ? q[1] : clause, q ? 'question' : this.finished ? 'result' : 'progress');
  }

  #send(kind, text, priority) {
    this.finished = false; this.asked = null; this.said = true;
    this.working = true;
    clearTimeout(this.followUp); clearTimeout(this.answerTimer);
    const agent = this.warm();
    if (!agent) return void this.#fail(`it cannot work now: ${this.barred.why}`);
    const before = this.lost ? `[Your earlier conversation about this was cut off. The task was: ${this.lost.task}. ${this.lost.done} Look at the screen first.]\n` : '';
    this.lost = null;
    agent.send(`${before}${NOTE[kind] ? NOTE[kind] + '\n' : ''}${text}`, priority);
    if (!this.task) this.engine.request('live/busy', { busy: true }).catch(() => { });
    this.ui();
  }

  /** Ends the running turn and swallows what is still coming from it. */
  async #cut() {
    this.narrator.stop();
    this.clauses = new Clauses();
    if (!this.working || !this.agent) return;
    if (this.cutting) return this.cutting.promise;
    let done;
    const promise = new Promise(r => { done = r; });
    this.cutting = { promise, done };
    const a = this.agent;
    await Promise.race([a.interrupt(), sleep(this.patience)]);
    await Promise.race([promise, sleep(this.patience)]);
    if (this.cutting && !this.cutting.over && a === this.agent) {
      // it did not confirm: a turn that may still be running must not act later on, so the session goes
      this.emit('log', 'interrupt not confirmed: new session');
      this.agent = null; a.close();
      this.lost = { task: this.task?.objective ?? this.lastTask ?? '', done: this.#doneSoFar() };
    }
    this.cutting = null;
    this.working = false;
    done();
  }

  async #result(a, r) {
    if (a !== this.agent) return;
    if (this.cutting) { this.cutting.over = true; return this.cutting.done(); }
    if (a.unread > 0) return; // something the user said meanwhile is answered next
    if (this.said) {
      this.said = false;
      let more = false;
      const seen = () => { more = true; };
      a.once('begin', seen);
      await sleep(this.grace);
      a.off('begin', seen);
      if (more || a.unread > 0 || this.cutting || a !== this.agent) return;
    }
    if (!r.ok) return this.#fail(r.text || 'the turn failed');
    this.working = false;
    const ask = r.text.match(/(?:^|\n)\s*ASK:\s*([\s\S]+)$/);
    if (ask) {
      this.asked = ask[1].trim();
      this.ui();
      if (this.ear && this.mayListen) this.answerTimer = setTimeout(() => this.#handBackQuestion(), this.settings.answerSeconds * 1000);
      else await this.#handBackQuestion();
      return;
    }
    await this.#finishDesktop(r.text);
    await this.#report(r.text || 'Done.');
    this.#linger();
  }

  async #handBackQuestion() {
    const q = this.asked;
    if (!q) return;
    await this.#finishDesktop('Waiting for an answer');
    this.open = this.task?.id;
    if (this.task) await this.#report(`NEEDS AN ANSWER: ${q}\nThe task is not finished. Ask the user this in the conversation, then call live_task again with reply_to "${this.task.id}" and their answer as the objective.`);
    this.#linger();
  }

  /** Claude normally calls finish itself; when it did not, the desktop is given back here. */
  async #finishDesktop(summary) {
    if (this.actions.length && !this.actions.some(x => x.tool === 'finish')) await this.engine.tool('finish', { summary: String(summary).slice(0, 80) }).catch(() => { });
  }

  // ---------- the session that asked ----------

  async #report(text, error = false) {
    const t = this.task;
    if (!t) { this.notes.push(text); return; }
    this.task = null;
    const notes = this.notes.splice(0);
    const full = `${notes.length ? `Since the last live task the user also had this done by talking to the live assistant:\n- ${notes.join('\n- ')}\n\nThis task: ` : ''}${text}`;
    await this.engine.request('live/task_result', { task: t.id, text: full, error }).catch(e => this.emit('log', e.message));
    this.view.task = '';
  }

  #doneSoFar() {
    const d = this.actions.filter(x => x.phase === 'completed' && x.tool !== 'finish').map(x => x.target ? `${x.tool} ${x.target}` : x.tool);
    const cut = [...this.actions.filter(x => x.phase !== 'completed'), ...(this.current ? [this.current] : [])].slice(-1).map(x => `${x.tool}${x.target ? ' ' + x.target : ''} was interrupted and may have taken effect.`).join('');
    return (d.length ? `Completed before that: ${d.slice(-8).join('; ')}. Nothing was undone.` : cut ? '' : 'Nothing had been done yet.') + (cut ? ' ' + cut : '');
  }

  async #fail(why) {
    this.working = false; this.cutting?.done(); this.cutting = null;
    this.view.error = why.slice(0, 120);
    this.narrator.stop();
    this.narrator.say('Sorry, I could not go on.', 'local');
    await this.#finishDesktop('Stopped by an error');
    await this.#report(`The live assistant could not finish: ${why}. ${this.#doneSoFar()} Check the screen, then go on with the ordinary desktop tools or tell the user.`, true);
    this.#linger();
  }

  #linger() {
    clearTimeout(this.followUp);
    this.ui();
    this.followUp = setTimeout(() => {
      if (this.working || this.task) return;
      if (this.narrator.speaking) return this.#linger();
      this.asked = null;
      this.engine.request('live/busy', { busy: false }).catch(() => { });
      this.ear?.stop();
      Object.assign(this.view, { visible: false, transcript: '', assistant: '', error: '' });
      this.ui();
      this.emit('idle');
    }, this.settings.followUpSeconds * 1000);
  }

  // ---------- events of the engine ----------

  async onEvent(e) {
    if (e.generation) this.generation = Math.max(this.generation, e.generation);
    switch (e.event) {
      case 'task.start': return this.#start(e);
      case 'task.cancel':
        if (this.task?.id !== e.task) return;
        this.task = null;
        await this.#cut();
        return this.#linger();
      case 'user.text': return this.hear(e.text, e);
      case 'voice.key': return e.down ? this.#talk(true) : this.ear?.stop();
      case 'alone': // the last terminal session has closed: nobody to work for
        this.task = null;
        await this.#cut();
        return this.#linger();
      case 'stopped': return e.source === 'voice' ? undefined : this.#stopped();
      case 'action': return this.#action(e);
      case 'ui.action': return this.#button(e.action);
    }
  }

  async #start(e) {
    const old = this.agent;
    if (this.working) await this.#cut();
    // only an answer to the question that is really open counts as one; anything else is a task like every other
    const answer = !!e.reply_to && e.reply_to === this.open && !!this.agent;
    if (!answer && old && !this.working && old.tokens > this.settings.maxContextTokens) { this.agent = null; old.close(); }
    this.open = null; this.lost = null;
    this.task = { id: e.task, objective: e.objective }; this.lastTask = e.objective;
    this.actions = []; this.current = null; this.paused = false; this.stopped = false;
    Object.assign(this.view, { visible: true, task: e.objective.slice(0, 160), assistant: '', transcript: '', error: '', app: '' });
    if (this.settings.activation === 'auto' && this.settings.handsFree && this.mayListen) this.ear?.start();
    this.narrator.say(answer ? 'Thanks.' : 'Okay.', 'local'); // heard at once, long before the first model answer
    const extra = [e.context && `What you need to know: ${e.context}`, e.constraints && `Limits and approvals: ${e.constraints}`].filter(Boolean).join('\n');
    this.#send(answer ? 'relayed' : '', `${answer ? '' : 'New task from the user: '}${e.objective}${extra ? '\n' + extra : ''}`);
  }

  #action(e) {
    if (e.owner !== 'live') return;
    clearTimeout(this.slow);
    if (e.phase === 'pending') {
      if (e.tool === 'finish') this.finished = true;
      this.executing = true;
      this.current = { tool: e.tool, target: e.target };
      if (['open_app', 'focus_window'].includes(e.tool) && e.target) this.view.app = e.target;
      this.slow = setTimeout(() => this.narrator.say(/open_app|focus_window/.test(e.tool) ? 'Waiting for the application.' : 'Still working on it.'), 8000);
    } else {
      this.executing = false; this.current = null;
      this.actions.push({ tool: e.tool, target: e.target, phase: e.phase });
      if (this.actions.length > 200) this.actions.shift();
    }
    this.ui();
  }

  #button(a) {
    if (a === 'stop') return this.stop();
    if (a === 'pause') return this.paused || this.stopped ? this.resume() : this.pause();
    if (a === 'speaker') this.narrator.enabled = !this.narrator.enabled;
    if (a === 'mic') this.ear?.listening ? this.ear.stop() : this.#talk();
    if (a === 'settings') this.emit('settings');
    this.ui();
  }

  /** The microphone, only when the user has allowed it. */
  get mayListen() { return this.settings.consent.microphone && this.settings.activation !== 'silent'; }

  #talk(held = false) {
    if (!this.mayListen) {
      this.view.error = 'The microphone is off. Allow it in the settings first.';
      this.view.visible = true;
      return this.ui();
    }
    this.narrator.stop(); // the user wants to say something: old speech is in the way
    this.ear?.start(held);
    this.ui();
  }

  /** Without the talk key held, our own voice may be what the microphone picked up: then only a clear stop counts. */
  async #heard(h) {
    const echo = !this.ear.byKey && (this.narrator.speaking || Date.now() - (this.quietSince ?? 0) < 500);
    if (echo && !(isStop(h.text) && h.sure)) return;
    return this.hear(h.text, h);
  }

  // ---------- the user ----------

  /** Something the user said or typed. Unfinished speech is only shown, except a stop. */
  async hear(text, { final = true, sure = true } = {}) {
    if (isStop(text)) return this.stop();
    const at = this.generation; // a stop that comes after these words outlives them
    Object.assign(this.view, { visible: true, transcript: text, partial: !final, error: '' });
    if (!final) return this.ui();
    this.narrator.stop();
    const r = route(text, { busy: this.working || !!this.task && !this.asked, paused: this.paused || this.stopped, asked: !!this.asked });
    this.emit('route', r.type);
    if (!sure && r.type !== 'question') {
      this.narrator.say(`Did you say: ${text}?`, 'question');
      this.view.error = 'Not sure I heard that right';
      return this.ui();
    }
    switch (r.type) {
      case 'none': return;
      case 'pause': return this.pause();
      case 'resume': return this.resume(at);
      case 'speaker': this.narrator.enabled = r.on && this.settings.activation !== 'silent'; return this.ui();
      case 'mic': this.ear?.stop(); return this.ui();
      case 'panel': this.view.visible = r.on; return this.ui();
      case 'tool': return this.#local(r, at);
      case 'correction':
        if (!await this.#lift(at)) return;
        return this.#send('correction', text, 'now');
      case 'redirect':
        await this.#cut();
        if (!await this.#lift(at)) return;
        return this.#send('redirect', text);
      case 'question': return this.#send('question', text, 'next');
      case 'addition':
        if (!await this.#lift(at)) return;
        this.narrator.say('Okay.', 'local');
        return this.#send('addition', text, 'next');
      default: // an answer, or something new after the last task: the user's own words are the go-ahead
        if (!await this.#lift(at)) return;
        this.actions = [];
        return this.#send(r.type, text);
    }
  }

  async #local(r, at) {
    if (!await this.#lift(at)) return;
    if (r.say) this.narrator.say(r.say, 'local');
    try {
      await this.engine.request('live/busy', { busy: true });
      await this.engine.tool(r.tool, { ...r.args, observe: 'none' }, this.generation);
      this.notes.push(`${r.tool} ${Object.values(r.args).join(' ')}`);
    } catch (e) {
      this.view.error = e.message.slice(0, 120);
      this.narrator.say('That did not work.', 'local');
    }
    this.#linger();
  }

  /**
   * Lifts the user's own pause or stop, because the user asked for more. `at`: the newest stop known when they did.
   * False: they have stopped again since, and that holds.
   */
  async #lift(at = this.generation) {
    if (this.cutting) await this.cutting.promise; // what was stopped has to be over before anything may act again
    if (this.generation > at) return false;
    if (!this.paused && !this.stopped) return true;
    try {
      const r = await this.engine.request('live/resume', { generation: at });
      this.paused = false; this.stopped = false;
      this.generation = Math.max(this.generation, r.generation ?? 0);
      return this.generation <= Math.max(at, r.generation ?? 0);
    } catch (e) {
      this.emit('log', `go on refused: ${e.message}`);
      return false;
    }
  }

  /** Stop: the engine first (it needs nobody), then speech, then Claude. */
  async stop() {
    const halted = this.engine.request('live/stop').catch(() => { });
    const done = this.#stopped(); // from here on nothing of the running turn is spoken or counted
    const r = await halted;
    if (r?.generation) this.generation = Math.max(this.generation, r.generation);
    return done;
  }

  async #stopped() {
    if (this.stopped) return;
    this.stopped = true; this.paused = false; this.asked = null;
    clearTimeout(this.slow); clearTimeout(this.answerTimer);
    this.executing = false;
    await this.#cut();
    this.narrator.say('Stopped.', 'local');
    await this.#report(`The user stopped the task. ${this.#doneSoFar()} Do not go on until the user says so.`);
    this.#linger();
  }

  async pause() {
    if (this.paused || !this.working) return;
    this.paused = true;
    const held = this.engine.request('live/pause').catch(() => { });
    clearTimeout(this.slow);
    await Promise.all([held, this.#cut()]);
    this.narrator.say('Paused.', 'local');
    this.ui();
  }

  async resume(at = this.generation) {
    if (!this.paused && !this.stopped) return;
    if (!await this.#lift(at)) return;
    this.#send('resume', '');
  }

  // ---------- the panel ----------

  ui() {
    if (this.uiTimer) return;
    this.uiTimer = setTimeout(() => {
      this.uiTimer = null;
      const s = {
        ...this.view, listening: !!this.ear?.listening, level: this.ear?.level ?? 0, thinking: this.working && !this.executing && !this.cutting,
        executing: !!this.executing, speaking: this.narrator.speaking, paused: this.paused, mic_muted: !this.ear?.listening, speaker_muted: !this.narrator.enabled,
      };
      this.engine.request('live/ui', s).catch(() => { });
      this.emit('ui', s);
    }, 60);
  }

  close() { for (const t of [this.followUp, this.answerTimer, this.slow, this.uiTimer]) clearTimeout(t); this.narrator.stop(); this.agent?.close(); }
}
