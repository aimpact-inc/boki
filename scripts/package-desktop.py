#!/usr/bin/env python3
"""Build and verify the Windows or Linux desktop distribution on its target OS."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]


def digest(stream):
    return hashlib.file_digest(stream, "sha256").hexdigest()


def file_hash(path):
    with path.open("rb") as stream:
        return digest(stream)


def build_worker(target, flags):
    result = subprocess.run(
        ["cargo", "build", "--release", "--locked", "--target", target, "-p", "boki-worker",
         "--message-format=json-render-diagnostics", *flags],
        check=True, cwd=ROOT, stdout=subprocess.PIPE,
    )
    # The build directory can be shared or split, so ask Cargo for this build's output.
    worker, = (
        Path(msg["executable"]) for msg in map(json.loads, result.stdout.splitlines())
        if msg.get("executable") and msg["target"]["name"] == "boki-worker"
    )
    return worker


def verify_archive(archive, expected, windows):
    with zipfile.ZipFile(archive) if windows else tarfile.open(archive) as package:
        for path, wanted in expected.items():
            if windows:
                stream = package.open(path)
            else:
                entry = package.getmember(path)
                if not entry.isfile() or not entry.mode & 0o111:
                    raise ValueError(f"Not executable in archive: {path}")
                stream = package.extractfile(entry)
            with stream:
                if digest(stream) != wanted:
                    raise ValueError(f"Archive checksum mismatch: {path}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True, help="New output directory")
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--pi", type=Path, default=os.getenv("BOKI_PI_RUNTIME_BIN"))
    args = parser.parse_args()
    if sys.platform not in ("win32", "linux") or platform.machine().lower() not in ("amd64", "x86_64"):
        parser.error("Requires Windows x64 or Linux x86_64. On macOS run scripts/package-macos.sh.")
    windows = sys.platform == "win32"
    target = "x86_64-pc-windows-msvc" if windows else "x86_64-unknown-linux-gnu"
    suffix = ".exe" if windows else ""
    manifest = json.loads((ROOT / "scripts/pi-runtime-manifest.json").read_bytes())
    pin, = (e for e in manifest["archives"].values() if e["target"] == target)
    pi = args.pi or (Path.home() / ".cache/boki" / f"pi-runtime-{manifest['version']}-{target}" / f"pi-runtime{suffix}")
    if not pi.is_file() or file_hash(pi) != pin["executableSha256"]:
        parser.error(f"Set --pi to the pinned pi-runtime {manifest['version']} for {target}")
    out = args.out.absolute()
    if out.exists():
        parser.error(f"Refusing to overwrite {out}")
    if windows and not shutil.which("iscc"):
        parser.error("Install Inno Setup 6 and put ISCC.exe on PATH")
    flags = ["--offline"] if args.offline else []
    worker = build_worker(target, flags)
    out.parent.mkdir(parents=True, exist_ok=True)
    # Never publish NSH's intermediate shell-only archive or installer.
    with tempfile.TemporaryDirectory(dir=out.parent) as scratch:
        stage = Path(scratch) / "package"
        subprocess.run(["nsh", "package", "--target", "windows" if windows else "linux",
                        "-o", str(stage), *flags], check=True, cwd=ROOT)
        name = json.loads((ROOT / "nsh.json").read_bytes())["name"]
        app = stage / name
        launcher = app / (name + suffix)
        expected = {f"{name}/{launcher.name}": file_hash(launcher)}
        shutil.copyfile(ROOT / "LICENSE", app / "LICENSE")
        expected[f"{name}/LICENSE"] = file_hash(ROOT / "LICENSE")
        for src, stem, wanted in [(worker, "boki-worker", file_hash(worker)),
                                  (pi, "pi-runtime", pin["executableSha256"])]:
            dest = app / (stem + suffix)
            shutil.copyfile(src, dest)
            dest.chmod(0o755)
            if file_hash(dest) != wanted:
                raise ValueError(f"Bundle checksum mismatch: {dest.name}")
            expected[f"{name}/{dest.name}"] = wanted

        messenger = app / "messenger"
        subprocess.run([os.getenv("BOKI_NODE_BIN", "node"), str(ROOT / "scripts/package-messenger.mjs"),
                        str(messenger), target, *flags], check=True, cwd=ROOT)
        node = messenger / ("node" + suffix)
        expected[f"{name}/messenger/{node.name}"] = file_hash(node)
        archive = Path(shutil.make_archive(str(stage / name), "zip" if windows else "gztar",
                                           root_dir=stage, base_dir=name))
        verify_archive(archive, expected, windows)
        if windows:
            # NSH generates the Inno script with a recursive [Files] entry for the app directory.
            installer = stage / f"{name}-setup.exe"
            installer.unlink(missing_ok=True)
            subprocess.run(["iscc", "/Qp", f"/O{stage}", f"{name}.iss"], cwd=stage, check=True)
            if not installer.is_file():
                raise ValueError("Inno Setup did not produce an installer")
        stage.rename(out)
        print(json.dumps({"archive": str(out / archive.name), "sha256": file_hash(out / archive.name),
                          "executables": expected}, indent=2))


if __name__ == "__main__":
    main()
