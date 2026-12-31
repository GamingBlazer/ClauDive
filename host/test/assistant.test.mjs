import test from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { Assistant } from '../assistant.mjs';
import { Narrator } from '../narrator.mjs';
import { DEFAULTS } from '../settings.mjs';

const tick = (ms = 5) => new Promise(r => setTimeout(r, ms));

class FakeEngine extends EventEmitter {
  calls = []; gen = 1;
  async request(m, p = {}) {
    if (m !== 'live/ui') this.calls.push([m, p]);
    if (m === 'live/stop') return { generation: ++this.gen };
    if (m === 'live/resume') { if ((p.generation ?? 1e9) < this.gen) throw new Error('the user has stopped since then'); return { generation: this.gen }; }
    return {};
  }
  async tool(name, args, g) { this.calls.push(['tool', name, args, g]); return 'ok'; }
  ev(event, data = {}) { this.emit('event', { event, generation: this.gen, ...data }); }
  of(m) { return this.calls.filter(c => c[0] === m); }
  results() { return this.of('live/task_result').map(c => c[1]); }
}
class FakeAgent extends EventEmitter {
  sent = []; unread = 0; closed = false; tokens = 0; interrupts = 0;
  send(t, p) { this.unread++; this.sent.push([t, p]); }
  begin() { this.unread = 0; this.emit('begin'); }
  text(t) { this.emit('text', t); this.emit('text-end'); }
  result(text, ok = true) { this.emit('result', { ok, text }); }
  async interrupt() { this.interrupts++; setTimeout(() => this.result('', false), 1); }
  close() { this.closed = true; }
}
class Voice extends EventEmitter { said = []; stops = 0; say(id, t) { this.said.push(t); setTimeout(() => this.emit('end', id), 1); } stop() { this.stops++; } }

function setup(over = {}) {
  const engine = new FakeEngine(), voice = new Voice(), agents = [];
  const settings = { ...structuredClone(DEFAULTS), followUpSeconds: 0.05, answerSeconds: 0.05, consent: { narration: true, microphone: false, cloudSpeech: false }, ...over };
  const a = new Assistant({ engine, newAgent: () => { const x = new FakeAgent(); agents.push(x); return x; }, narrator: new Narrator(voice), settings, grace: 5 });
  return { a, engine, voice, agents, get agent() { return agents.at(-1); } };
}
const start = async (s, id = 't1', extra = {}) => { s.engine.ev('task.start', { task: id, objective: 'make a table', context: 'file is a.docx', constraints: 'do not save', ...extra }); await tick(); s.agent.begin(); };

test('a task runs, is spoken, and its result goes back to the session that asked', async () => {
  const s = setup(); await start(s);
  assert.match(s.agent.sent[0][0], /make a table[\s\S]*file is a\.docx[\s\S]*do not save/);
  s.agent.text('Opening the document.');
  s.engine.ev('action', { owner: 'live', tool: 'open_app', target: 'Word', phase: 'pending' });
  s.engine.ev('action', { owner: 'live', tool: 'open_app', target: 'Word', phase: 'completed' });
  s.agent.text('The table is in.'); s.agent.result('The table is in.'); await tick(20);
  assert.deepEqual(s.voice.said, ['Okay.', 'Opening the document.', 'The table is in.']);
  assert.equal(s.engine.results().length, 1); assert.equal(s.engine.results()[0].text, 'The table is in.'); assert.equal(s.engine.results()[0].task, 't1');
  assert.equal(s.engine.of('tool').length, 1); // Claude forgot finish: the desktop is given back
  await tick(80); assert.equal(s.engine.of('live/busy').at(-1)[1].busy, false);
  s.a.close();
});

