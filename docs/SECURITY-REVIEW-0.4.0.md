# Security review of the live assistant (v0.4.0), 2026-12-31

> The live host reviewed here was a Node program. After v0.4.2 it was rewritten in Rust (`src/live`) with the same rules and tests; the rewrite itself
> has not had an independent review.

Independent static review (Opus) of the shared engine, the named pipe, the live host and the new click path. It found three high,
eight medium and one low item. All were fixed before the release; the shared-engine and host tests cover the ones marked T.

| | Finding | Fix |
|---|---|---|
| High | A go-ahead from before a stop could lift that stop (T) | A go-ahead names the newest stop the user knew of; the engine refuses it when there was a later one |
| High | A UI Automation click could land after a stop when the app was slow to answer | The stop is checked immediately before the call, and a click that was given up can no longer be sent. An unknown outcome is reported as unknown |
| High | `live_task` was refused after a session had used the desktop itself (T) | The desktop is handed over in one step, and nobody gets in between (T) |
| Medium | Clicks posted to the panel by software counted as the user's | Only input that surely comes from a device counts, except for Stop |
| Medium | The end of another session's turn could help to lift a stop | Only the stopped session's turn end and window count |
| Medium | After a cancel the live session could still send an action (T) | The engine refuses it until there is new work; a turn that does not confirm its interruption is closed (T) |
| Medium | A late turn end could end the next task | Forgotten when a task starts; a departed owner's task is ended before the desktop is free |
| Medium | A lost key release could leave the microphone open (T) | Closed on the lock screen and after 60 s; nothing is spoken while the key is held (T) |
| Medium | A calling session could pose as the user's answer (T) | Only an answer to the question that is open counts, and it is marked as passed on |
| Medium | The stop at the plan's limit was not remembered (T) | No new session until the limit resets. A sign-in of unknown kind is refused |
| Medium | A session whose window is unknown could not be protected | `live_task` is refused; the ordinary tools are offered |
| Low | The host key could be used again, and the executor needed none | One-time key for the host, a separate key for its session, both kept out of child processes that don't need them |

## What remains

- A program that runs under your own Windows account with full rights can do what you can do. The pipe's checks are not meant to stop it.
- A session that passes on your answer to a question could misreport it. It can use the ordinary tools under the same trust.
- Usage beyond the plan is noticed with the first answer that reports it, not before.
- The review was static. Real microphones, several monitors and mixed scaling were not tested.
