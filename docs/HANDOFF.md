# Handover: continue this work on another PC

As of v0.5.0 (31 December 2026). Everything needed is in this repository; nothing depends on the PC it was written on.

**With Claude Code:** clone the repo, open Claude Code in that folder and say:

> Read docs/HANDOFF.md, BUILD.md and docs/LIVE.md, then continue with the open points.

## What this is

`claudive.exe` is an MCP server in Rust that lets an AI agent see and operate Windows. On top of it there is an optional
live assistant (`live.enabled`, off by default): one shared engine, a small panel, speech, and a host with a Claude session. Everything is
Rust, the tests and the release packer too.

| Read | For |
|---|---|
| [README](../README.md) | Features, installation, settings |
| [BUILD.md](../BUILD.md) | Toolchain, build, every test, what each source file does |
| [TECHNICAL.md](TECHNICAL.md) | Tools, guards, stop rules |
| [LIVE.md](LIVE.md) | The live assistant: architecture, switching on and off, settings, privacy |
| [SECURITY-REVIEW-0.4.0.md](SECURITY-REVIEW-0.4.0.md) | Findings of the last review and their fixes |

## Set up

1. Windows 10 or 11 x64, Git, Rust with one of the two toolchains in [BUILD.md](../BUILD.md). For the live assistant also Claude Code.
2. `git clone https://github.com/GamingBlazer/ClauDive`
3. Build as in [BUILD.md](../BUILD.md), then `cargo test`: the unit tests and the suites that click nothing.

## The AI pointer (latest work)

- `src/pointer.rs`: the arrowhead, its badge per kind of element, the queue of stops, press, ripple and trail. `PointerKind` lists the kinds.
- `src/overlay.rs`: the overlay thread, the curves (`smooth`, `travel`), fading, and `RealMouse`.
- **One pointer, not two.** While the AI pointer takes the real mouse along or rests on it, Windows is asked not to draw the arrow
  (`MagShowSystemCursor`). `Pointers::on_the_mouse` decides. The arrow comes back when the AI pointer leaves, the task ends, the user moves the
  mouse, or the server ends; `--arrow-guard` covers a killed server, and `"pointer": {"mergeWithMouse": false}` in `config.json` switches it
  all off. Never swap the system cursors for blank ones instead: an old build did, and a crash left them invisible.
- See it without clicking anything: `claudive.exe overlay-demo`. For chosen places: `overlay-demo "button,400,300,150,46;text,400,400,340,40"`.
- For recordings: `CLAUDIVE_TEST_SLOW=4` slows the demo down (debug builds only), `CLAUDIVE_CAPTURABLE=1` lets screen recorders see the overlay.
  Recorders may paint the arrow in by themselves, even while Windows does not show it: judge the merged pointer on the monitor, not from a recording.
- The suite `arrow` checks when the arrow is switched off and on, also after the server was killed.

## Rules worth keeping

- The animation never delays the work.
- Green with a tick only when a result was confirmed, never because an action was merely sent.
- The window is checked again right before every click, line break and drop. Stop and takeover live in the engine, not in the model.
- Nothing speaks, listens or uses the microphone without consent. API keys never go into files, logs or this repository.
- Tests touch only windows they open themselves. Those that use Notepad refuse to run while it would restore the user's own tabs.

## Open points

0. Look at the merged pointer on a real monitor (it was built while the monitor was off): click with coordinates, drag, scroll. Kill the server
   in the middle of a drag, too: the arrow must be back.
1. Not tested: a real microphone, noise and echo; several monitors and mixed display scaling; low-end PCs; Adobe apps, Figma and similar.
2. Speech recognition is offline English only (the Windows recogniser). Other languages need another recogniser.
3. Hands-free listening is experimental; echo cancellation is not proven.
4. Not adjustable yet: audio devices, sound thresholds, panel position, wake word, speaker verification.
5. No app-specific skills are written yet.
6. The exe is not code-signed, so SmartScreen may warn.
7. The security check "no window appeared or went away" failed once on v0.4.1 and passed in five repeats; the cause is not proven.
8. The Rust suites `pointer`, `keys` and `notepad`, `ocr notepad` and `security open` have never been run: Notepad would have reopened the user's own tabs.
   Close all Notepad tabs and run them once. Their Python originals are in the git history (v0.4.2, `tests/`).
9. Typing, when another window comes to the front in the very moment a line is pasted: that one line can land there, and the result still counts it as
   complete (seen once in seven runs of `security typing`). The window is checked right before the keys, so the moment is short; at least the
   result should look again after the paste and not claim the line (`paste_lines` in `src/input.rs`).
10. v0.3.x servers count as busy for the shared engine as long as they run, because they never hide their overlay window: with `live.enabled`,
    close or update every old session first.
11. The Rust live host (`src/live`, new in v0.5.0) passed the live suites, but has had no independent security review.
12. A Store app that started slowly was refused by `open_app` ("the app inside it can't be identified"). Fixed: it now waits up to 8 s for the app
    to show itself. `security storeopen` proves it with a Calculator that is frozen while it starts.

## Releasing

1. Raise the version in `Cargo.toml` and `Cargo.lock`, and the pre-release line in the README.
2. Build the release exe and run the suites in BUILD.md on exactly that file.
3. Commit to `main` and tag it `vX.Y.Z`.
4. `cargo run --example pack -- <that exe> <empty folder>` makes the three files for the GitHub release: `claudive.exe`, `claudive-vX.Y.Z-windows-x64.zip` (the exe, INSTALL.txt,
   `docs/LIVE.md`, `docs/TECHNICAL.md`, the pictures the README shows, README, LICENSE, `config.example.json`) and `SHA256SUMS.txt`.
5. Attach them, download them again and compare the checksums.