test('what the user says while it works reaches the same session, with the right urgency', async () => {
  const s = setup(); await start(s);
  await s.a.hear('and make the header bold'); await s.a.hear('no, the blue one'); await s.a.hear('what are you doing?');
  const got = s.agent.sent.slice(1);
  assert.deepEqual(got.map(x => x[1]), ['next', 'now', 'next']);
  assert.match(got[1][0], /corrects you[\s\S]*the blue one/);
  assert.equal(s.agents.length, 1); assert.equal(s.agent.interrupts, 0);
  s.agent.result('half'); await tick(20); assert.equal(s.engine.results().length, 0, 'not finished while messages are unread');
  s.agent.begin(); s.agent.result('All done.'); await tick(20);
  assert.equal(s.engine.results()[0].text, 'All done.');
  s.a.close();
});

test('stop: engine first, then Claude; the parent hears what was done; nothing later is spoken', async () => {
  const s = setup(); await start(s);
  s.engine.ev('action', { owner: 'live', tool: 'click_element', target: 'Bold', phase: 'completed' });
  const p = s.a.hear('stop', { final: false }); // even in unfinished speech
  assert.equal(s.engine.calls.at(-1)[0], 'live/stop');
  s.agent.text('I will now also delete the file.');
  await p; await tick(20);
  assert.equal(s.agent.interrupts, 1);
  assert.deepEqual(s.voice.said, ['Okay.', 'Stopped.']);
  assert.match(s.engine.results()[0].text, /user stopped the task[\s\S]*click_element Bold/);
  assert.equal(s.engine.of('live/resume').length, 0, 'a stop is never lifted by itself');
  await s.a.hear('continue'); assert.equal(s.engine.of('live/resume').length, 1);
  assert.match(s.agent.sent.at(-1)[0], /go on/);
  s.a.close();
});

test('Esc in the engine does the same without asking the engine again', async () => {
  const s = setup(); await start(s);
  s.engine.ev('stopped', { source: 'esc' }); await tick(20);
  assert.equal(s.engine.of('live/stop').length, 0); assert.equal(s.agent.interrupts, 1); assert.equal(s.engine.results().length, 1);
  s.a.close();
});

test('pause keeps the task, resume goes on with it', async () => {
  const s = setup(); await start(s);
  await s.a.hear('wait'); await tick(20);
  assert.equal(s.engine.of('live/pause').length, 1); assert.equal(s.engine.results().length, 0); assert.equal(s.agent.interrupts, 1);
  await s.a.hear('continue'); assert.match(s.agent.sent.at(-1)[0], /go on/);
  s.agent.begin(); s.agent.result('Done now.'); await tick(20); assert.equal(s.engine.results()[0].text, 'Done now.');
  s.a.close();
});

test('redirect ends the old work and keeps the same task for the parent', async () => {
  const s = setup(); await start(s);
  await s.a.hear('forget that, open the calculator');
  assert.equal(s.agent.interrupts, 1); assert.match(s.agent.sent.at(-1)[0], /wants this instead/);
  s.agent.begin(); s.agent.result('The calculator is open.'); await tick(20);
  assert.equal(s.engine.results().length, 1); assert.equal(s.engine.results()[0].task, 't1');
  s.a.close();
});

test('a question goes back to the terminal when nobody can answer by voice, and the answer comes in again', async () => {
  const s = setup(); await start(s);
  s.agent.text('ASK: Should I overwrite the file?'); s.agent.result('ASK: Should I overwrite the file?'); await tick(20);
  assert.deepEqual(s.voice.said, ['Okay.', 'Should I overwrite the file?']);
  assert.match(s.engine.results()[0].text, /NEEDS AN ANSWER: Should I overwrite[\s\S]*reply_to "t1"/);
  await start(s, 't2', { objective: 'yes', reply_to: 't1' });
  assert.match(s.agent.sent.at(-1)[0], /what the user answered to your question[\s\S]*yes/); assert.equal(s.agents.length, 1);
  s.a.close();
});

