# Building claudive.exe from source

The released `claudive.exe` (on the Releases page) is this Rust project compiled for Windows.
You only need to build it if you want to change the server.

## MSVC route (used for the shipped build)

With the Visual Studio Build Tools (the C++ workload) and the Rust MSVC toolchain installed
(`rustup default stable-x86_64-pc-windows-msvc`), build with the project's `.cargo\config.toml` target overridden:

    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    cargo build --release --locked --target x86_64-pc-windows-msvc
    # -> target\x86_64-pc-windows-msvc\release\claudive.exe

If your toolchain is not in the default `%USERPROFILE%\.rustup` and `%USERPROFILE%\.cargo`, point `RUSTUP_HOME`
and `CARGO_HOME` at it first, for example `$env:RUSTUP_HOME = 'D:\dev\rust\rustup'` and `$env:CARGO_HOME = 'D:\dev\rust\cargo'`.

Crates beyond `windows`, `serde`, `serde_json`, `base64` and `image`: `rhai` 1.x (the `run_script` language; pure Rust) and `regex` 1.x (`find_text` with `match: regex`). About 3 minutes cold, under 60 s incremental (the exe is about 8 MB). To install a build, stop the running `claudive.exe` process (your AI client starts it), copy the new file over the one your client
launches, and delete the `target` folder if you no longer need it.
`cargo install cargo-audit --locked` and `cargo audit --db <dir>` check the dependencies against the RustSec advisories.

## gnullvm route (no Visual Studio required)

Toolchain:

    winget install Rustlang.Rustup            # or download rustup-init.exe
    rustup-init.exe --default-host x86_64-pc-windows-gnu --default-toolchain stable --profile minimal -y
    rustup target add x86_64-pc-windows-gnullvm
    winget install MartinStorsjo.LLVM-MinGW.UCRT

Then in `%USERPROFILE%\.cargo\config.toml` point the gnullvm target at LLVM-MinGW
(adjust the path to where winget put it):

    [target.x86_64-pc-windows-gnullvm]
    linker = "C:/Users/<you>/AppData/Local/Microsoft/WinGet/Packages/MartinStorsjo.LLVM-MinGW.UCRT_Microsoft.Winget.Source_8wekyb3d8bbwe/llvm-mingw-20260908-ucrt-x86_64/bin/x86_64-w64-mingw32-clang.exe"
    rustflags = ["-C", "dlltool=C:/Users/<you>/AppData/Local/Microsoft/WinGet/Packages/MartinStorsjo.LLVM-MinGW.UCRT_Microsoft.Winget.Source_8wekyb3d8bbwe/llvm-mingw-20260908-ucrt-x86_64/bin/llvm-dlltool.exe", "-C", "target-feature=+crt-static"]

