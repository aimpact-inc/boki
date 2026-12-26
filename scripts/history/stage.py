"""Stage a synthetic native window without a Host or any user account in a new directory."""
import json
import pathlib
import shutil
import sys

root = pathlib.Path(__file__).resolve().parents[2]
dest = pathlib.Path(sys.argv[1]).resolve()
dest.mkdir(parents=True, exist_ok=False)
for filename in ('Cargo.toml', 'Cargo.lock', 'build.rs', 'theme.json'):
    shutil.copyfile(root/filename, dest/filename)
for dirname in ('brand', 'src', 'scripts', 'crates'):
    shutil.copytree(root/dirname, dest/dirname, ignore=shutil.ignore_patterns('target', 'node_modules', '__pycache__'))
manifest = json.loads((root/'nsh.json').read_text())
manifest.update(id='com.aimpact.boki.history', name='BokiHistory')
(dest/'nsh.json').write_text(json.dumps(manifest, indent=2))
app = dest/'src/lib.rs'
source = app.read_text()
app.write_text(source[:source.index('fn provide_runtime_store()')] + (root/'scripts/history/window.rs').read_text())
chat = dest/'src/desktop/chat.rs'
source = chat.read_text()
target = '.test_id("desktop-message-list")'
if source.count(target) != 1:
    raise ValueError('Missing unique desktop message list')
chat.write_text(source.replace(target, target + '.element_ref(&use_context::<nsh_core::element::ElementRef>().unwrap())'))