test('follow-up after the task stays in the same conversation, and the parent learns about it next time', async () => {
  const s = setup({ followUpSeconds: 5 }); await start(s); s.agent.result('Done.'); await tick(20);
  await s.a.hear('scroll down'); assert.ok(s.engine.of('tool').some(c => c[1] === 'scroll'));
  await s.a.hear('now make it green'); s.agent.begin(); s.agent.result('It is green.'); await tick(20);
  assert.equal(s.engine.results().length, 1);
  await start(s, 't2'); s.agent.result('Second done.'); await tick(20);
  assert.match(s.engine.results()[1].text, /scroll down[\s\S]*It is green\.[\s\S]*Second done\./);
  s.a.close();
});

test('uncertain speech changes nothing', async () => {
  const s = setup(); await start(s); const n = s.agent.sent.length;
  await s.a.hear('delete the folder', { sure: false }); await s.a.hear('and dele', { final: false });
  assert.equal(s.agent.sent.length, n);
  s.a.close();
});

test('a dead Claude is reported, and the next task gets a new one', async () => {
  const s = setup(); await start(s);
  s.agent.closed = true; s.agent.emit('end', 'the session ended'); await tick(20);
  assert.equal(s.engine.results()[0].error, true); assert.match(s.engine.results()[0].text, /session ended/);
  await start(s, 't2'); assert.equal(s.agents.length, 2); s.agent.result('Fine.'); await tick(20);
  assert.equal(s.engine.results()[1].text, 'Fine.');
  s.a.close();
});

test('the parent cancels: Claude stops and nothing is reported', async () => {
  const s = setup(); await start(s); s.engine.ev('task.cancel', { task: 't1' }); await tick(20);
  assert.equal(s.agent.interrupts, 1); assert.equal(s.engine.results().length, 0);
  s.a.close();
});

test('without consent nothing is spoken and the microphone key only explains itself', async () => {
  const s = setup({ consent: { narration: false, microphone: false, cloudSpeech: false } }); await start(s);
  s.agent.text('Opening the document.'); s.engine.ev('voice.key', { down: true }); await tick(10);
  assert.deepEqual(s.voice.said, []); assert.match(s.a.view.error, /microphone is off/);
  s.a.close();
});

class FakeEar extends EventEmitter { listening = false; level = 0; byKey = false; start(k) { this.byKey = !!k; this.listening = true; } stop() { this.listening = false; } }
test('push-to-talk reaches the task; without the key our own voice is not taken for the user', async () => {
  const s = setup(); s.a.close();
  const engine = new FakeEngine(), voice = new Voice(), agent = new FakeAgent(), ear = new FakeEar();
  voice.say = () => { }; // a sentence that never ends
  const settings = { ...structuredClone(DEFAULTS), consent: { narration: true, microphone: true, cloudSpeech: false } };
  const a = new Assistant({ engine, newAgent: () => agent, narrator: new Narrator(voice), settings, ear, grace: 5 });
  engine.ev('task.start', { task: 't1', objective: 'x' }); await tick(); agent.begin();
  assert.equal(ear.listening, false, 'not hands-free by default');
  engine.ev('voice.key', { down: true }); assert.ok(ear.listening && ear.byKey);
  engine.ev('voice.key', { down: false }); assert.ok(!ear.listening);
  ear.emit('heard', { text: 'and make it bold', final: true, sure: true }); await tick();
  assert.match(agent.sent.at(-1)[0], /make it bold/);
  const n = agent.sent.length;
  ear.start(false); agent.text('Working on the header now.');
  assert.ok(a.narrator.speaking);
  ear.emit('heard', { text: 'working on the header now', final: true, sure: true }); await tick();
  assert.equal(agent.sent.length, n);
  ear.emit('heard', { text: 'stop', final: true, sure: true }); await tick(20);
  assert.equal(engine.of('live/stop').length, 1);
  a.close();
});

// ---------- what the security review asked for ----------

