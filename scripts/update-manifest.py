#!/usr/bin/env python3
"""Sign the update manifest of the packaged archives, ready to upload as one directory.

Reads the update address and the public key that the packages were built with from
BYOK_UPDATE_FEED_URL and BYOK_UPDATE_PUBLIC_KEY.
"""

import argparse
import hashlib
import json
import os
import re
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PLATFORMS = ("macos-aarch64", "macos-x86_64", "windows-x86_64", "linux-x86_64")


def archive_suffix(path):
    return ".tar.gz" if path.name.endswith(".tar.gz") else path.suffix


def hash_file(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify_asset(feed, asset):
    name = asset["url"]
    if Path(name).name != name or "/" in name or "\\" in name:
        raise ValueError("Expected a local release asset name")
    file = feed / name
    if (not file.is_file() or not asset.get("size") or file.stat().st_size != asset["size"]
            or hash_file(file) != asset.get("sha256")):
        raise ValueError(f"Manifest does not identify {name}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--key", type=Path, required=True, help="The .secret file of nsh keygen")
    parser.add_argument("--out", type=Path, required=True, help="New output directory")
    parser.add_argument("--notes", type=Path, help="A text file with what changed")
    parser.add_argument("--previous", action="append", default=[], metavar="PLATFORM=VERSION=ARCHIVE",
                        help="Exact previously released whole app archive (repeatable)")
    parser.add_argument("archives", nargs="+", metavar="PLATFORM=ARCHIVE",
                        help=f"PLATFORM is one of {', '.join(PLATFORMS)}")
    args = parser.parse_args()
    url, public = (os.getenv(name) for name in ("BYOK_UPDATE_FEED_URL", "BYOK_UPDATE_PUBLIC_KEY"))
    if not url or not public:
        parser.error("Set BYOK_UPDATE_FEED_URL and BYOK_UPDATE_PUBLIC_KEY")
    out = args.out.absolute()
    if out.exists():
        parser.error(f"Refusing to overwrite {out}")
    archives = {}
    for item in args.archives:
        platform, _, path = item.partition("=")
        if platform not in PLATFORMS or platform in archives or not Path(path).is_file():
            parser.error(f"Expected PLATFORM=ARCHIVE, once per platform: {item}")
        archives[platform] = Path(path)
    app = json.loads((ROOT / "nsh.json").read_bytes())
    previous = {}
    for item in args.previous:
        parts = item.split("=", 2)
        if len(parts) != 3:
            parser.error(f"Expected PLATFORM=VERSION=ARCHIVE: {item}")
        platform, version, path = parts
        path = Path(path)
        key = (platform, version)
        if (platform not in archives or key in previous or not path.is_file()
                or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.+-]+)?", version)
                or version == app["version"] or archive_suffix(path) != archive_suffix(archives[platform])):
            parser.error(f"Expected one prior version of a selected platform archive: {item}")
        previous[key] = path
    # The address is a build setting of Boki. Only this copy of nsh.json holds it, for NSH to read.
    app["updater"] = {"url": url, "publicKey": public}
    out.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out.parent) as scratch:
        entry, feed = Path(scratch) / "entry", Path(scratch) / "feed"
        prior = Path(scratch) / "previous"
        entry.mkdir()
        feed.mkdir()
        prior.mkdir()
        (entry / "nsh.json").write_text(json.dumps(app))
        files = []
        for platform, path in archives.items():
            suffix = archive_suffix(path)
            named = feed / f"{app['name']}-{app['version']}-{platform}{suffix}"
            shutil.copyfile(path, named)
            files.append(str(named))
        prior_args = []
        for (platform, version), path in previous.items():
            named = prior / f"{app['name']}-{version}-{platform}{archive_suffix(path)}"
            shutil.copyfile(path, named)
            prior_args.extend(("--previous", str(named)))
        notes = ["--notes", str(args.notes.absolute())] if args.notes else []
        subprocess.run(["nsh", "update-manifest", "--entry", str(entry), "--key",
                        str(args.key.absolute()), "--out", str(feed), *notes, *prior_args, *files], check=True)
        manifest = json.loads((feed / "latest.json").read_bytes())
        if (manifest.get("id") != app["id"] or manifest.get("version") != app["version"]
                or set(manifest["platforms"]) != set(archives)
                or not (feed / "latest.json.sig").is_file()):
            raise ValueError("The signed manifest does not cover every archive")
        for platform, asset in manifest["platforms"].items():
            verify_asset(feed, asset)
            # NSH may omit an uneconomic patch. An emitted patch and both tree
            # digests must be in this same signed feed.
            for delta in asset.get("deltas", []):
                if ((platform, delta["from"]) not in previous
                        or not all(re.fullmatch(r"[0-9a-fA-F]{64}", delta.get(key, ""))
                                   for key in ("base", "result"))):
                    raise ValueError("Unexpected patch in manifest")
                verify_asset(feed, delta)
        feed.rename(out)
    print(out)


if __name__ == "__main__":
    main()