Build (the project's own `.cargo/config.toml` already selects the gnullvm target):

    cargo build --release
    # -> target\x86_64-pc-windows-gnullvm\release\claudive.exe

Why gnullvm: with the plain `x86_64-pc-windows-gnu` target the `windows` crate produces an
executable whose import table is not bound by the loader (crash at start-up); the LLVM linker
plus LLVM's dlltool produce a correct one, and `+crt-static` removes the libunwind.dll dependency.

Layout: `mcp.rs` (stdio JSON-RPC: MCP 2026-07-28 and legacy, cancellation, progress), `tools.rs` (the 22 tools), `ocr.rs` (Windows.Media.Ocr engine, per-picture cache, word-to-phrase matching, `ocr-bench`), `finder.rs` (UI Automation then OCR find, `find_text` / `click_text`), `script.rs` (`run_script`, the Rhai sandbox), `observe.rs` (text/screenshot results, unchanged-screenshot suppression), `settle.rs` (event-driven settling), `background.rs` (posted-message input), `bench.rs` (`bench` mode), `capture.rs` (Windows.Graphics.Capture),
`input.rs` (SendInput, eased pointer glide, keys, clipboard paste), `hooks.rs` (low-level hooks),
`guards.rs` (the policy: stop, takeover, forbidden and allowed programs, the last look before input, masking), `sync.rs` (a mutex that survives a caught panic), `home.rs` (finds the AI app's window: parent chain, console owner via a short-lived `--console-owner` helper process, foreground fallback, `homeApp`), `client.rs` (the connected client: indicator colour and name), `session.rs`, `apps.rs` (AppsFolder + UserAssist), `uia.rs` (UI Automation),
`overlay.rs`, `panel.rs`, `pointer.rs` (the indicator: the panel with its buttons, the AI pointer and the ripple; it never replaces the system cursors), `win.rs` (window helpers).
Live assistant (`docs\LIVE.md`): `broker.rs` (the shared engine: one owner, stop generations, live tasks), `ipc.rs` (named pipe, open to this Windows account only), `adapter.rs` (stdio to pipe), `speech.rs` (`--speak`, Windows voices), `ear.rs` (`--listen`, microphone and offline recogniser), and the live host (`--live-host`: the Claude Code session, routing of what the user says, narration).


## Tests

With the MSVC toolchain add `--target x86_64-pc-windows-msvc` to each command.

    cargo test                                   # unit tests, then the suites protocol, style and broker: nothing is clicked or typed
    cargo test --test suites -- <suite>          # one suite; more words pick sections of it
    cargo test --test suites -- all              # every suite except the three that use a Claude plan
    cargo test --test suites -- list             # the names

The suites run the real program over stdio, with windows of their own (`tests\suites\window.rs`; some run under the exe names of
forbidden apps). All but the first three move the real mouse and type: leave mouse and keyboard alone meanwhile, and run one at a time.
They never touch other windows, stop when a wrong window is in front, refuse to use Notepad while it would restore your own tabs, and put the clipboard back.

| Suite | Checks | Before v0.5.0 |
|---|---|---|
| `protocol` | MCP 2026-07-28 and legacy, cancelling, progress | `mcp_stdio_test.py` |
| `style` | colour and name per client | `client_style_test.py` |
| `broker` | the shared engine: one owner, direct stop, disconnects, live tasks with a stand-in | `live_broker_test.py` |
| `look` | pictures of the indicator in `target\<target>\tmp\evidence`, to be looked at | `cursor_test.py`, `client_style_test.py` |
| `match` | windows found by name | `match_test.py` |
| `notepad` | a whole small task | `e2e_stdio.py` |
| `background` | `background=true` | `background_test.py` |
| `completion` | how a task ends (`turn idle away finish`) | `completion_test.py` |
| `cursor`, `pointer`, `arrow` | the Windows arrow stays visible, is woken while typing, and is off only under the AI pointer | `cursor_test.py`, `pointer_test.py`, `one_pointer_test.py` |
| `keys` | chords in scripts (`chords altf4 load`) | `keys_script_test.py` |
| `ocr` | OCR, find, clicks on text, scripts and their limits (`read click script corner forbidden times notepad`) | `ocr_script_test.py` |
| `home`, `hostguard` | the AI app's own window in Windows Terminal, a console and a GUI app: returned to, never read or typed into | `home_test.py`, `host_guard_test.py` |
| `security` | the findings of the security reviews; the sections are in `tests\suites\security.rs` | `security_test.py` |
| `live`, `parent`, `measure` | the live assistant with a real Claude Code sign-in (uses your plan) | `live_e2e_test.py`, `live_parent_test.py`, `live_measure.py` |

Older documents name the former Python files. Some sections of `security` need the test hooks of a debug build (a raised Esc stop,
a simulated touch ...), which are compiled out of a release. `cargo test` uses a debug build. To test the release exe:
`CLAUDIVE_EXE=<release exe>` and `CLAUDIVE_DEBUG_EXE=<debug exe>`; `broker`, `arrow` and the live suites then need every session with a server of v0.3 closed.

Release files: `cargo run --example pack -- <tested exe> <empty folder>`.