test('a stop that comes while a redirect is being taken in stays a stop', async () => {
  const s = setup(); await start(s);
  s.agent.interrupt = async () => { await tick(20); s.agent.result('', false); };
  const said = s.a.hear('forget that, open the calculator instead');
  await tick(5);
  s.engine.gen = 7; s.engine.ev('stopped', { source: 'esc' }); // Esc, 5 ms after the sentence
  await said; await tick(20);
  assert.equal(s.engine.of('live/resume').length, 0); // nothing lifted it
  assert.equal(s.agent.sent.length, 1); // and the redirect was not sent
  assert.match(s.engine.results()[0].text, /stopped the task/);
  // the user says so again, knowing of the stop: now it counts
  await s.a.hear('open the calculator and add two numbers'); await tick(5);
  assert.equal(s.engine.of('live/resume')[0][1].generation, 7);
  assert.equal(s.agent.sent.length, 2);
  s.a.close();
});

test('the engine has the last word on a go-ahead that is too old', async () => {
  const s = setup(); await start(s);
  const p = s.a.pause(); await tick(5); await p;
  s.engine.gen = 9; // a stop whose event has not arrived here yet
  await s.a.hear('continue'); await tick(5);
  assert.equal(s.agent.sent.length, 1); assert.ok(s.a.paused);
  s.a.close();
});

test('a turn that does not confirm its interruption is closed, and the next session knows what it was about', async () => {
  const s = setup(); s.a.patience = 10; await start(s);
  const old = s.agent; old.interrupt = async () => { };
  s.engine.ev('action', { owner: 'live', tool: 'open_app', target: 'Word', phase: 'pending' });
  s.engine.ev('action', { owner: 'live', tool: 'open_app', target: 'Word', phase: 'completed' });
  await s.a.stop(); await tick(5);
  assert.ok(old.closed);
  await s.a.hear('go on'); await tick(5);
  assert.notEqual(s.agent, old);
  assert.match(s.agent.sent[0][0], /make a table[\s\S]*open_app Word/);
  s.a.close();
});

test('only an answer to the open question counts as one', async () => {
  const s = setup(); await start(s, 't1', { reply_to: 't0' });
  assert.match(s.agent.sent[0][0], /New task from the user/); // nobody had asked
  s.agent.text('ASK: Delete the old file?'); s.agent.result('ASK: Delete the old file?'); await tick(30);
  assert.match(s.engine.results()[0].text, /NEEDS AN ANSWER/);
  await start(s, 't2', { reply_to: 't1', objective: 'yes' });
  assert.match(s.agent.sent[1][0], /passes on what the user answered/);
  s.a.close();
});

test('a used-up plan is remembered: no new session runs into it', async () => {
  const s = setup(); await start(s);
  s.agent.closed = true; s.agent.emit('blocked', 'the plan is used up', Date.now() + 60000); await tick(20);
  assert.equal(s.agents.length, 1); assert.ok(s.engine.results()[0].error);
  s.engine.ev('task.start', { task: 't2', objective: 'again' }); await tick(20);
  assert.equal(s.agents.length, 1); assert.match(s.engine.results()[1].text, /used up/);
  s.a.barred.until = 0;
  s.engine.ev('task.start', { task: 't3', objective: 'later' }); await tick(5);
  assert.equal(s.agents.length, 2);
  s.a.close();
});

test('the microphone closes by itself when the release of the key is lost, and nothing is spoken into it', async () => {
  const { Ear } = await import('../ear.mjs');
  const wrote = [], out = new (await import('node:stream')).PassThrough();
  const p = Object.assign(new EventEmitter(), { stdin: Object.assign(new EventEmitter(), { write: l => wrote.push(JSON.parse(l).op), end() { } }), stdout: out });
  const ear = new Ear('x.exe', { isStop: () => false, start: () => p, longest: 20 });
  ear.start(true); await tick(40);
  assert.deepEqual(wrote, ['config', 'start', 'stop']);
  ear.close();
  const s = setup(); await start(s); const n = s.voice.said.length;
  s.a.ear = { byKey: true, listening: true, stop() { } };
  s.agent.text('This must not be heard.');
  assert.equal(s.voice.said.length, n); assert.match(s.a.view.assistant, /must not be heard/);
  s.a.close();
});
