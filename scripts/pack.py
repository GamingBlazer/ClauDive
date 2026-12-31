"""pack.py <live dir> <empty out dir> <version>: the release files from the committed tree and the tested exe."""
import hashlib, os, subprocess, sys, zipfile
src, out, ver = sys.argv[1:4]
exe = os.path.join(src, 'target', 'x86_64-pc-windows-msvc', 'release', 'desktop-control.exe')
INSTALL = f"""Computer Use (Rust) v{ver}, Windows 10/11 x64

1. Keep this folder in a permanent place, for example C:\\Tools\\computer-use
2. Connect it to your AI client. Claude Code:
     claude mcp add --scope user computer-use -- "C:\\Tools\\computer-use\\desktop-control.exe"
   Other clients: see README.md
3. Ask for something on your desktop. Press Esc at any time to stop.

Optional settings: copy config.example.json to config.json.
Optional live assistant (experimental, off by default): see docs\\LIVE.md.

Update: disconnect the server in your AI client, replace the files, reconnect.
Uninstall: remove the server from your AI client and delete this folder.
"""
files = subprocess.run(['git', '-C', src, 'ls-files', 'host', 'docs/LIVE.md', 'docs/TECHNICAL.md', 'docs/live-panel.png', 'docs/ai-cursor.png', 'docs/ai-cursor.webp', 'README.md', 'LICENSE', 'config.example.json'], capture_output=True, text=True, check=True).stdout.split('\n')
name = f'computer-use-rust-v{ver}-windows-x64.zip'
with zipfile.ZipFile(os.path.join(out, name), 'w', zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    z.write(exe, 'desktop-control.exe'); z.writestr('INSTALL.txt', INSTALL.replace('\n', '\r\n'))
    for f in filter(None, files):
        if not f.startswith('host/test/'): z.write(os.path.join(src, f), f)
    print('\n'.join(z.namelist()))
data = open(exe, 'rb').read(); open(os.path.join(out, 'desktop-control.exe'), 'wb').write(data)
with open(os.path.join(out, 'SHA256SUMS.txt'), 'w', newline='\n') as s:
    for f in (name, 'desktop-control.exe'): s.write(hashlib.sha256(open(os.path.join(out, f), 'rb').read()).hexdigest() + '  ' + f + '\n')
print(open(os.path.join(out, 'SHA256SUMS.txt')).read())
