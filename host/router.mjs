// What to do with a sentence of the user, without a model: stop and a few plain commands are done here at once, all the
// rest goes to Claude. Only whole sentences match; anything uncertain is Claude's.

const clean = t => t.toLowerCase().normalize('NFC').replace(/[.,!?;:"]+/g, ' ').replace(/\s+/g, ' ').trim()
  .replace(/^(?:(?:hey|ok|okay) )?claude /, '').replace(/^please /, '').replace(/ please$/, '').trim();

const STOP = /^(?:stop|cancel|abort|halt|stop (?:it|now|that|everything|the task|working)|cancel (?:it|that|the task|everything)|emergency stop|niruthu|niruththu|nippatu|stop pannu|cancel pannu|நிறுத்து|நிறுத்துங்க)(?: (?:stop|now|stop now))*$/;
const PAUSE = /^(?:pause|pause (?:it|the task|now)|wait|wait a (?:moment|minute|second)|hold on|one (?:moment|second)|konjam iru|pause pannu)$/;
const RESUME = /^(?:resume|continue|go on|go ahead|carry on|keep going|resume (?:it|the task)|continue (?:it|the task)|continue pannu)$/;
const ALLOW = /^(?:yes|yes (?:go ahead|do it|continue)|do it|ok|okay|sure|aama|sari)$/;
const WHERE = 'up|down|left|right';

/** Stops count in unfinished speech too, and never need a model. */
export const isStop = text => STOP.test(clean(text));

/** { type, ... } for a finished sentence. `busy`: a task is running, `paused`, `asked`: Claude waits for an answer. */
export function route(text, { busy = false, paused = false, asked = false } = {}) {
  const t = clean(text);
  if (!t) return { type: 'none' };
  if (STOP.test(t)) return { type: 'stop' };
  if (PAUSE.test(t) && busy && !asked) return { type: 'pause' };
  if (RESUME.test(t) && paused) return { type: 'resume' };
  let m;
  if (/^(?:be quiet|stop (?:talking|speaking)|mute (?:yourself|voice|speaker|the voice)|quiet|shut up)$/.test(t)) return { type: 'speaker', on: false };
  if (/^(?:speak|speak again|unmute|unmute (?:yourself|voice|speaker)|voice on)$/.test(t)) return { type: 'speaker', on: true };
  if (/^(?:mute (?:the )?(?:mic|microphone)|stop listening|mic off)$/.test(t)) return { type: 'mic', on: false };
  if (/^(?:hide|hide (?:yourself|the panel))$/.test(t)) return { type: 'panel', on: false };
  if (/^(?:show (?:yourself|the panel))$/.test(t)) return { type: 'panel', on: true };
  if (asked) return { type: 'answer' };
  if (paused && ALLOW.test(t)) return { type: 'resume' };
  // screen commands only while Claude is not working: two hands on one mouse would spoil both
  if (!busy) {
    if ((m = t.match(new RegExp(`^scroll (${WHERE})(?: (a little|a lot))?$`)))) {
      return { type: 'tool', tool: 'scroll', args: { direction: m[1], amount: m[2] === 'a little' ? 2 : m[2] ? 15 : 5 }, say: '' };
    }
    if ((m = t.match(/^(?:switch|go) to ([\p{L}\p{N} .+-]{2,40})$/u))) return { type: 'tool', tool: 'focus_window', args: { name: m[1] }, say: '' };
    if ((m = t.match(/^(?:open|start|launch) ([\p{L}\p{N} .+-]{2,40})$/u)) && !/\b(?:and|then|the|my|a|file|folder|page|site|tab|new|menu)\b/.test(m[1])) {
      return { type: 'tool', tool: 'open_app', args: { name: m[1] }, say: `Opening ${m[1]}` };
    }
    return { type: 'task' };
  }
  if (/^(?:forget (?:that|it|this)|leave (?:that|it|this)|never ?mind|drop (?:that|it)|new task|adha vidu|athu vendam|adhu vendam)\b/.test(t)) return { type: 'redirect' };
  if (/^(?:no\b|not (?:that|this|there)|wrong|actually|instead|i (?:meant|said)|that s wrong|that is wrong|illa\b|illai\b|adhu illa|undo)/.test(t)) return { type: 'correction' };
  if (/\?\s*$/.test(text) || /^(?:what|why|how|when|where|who|which|is|are|was|were|did|do|does|has|have|enna|yen|en|epdi|eppadi|eppo|enga|evlo)\b/.test(t)) {
    return { type: 'question' };
  }
  return { type: 'addition' };
}
