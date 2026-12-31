//! The files of a release: `cargo run --example pack -- <tested claudive.exe> <empty folder>`
//! Makes claudive.exe, claudive-vX.Y.Z-windows-x64.zip and SHA256SUMS.txt. Zip and checksums come from tools that every
//! Windows 10 and 11 has (tar.exe and certutil.exe).

use std::fs;
use std::path::Path;
use std::process::Command;

const FILES: &[&str] = &["README.md", "LICENSE", "config.example.json", "docs/LIVE.md", "docs/TECHNICAL.md", "docs/live-panel.png", "docs/ai-cursor.png", "docs/ai-cursor.webp"];

const INSTALL: &str = r#"ClauDive vVERSION, Windows 10/11 x64

1. Keep this folder in a permanent place, for example C:\Tools\claudive
2. Connect it to your AI client. Claude Code:
     claude mcp add --scope user claudive -- "C:\Tools\claudive\claudive.exe"
   Other clients: see README.md
3. Ask for something on your desktop. Press Esc at any time to stop.

Optional settings: copy config.example.json to config.json.
Optional live assistant (experimental, off by default): see docs\LIVE.md.

Update: disconnect the server in your AI client, replace the files, reconnect.
Uninstall: remove the server from your AI client and delete this folder.
"#;

fn system(tool: &str, args: &[&str], dir: &Path) -> String {
    let exe = Path::new(&std::env::var_os("SystemRoot").expect("SystemRoot")).join("System32").join(tool);
    let out = Command::new(exe).args(args).current_dir(dir).output().expect(tool);
    assert!(out.status.success(), "{tool}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [exe, out] = &args[..] else { panic!("usage: cargo run --example pack -- <tested claudive.exe> <empty folder>") };
    let (version, repo) = (env!("CARGO_PKG_VERSION"), Path::new(env!("CARGO_MANIFEST_DIR")));
    fs::create_dir_all(out).unwrap();
    let out = fs::canonicalize(out).unwrap();
    assert!(fs::read_dir(&out).unwrap().next().is_none(), "{} is not empty", out.display());
    let stage = out.join("stage");
    fs::create_dir_all(stage.join("docs")).unwrap();
    for f in FILES {
        fs::copy(repo.join(f), stage.join(f)).unwrap_or_else(|e| panic!("{f}: {e}"));
    }
    fs::copy(exe, stage.join("claudive.exe")).expect("the exe");
    fs::copy(exe, out.join("claudive.exe")).expect("the exe");
    fs::write(stage.join("INSTALL.txt"), INSTALL.replace("VERSION", version).replace("\r\n", "\n").replace('\n', "\r\n")).unwrap();
    let zip = format!("claudive-v{version}-windows-x64.zip");
    let mut tar = vec!["-a", "-c", "-f", "../out.zip", "claudive.exe", "INSTALL.txt"];
    tar.extend(FILES);
    system("tar.exe", &tar, &stage);
    fs::rename(out.join("out.zip"), out.join(&zip)).unwrap();
    fs::remove_dir_all(&stage).unwrap();
    print!("{}", system("tar.exe", &["-t", "-f", &zip], &out));
    let sums: String = [zip.as_str(), "claudive.exe"]
        .iter()
        .map(|f| {
            let text = system("certutil.exe", &["-hashfile", f, "SHA256"], &out);
            let hash = text.lines().map(|l| l.trim().replace(' ', "")).find(|l| l.len() == 64 && l.chars().all(|c| c.is_ascii_hexdigit())).expect("a checksum");
            format!("{}  {f}\n", hash.to_lowercase())
        })
        .collect();
    fs::write(out.join("SHA256SUMS.txt"), &sums).unwrap();
    print!("\n{sums}");
}
