#!/usr/bin/env python3
"""Sign the update manifest of the packaged archives, ready to upload as one directory.

Reads the update address and the public key that the packages were built with from
BYOK_UPDATE_FEED_URL and BYOK_UPDATE_PUBLIC_KEY.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PLATFORMS = ("macos-aarch64", "macos-x86_64", "windows-x86_64", "linux-x86_64")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--key", type=Path, required=True, help="The .secret file of nsh keygen")
    parser.add_argument("--out", type=Path, required=True, help="New output directory")
    parser.add_argument("--notes", type=Path, help="A text file with what changed")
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
    # The address is a build setting of Boki. Only this copy of nsh.json holds it, for NSH to read.
    app["updater"] = {"url": url, "publicKey": public}
    out.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out.parent) as scratch:
        entry, feed = Path(scratch) / "entry", Path(scratch) / "feed"
        entry.mkdir()
        feed.mkdir()
        (entry / "nsh.json").write_text(json.dumps(app))
        files = []
        for platform, path in archives.items():
            suffix = ".tar.gz" if path.name.endswith(".tar.gz") else path.suffix
            named = feed / f"{app['name']}-{app['version']}-{platform}{suffix}"
            shutil.copyfile(path, named)
            files.append(str(named))
        notes = ["--notes", str(args.notes.absolute())] if args.notes else []
        subprocess.run(["nsh", "update-manifest", "--entry", str(entry), "--key",
                        str(args.key.absolute()), "--out", str(feed), *notes, *files], check=True)
        manifest = json.loads((feed / "latest.json").read_bytes())
        # Boki refuses an asset without a digest and a size.
        if len(manifest["platforms"]) != len(archives) or not all(
            asset.get("sha256") and asset.get("size") for asset in manifest["platforms"].values()
        ):
            raise ValueError("The manifest does not cover every archive")
        feed.rename(out)
    print(out)


if __name__ == "__main__":
    main()
