# Handover: continue this work on another PC

As of v0.4.2 (31 December 2026). Everything needed is in this repository; nothing depends on the PC it was written on.

**With Claude Code:** clone the repo, open Claude Code in that folder and say:

> Read docs/HANDOFF.md, BUILD.md and docs/LIVE.md, then continue with the open points.

## What this is

`desktop-control.exe` is an MCP server in Rust that lets an AI agent see and operate Windows. On top of it there is an optional
live assistant (`live.enabled`, off by default): one shared engine, a small panel, speech, and a Node host with a Claude session.

| Read | For |
|---|---|
| [README](../README.md) | Features, installation, settings |
| [BUILD.md](../BUILD.md) | Toolchain, build, every test, what each source file does |
| [TECHNICAL.md](TECHNICAL.md) | Tools, guards, stop rules |
| [LIVE.md](LIVE.md) | The live assistant: architecture, switching on and off, settings, privacy |
| [SECURITY-REVIEW-0.4.0.md](SECURITY-REVIEW-0.4.0.md) | Findings of the last review and their fixes |

## Set up

1. Windows 10 or 11 x64, Git, Rust (MSVC toolchain with the C++ Build Tools), Python 3.12+. For the live assistant also Node 18+ and Claude Code.
2. `git clone https://github.com/GamingBlazer/computer-use-rust`
3. Build as in [BUILD.md](../BUILD.md), "MSVC route".
4. Unit tests: `cargo test --release --target x86_64-pc-windows-msvc`, and in `host`: `npm install --omit=optional --ignore-scripts`, then `node --test test/*.test.mjs`.

## The AI pointer (latest work)

- `src/pointer.rs`: the arrowhead, its badge per kind of element, the queue of stops, press, ripple and trail. `PointerKind` lists the kinds.
- `src/overlay.rs`: the overlay thread, the curves (`smooth`, `travel`), fading, and `RealMouse`.
- **One pointer, not two.** While the AI pointer takes the real mouse along or rests on it, Windows is asked not to draw the arrow
  (`MagShowSystemCursor`). `Pointers::on_the_mouse` decides. The arrow comes back when the AI pointer leaves, the task ends, the user moves the
  mouse, or the server ends; `--arrow-guard` covers a killed server, and `"pointer": {"mergeWithMouse": false}` in `config.json` switches it
  all off. Never swap the system cursors for blank ones instead: an old build did, and a crash left them invisible.
- See it without clicking anything: `desktop-control.exe overlay-demo`. For chosen places: `overlay-demo "button,400,300,150,46;text,400,400,340,40"`.
- For recordings: `DC_TEST_SLOW=4` slows the demo down (debug builds only), `DESKTOP_CONTROL_CAPTURABLE=1` lets screen recorders see the overlay.
  Recorders may paint the arrow in by themselves, even while Windows does not show it: judge the merged pointer on the monitor, not from a recording.
- `tests/one_pointer_test.py` checks when the arrow is switched off and on, also after the server was killed.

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

## Releasing

1. Raise the version in `Cargo.toml` and `Cargo.lock`, and the pre-release line in the README.
2. Build the release exe and run the suites in BUILD.md on exactly that file.
3. Commit to `main` and tag it `vX.Y.Z`.
4. `python scripts/pack.py . <empty folder> X.Y.Z` makes the three files for the GitHub release: `desktop-control.exe`, `computer-use-rust-vX.Y.Z-windows-x64.zip` (the exe, INSTALL.txt, `host/`
   without its tests, `docs/LIVE.md`, `docs/TECHNICAL.md`, the pictures the README shows, README, LICENSE, `config.example.json`) and `SHA256SUMS.txt`.
5. Attach them, download them again and compare the checksums.
