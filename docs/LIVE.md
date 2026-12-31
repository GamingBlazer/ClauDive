# Live assistant (experimental)

A task you give in an ordinary Claude Code terminal can be carried out by a live assistant: you see what it does, hear short
spoken updates, and can add, correct, ask, pause or stop while it works. It is off until `live.enabled` is set, and without
that setting the program is the same stdio server as before.

## How it works

```
Claude Code terminal 1 ─ adapter ─┐
Claude Code terminal 2 ─ adapter ─┤ named pipe   ┌─ desktop engine (one per user session): screen, mouse, keys, panel, pointer
                                  ├──────────────┤  one owner at a time, generations, stop, pause
live host (--live-host) ──────────┤              └─ hooks: Esc, Ctrl+Alt+Esc, talk key, your own mouse and keys
  └ Claude session ─ executor ────┘
     (your Claude Code, plan sign-in)    speech out: Windows voices, own process   speech in: Windows recogniser, own process
```

- Everything but the Claude session is the one `claudive.exe`, started with different arguments. The Claude session is your
  own Claude Code (`claude.exe`), run without your settings, plugins and other tools: it only has the desktop tools.
- The terminal session calls the tool `live_task`. The engine starts the live host if needed and hands the task over.
- What you say or type goes to the Claude session that is working on that task, not to a new one. When it ends, the terminal
  session gets the result, including what you added. It cannot use the desktop itself meanwhile.
- Stop does not need Claude or the host: the engine cancels the running action, lets go of keys and buttons, and refuses every
  request from before the stop.

## Install (needs your decision; nothing here happens by itself)

1. Keep the current program: copy `claudive.exe` and `config.json` to a safe folder.
2. Close all Claude Code sessions, then put the new `claudive.exe` in place of the old one.
3. In `config.json` beside the program add:

```json
"live": { "enabled": true, "assistant": true }
```

4. Start Claude Code. Existing MCP registration, permissions and hooks stay as they are.

`enabled` alone shares one engine between all sessions; `assistant` lets that engine start the live assistant. Without it, or
when no Claude Code is found, `live_task` answers at once that the ordinary desktop tools should be used.

Claude Code is looked for in `CLAUDIVE_LIVE_CLAUDE` (the full path of a `claude.exe`), then in `%USERPROFILE%\.local\bin`, then on
the `PATH`. Only a real `claude.exe` counts, not the `claude.cmd` of an npm installation: ending that would not end the session.

Other keys of `live`: `semanticClicks` (default true: press buttons through UI Automation, without the mouse, where the
control supports it), `allowTypedControl` (default false: lets `claudive.exe live say|pause|resume` speak for you. A program or an AI with a shell could then do so too, and so lift your stop: switch it on only if you accept that).

**Switch off:** remove `live` or set `enabled` to false and restart Claude Code. **Roll back:** close Claude Code, copy the old
program and `config.json` back. **Remove everything:** also delete `%LOCALAPPDATA%\ClauDive`.

## Using it

| You | What happens |
|---|---|
| Give a desktop task in the terminal | The panel appears and the work starts |
| Hold **Right Ctrl** and speak | Your sentence joins the task. Needs `consent.microphone` |
| `claudive.exe live say "also make it bold"` in another terminal | The same by text. Needs `allowTypedControl` in `config.json` (see above). What you type into the terminal that gave the task waits until the task is over |
| "stop" / Esc / Stop button | Everything stops at once; it goes on only when you say so |
| **Ctrl+Alt+Esc** | Emergency stop, also when nothing seems to be running |
| "pause", "continue" | Holds the work and goes on after a new look at the screen |
| "scroll down", "open Notepad", "mute" | Done locally, without asking Claude |
| Gear on the panel | Opens the settings file; saving it applies it |

After a task the panel stays `followUpSeconds` for another sentence, then disappears.

## Settings

`%LOCALAPPDATA%\ClauDive\settings.json`. A file of another version is kept as `.bak`.

| Key | Default | Meaning |
|---|---|---|
| `consent.narration` | `false` | Speak aloud |
| `consent.microphone` | `false` | Listen, only while the talk key is held or the microphone button is on |
| `activation` | `auto` | `auto`, `manual`, `silent` |
| `handsFree` | `false` | Experimental: listen during the whole task. Echo cancellation has not been proven |
| `pushToTalk` | `RightCtrl` | Also `RightShift`, `RightAlt`, `Pause`, `ScrollLock`, `Insert`, `Menu`, `F1`–`F24` |
| `model`, `effort` | Sonnet 5.6, `low` | The live Claude session |
| `allowOverage` | `false` | Stop rather than use anything beyond the plan |
| `narration.verbosity`, `voice`, `rate`, `volume` | `normal`, system voice, 1, 100 | `quiet` speaks only results and questions |
| `profile` | `auto` | `lite`: no pointer animation, shorter warm time. Chosen by itself below 9 GB of memory or with up to 4 cores |
| `followUpSeconds`, `answerSeconds`, `keepWarmMinutes`, `idleSeconds` | 20, 45, 10, 600 | |
| `pointer.mode`, `color`, `size`, `opacity`, `label`, `highlight` | animated, …, 44, 1 | Look of the AI pointer |

Not adjustable yet: microphone and speaker device (Windows' defaults are used), sound thresholds, panel position, wake word,
speaker verification.

## Privacy and cost

- Task text, the pictures of the screen and the control texts the assistant looks at go to Anthropic, as with any Claude Code task.
- Speech is recognised and spoken by Windows on this PC. No sound is stored or sent. There is no cloud recogniser in this build.
- The pipe is open only to your Windows account and refuses network connections; its key is stored with Windows' data protection (DPAPI).
- Logs hold times and kinds of events, never what was said, typed or read. They are off unless `CLAUDIVE_LIVE_LOG` or `CLAUDIVE_LIVE_ENGINE_LOG` is set.
- The live session uses your Claude plan. It refuses to run on an API key, and stops when the plan is used up.

## The pointer

The AI pointer is an arrowhead that flies from element to element (at most half a second, with a soft start and landing, and the work never waits for
it). A small badge at its heel shows what it is used on: button, link, text field, check box, menu or list item, dropdown,
slider, scrolling (with its direction), dragging, resizing, a keyboard shortcut, or reading. It turns paler once an action was
sent, green with a tick only when the result was confirmed, and red with a cross when it failed. For clicks by coordinates the
badge follows the shape Windows gives the mouse cursor there (hand, text beam, resize arrow). `overlay-demo` shows it without
clicking anything.

The coloured pointer shows where the assistant works. Buttons and fields that support it are operated through UI Automation, and
your own mouse pointer stays where it is. Where that is impossible (canvas, drawing, many games) the real mouse has to
move. The two then act as one: only the AI pointer is drawn while it takes the mouse along or rests on it, and your arrow is back as soon as
the AI pointer leaves, the task ends, or you move the mouse. Touching the mouse or keyboard yourself stops the work, as before.

## Licences

| Part | Licence |
|---|---|
| This program | Apache 2.0 |
| Claude Code | © Anthropic PBC, under Anthropic's own terms; your own installation is used, nothing of it is redistributed here |
| Windows voices and speech recognition | Part of Windows |
| Rust crates | See `Cargo.lock` |

No speech model or voice is shipped or downloaded.
