import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { EventEmitter } from 'node:events';
import { route, isStop } from '../router.mjs';
import { Clauses, Narrator, speakable } from '../narrator.mjs';
import { load, save, merge, DEFAULTS, voiceKeyCode, effective } from '../settings.mjs';
import { cleanEnv, Agent } from '../agent.mjs';

test('stop is recognised anywhere, and only as a whole sentence', () => {
  for (const t of ['Stop', 'stop!', 'Claude, stop.', 'please stop', 'stop stop', 'cancel the task', 'niruthu', 'நிறுத்து']) assert.ok(isStop(t), t);
  for (const t of ['stop the music in Spotify', 'the bus stop', "don't stop", 'non-stop', 'cancel my subscription', '']) assert.ok(!isStop(t), t);
});

test('while Claude works', () => {
  const b = t => route(t, { busy: true }).type;
  assert.equal(b('What are you doing?'), 'question');
  assert.equal(b('enna pannura'), 'question');
  assert.equal(b('can you also make it bold'), 'addition');
  assert.equal(b('and save it as a PDF'), 'addition');
  assert.equal(b('No, the other one'), 'correction');
  assert.equal(b('actually use blue'), 'correction');
  assert.equal(b('forget that, open the calculator instead'), 'redirect');
  assert.equal(b('wait'), 'pause');
  assert.equal(b('scroll down'), 'addition'); // two hands on one mouse: Claude's
  assert.equal(b('notepad'), 'addition');
});

test('while Claude does not work', () => {
  assert.deepEqual(route('scroll down a lot'), { type: 'tool', tool: 'scroll', args: { direction: 'down', amount: 15 }, say: '' });
  assert.equal(route('open Notepad').args.name, 'notepad');
  assert.equal(route('open the file from yesterday').type, 'task');
  assert.equal(route('open notepad and write hello').type, 'task');
  assert.equal(route('switch to photoshop').tool, 'focus_window');
  assert.equal(route('make the title bigger').type, 'task');
  assert.equal(route('continue', { paused: true }).type, 'resume');
  assert.equal(route('continue').type, 'task');
  assert.equal(route('yes', { asked: true }).type, 'answer');
  assert.equal(route('wait', { busy: true, asked: true }).type, 'answer');
  assert.equal(route('stop', { asked: true }).type, 'stop');
});

test('speech comes in whole sentences', () => {
  const c = new Clauses();
  const out = ['Opening the re', 'port. It has 3', '.5 pages, e.g. two', ' tables. Done'].flatMap(t => c.push(t));
  assert.deepEqual(out, ['Opening the report.', 'It has 3.5 pages, e.g. two tables.']);
  assert.deepEqual(c.flush(), ['Done']);
  assert.deepEqual(c.flush(), []);
});

test('nothing unspeakable or secret is read out', () => {
  assert.equal(speakable('**Saved** to `C:\\Users\\me\\Docs\\report.docx`'), 'Saved to report.docx');
  assert.equal(speakable('See https://example.com/a?b=1 now'), 'See a link now');
  assert.equal(speakable('Card 4111 1111 1111 1111'), 'Card a long number');
  assert.equal(speakable('key sk-ant-abcdefghijklmnop'), 'key a key');
  assert.equal(speakable('- one\n- two'), 'one two');
});

class FakeVoice extends EventEmitter { said = []; stops = 0; say(id, t) { this.said.push(t); this.id = id; } stop() { this.stops++; } end() { this.emit('end', this.id); } }

test('the narration queue stays short, current and never repeats itself', () => {
  const v = new FakeVoice(); let now = 0;
  const n = new Narrator(v, { now: () => now, max: 2 });
  assert.equal(n.say('hello'), false); // off until allowed
  n.enabled = true;
  n.say('One.'); n.say('Two.'); n.say('Three.'); n.say('Four.'); n.say('The result.', 'result');
  assert.equal(n.say('one'), false);
  v.end(); v.end(); v.end(); v.end();
  assert.deepEqual(v.said, ['One.', 'Four.', 'The result.']);
  now = 30000; assert.equal(n.say('One.'), true);
  n.say('Later.');
  n.stop();
  assert.equal(v.stops, 1); assert.equal(n.speaking, false);
  v.end(); // the late end of the cut sentence starts nothing
  assert.equal(v.said.length, 4);
  n.verbosity = 'quiet'; assert.equal(n.say('Progress.'), false); assert.equal(n.say('Which one?', 'question'), true);
});

test('settings: defaults, bad files, other versions', () => {
  const f = path.join(fs.mkdtempSync(path.join(os.tmpdir(), 'cul-')), 's.json');
  assert.deepEqual(load(f), DEFAULTS);
  assert.deepEqual(DEFAULTS.consent, { narration: false, microphone: false, cloudSpeech: false });
  save({ ...DEFAULTS, model: 'claude-haiku-5-5' }, f); assert.equal(load(f).model, 'claude-haiku-5-5');
  fs.writeFileSync(f, '{ nonsense'); assert.deepEqual(load(f), DEFAULTS); assert.ok(fs.existsSync(f + '.broken.bak'));
  fs.writeFileSync(f, JSON.stringify({ version: 0, effort: 'medium', junk: 1, followUpSeconds: 'x' }));
  const s = load(f); assert.equal(s.effort, 'medium'); assert.equal(s.version, 1); assert.equal(s.followUpSeconds, 20); assert.ok(!('junk' in s)); assert.ok(fs.existsSync(f + '.v0.bak'));
  assert.equal(merge({ a: { b: 1 } }, { a: 5 }).a.b, 1);
  assert.equal(voiceKeyCode('RightCtrl'), 0xA3); assert.equal(voiceKeyCode('F9'), 0x78); assert.equal(voiceKeyCode('A'), 0);
  fs.rmSync(path.dirname(f), { recursive: true });
});

test('no key and no other session reaches Claude, and nothing beyond the plan is used', async () => {
  const e = cleanEnv({ PATH: 'x', ANTHROPIC_API_KEY: 'k', Claude_Code_Session: 's', DC_LIVE_HOST_KEY: 'h' });
  assert.deepEqual(e, { PATH: 'x' });
  for (const m of [{ type: 'system', subtype: 'init', apiKeySource: 'ANTHROPIC_API_KEY' }, { type: 'rate_limit_event', rate_limit_info: { status: 'allowed', isUsingOverage: true } }, { type: 'rate_limit_event', rate_limit_info: { status: 'rejected' } }]) {
    let closed = false;
    const q = () => ({ async *[Symbol.asyncIterator]() { yield m; }, close() { closed = true; } });
    const a = new Agent(q, {}); let why; a.on('blocked', w => { why = w; });
    await a.done; assert.ok(why && closed, JSON.stringify(m));
  }
});

test('a small PC gets the light profile, and may be told otherwise', () => {
  const small = { memoryGB: 7.9, cores: 4 }, big = { memoryGB: 16, cores: 6 };
  assert.equal(effective(DEFAULTS, small).pointer.mode, 'instant'); assert.equal(effective(DEFAULTS, small).keepWarmMinutes, 2);
  assert.equal(effective(DEFAULTS, big).pointer.mode, 'animated');
  assert.equal(effective({ ...DEFAULTS, profile: 'balanced' }, small).lite, false);
  assert.equal(effective({ ...DEFAULTS, profile: 'lite' }, big).lite, true);
});
