# Security review of the live assistant in Rust (v0.5.0), 2026-12-31

An independent, static review (nothing was run) of `src/live`, `src/broker.rs`, `src/adapter.rs`, `src/ipc.rs`, `src/guards.rs` and the panel
at commit 11066e4. Verdict: pass with fixes. Found sound: who may use the pipe, its keys, the race between stop and resume, clicks on the
panel, how arguments are passed, protection against extra charges, and the log.

| # | Severity | Finding | State |
|---|---|---|---|
| 1 | High | An interruption did not cancel messages still waiting in Claude: "email it to Bob", then "stop", could send the mail later | Fixed: such a session is closed (`Assistant::cut`), and the interrupt asks to cancel the queue. Tests: `what_still_waits_in_claude_...`, suite `live unread` |
| 2 | High | After the user took the mouse, the model could go on by taking a screenshot | Fixed: the engine pauses the live assistant (`broker::admit`), and only the user lifts that. Test in `broker` (debug build) |
| 3 | High | Only the prompt keeps it from risky steps, and it could open `cmd.exe` | Partly fixed: `guards::SHELLS` and the Run dialog are refused for it. **Open:** sending, deleting and paying are still asked about because the prompt says so; the engine does not enforce it |
| 4 | High | Tools could be used on ClauDive's own windows | Fixed: `guards::check_exe` refuses this exe everywhere; the task box takes only a real keyboard and mouse |
| 5 | Medium | One session could answer another one's question | Fixed: the origin is compared. Test: `another_session_cannot_answer_the_question` |
| 6 | Medium | The environment of the first terminal chose `claude.exe` and the settings file | Fixed: `live.claude` in config.json, no PATH, the variables only with `allowTypedControl` |
| 7 | Medium | The Claude session kept its rights after its host died, and an old turn got them back with the next task | Fixed: it is disconnected; a new task unlocks the tools only when the host says the old turn is over (`live/ready`) |
| 8 | Medium | A stop while the assistant was starting was lost | Fixed: `emergency_stop` ends a task that was not handed over. Suite `live early` |
| 9 | Medium | Writing the settings file is enough to switch on the microphone or use beyond the plan | **Open** |
| 10 | Medium | Sound from the PC can answer a question | **Open.** To do before the microphone is offered in the task box |
| 11 | Medium | The assistant's words reached the terminal labelled as the user's doing | Fixed: labelled as its own report |
| 12-18 | Low | Notes in brackets can be imitated; no check of the tool list at the start; no limit on turns; the memory of a used-up plan goes with the host; a pause can outlast its task; the engine can leave in the middle of an action; an elevated engine | The pause is fixed (a cancelled task lifts it). The rest is **open** |

Not judged, because it needs a run: isolation from managed settings and hooks, `@path` in a task's text, a real microphone.
