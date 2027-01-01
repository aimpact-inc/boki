#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
manifest="${repo_root}/scripts/pi-runtime-manifest.json"
hc_manifest="${repo_root}/scripts/hc-manifest.json"
out_dir="${repo_root}/.nsh/out"
arch=""
sign_id="-"
offline=0

usage() {
  cat <<'EOF'
Usage: scripts/package-macos.sh [OPTIONS]

Packages Boki.app via `nsh package --target macos`, bundles `boki-worker` and
the SHA-256-pinned `pi-runtime` inside `Contents/MacOS/`, puts the pinned
`Herdr Core.app` (hc) into `Contents/Helpers/` with the signature of its maker,
signs sidecars and the outer app inside-out with Hardened Runtime (and
`--timestamp` for non-`-` identities), and verifies the signed app and its
Boki.zip readback.

Options:
  --out <DIR>        Output directory (default: .nsh/out)
  --arch <ARCH>      arm64 or x86_64 (default: host arch; universal refused)
  --sign <IDENTITY>  Code signing identity (default: - ad-hoc)
  --offline          Do not download from the network; use cached inputs
  -h, --help         Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --out)
      out_dir="$2"
      shift 2
      ;;
    --arch)
      arch="$2"
      shift 2
      ;;
    --sign)
      sign_id="$2"
      shift 2
      ;;
    --offline)
      offline=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "error: scripts/package-macos.sh runs on macOS only" >&2
  exit 1
fi

if [[ -z "$arch" ]]; then
  case "$(uname -m)" in
    arm64) arch="arm64" ;;
    x86_64) arch="x86_64" ;;
    other)
      echo "error: unsupported macOS host arch: $other" >&2
      exit 1
      ;;
  esac
fi

case "$arch" in
  arm64) rust_target="aarch64-apple-darwin" ;;
  x86_64) rust_target="x86_64-apple-darwin" ;;
  universal)
    echo "error: --arch universal is unsupported because byok-worker Pin::Release pins single-arch pi-runtime SHA-256 digests" >&2
    exit 1
    ;;
  *)
    echo "error: unsupported --arch '$arch' (expected arm64 or x86_64)" >&2
    exit 1
    ;;
esac

if [[ -z "$sign_id" ]]; then
  echo "error: --sign requires a non-empty code signing identity" >&2
  exit 1
fi

for file in "$manifest" "$hc_manifest"; do
  if [[ ! -f "$file" ]]; then
    echo "error: missing manifest: $file" >&2
    exit 1
  fi
done

code_sha="$(jq -er --arg t "$rust_target" '.archives | to_entries[] | select(.value.target == $t) | .value.codeSha256' "$manifest")"

for tool in jq shasum unzip curl tar codesign xattr nsh cargo ditto; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "error: required tool not found in PATH: $tool" >&2
    exit 1
  fi
done

version="$(jq -er '.version' "$manifest")"
archive="$(jq -er --arg t "$rust_target" '.archives | to_entries[] | select(.value.target == $t) | .key' "$manifest")"
archive_sha="$(jq -er --arg t "$rust_target" '.archives | to_entries[] | select(.value.target == $t) | .value.sha256' "$manifest")"
exe_sha="$(jq -er --arg t "$rust_target" '.archives | to_entries[] | select(.value.target == $t) | .value.executableSha256' "$manifest")"

sha256_of() {
  shasum -a 256 "$1" | awk '{print $1}'
}

resolve_pi_runtime() {
  if [[ -n "${BOKI_PI_RUNTIME_BIN:-}" ]]; then
    if [[ ! -f "$BOKI_PI_RUNTIME_BIN" ]]; then
      echo "error: BOKI_PI_RUNTIME_BIN not found: $BOKI_PI_RUNTIME_BIN" >&2
      exit 1
    fi
    local actual
    actual="$(sha256_of "$BOKI_PI_RUNTIME_BIN")"
    if [[ "$actual" != "$exe_sha" ]]; then
      echo "error: BOKI_PI_RUNTIME_BIN SHA-256 mismatch (expected $exe_sha, got $actual)" >&2
      exit 1
    fi
    printf '%s\n' "$BOKI_PI_RUNTIME_BIN"
    return
  fi

  local cache_dir="${HOME}/.cache/boki/pi-runtime-${version}-${rust_target}"
  local cached_bin="${cache_dir}/pi-runtime"
  if [[ -f "$cached_bin" ]]; then
    local actual
    actual="$(sha256_of "$cached_bin")"
    if [[ "$actual" == "$exe_sha" ]]; then
      printf '%s\n' "$cached_bin"
      return
    fi
    echo "warn: cached pi-runtime SHA-256 mismatch ($actual != $exe_sha); refreshing" >&2
  fi

  if [[ "$offline" -eq 1 ]]; then
    echo "error: --offline set and verified pi-runtime v${version} (${rust_target}) not found at $cached_bin" >&2
    exit 1
  fi

  mkdir -p "$cache_dir"
  local url="https://github.com/aimpact-inc/pi-runtime/releases/download/v${version}/${archive}"
  local zip_path="${cache_dir}/${archive}"
  curl --fail --silent --show-error --location --retry 3 --output "$zip_path" "$url"
  local got_zip_sha
  got_zip_sha="$(sha256_of "$zip_path")"
  if [[ "$got_zip_sha" != "$archive_sha" ]]; then
    echo "error: archive SHA-256 mismatch for $archive (expected $archive_sha, got $got_zip_sha)" >&2
    exit 1
  fi
  unzip -q -o "$zip_path" pi-runtime -d "$cache_dir"
  chmod 0755 "$cached_bin"
  local got_exe_sha
  got_exe_sha="$(sha256_of "$cached_bin")"
  if [[ "$got_exe_sha" != "$exe_sha" ]]; then
    echo "error: extracted pi-runtime SHA-256 mismatch (expected $exe_sha, got $got_exe_sha)" >&2
    exit 1
  fi
  printf '%s\n' "$cached_bin"
}

hc_version="$(jq -er '.version' "$hc_manifest")"
hc_field() {
  jq -er --arg t "$rust_target" --arg f "$1" \
    '.archives | to_entries[] | select(.value.target == $t) | if $f == "name" then .key else .value[$f] end' "$hc_manifest"
}

# Prints the path of the pinned hc archive; its hash is checked on every run.
resolve_hc() {
  local name url sha cache_dir archive_path got
  name="$(hc_field name)"
  url="$(hc_field url)"
  sha="$(hc_field sha256)"
  cache_dir="${HOME}/.cache/boki/herdr-core-${hc_version}-${rust_target}"
  archive_path="${cache_dir}/${name}"
  if [[ -f "$archive_path" ]]; then
    got="$(sha256_of "$archive_path")"
    if [[ "$got" == "$sha" ]]; then
      printf '%s\n' "$archive_path"
      return
    fi
    echo "warn: cached $name SHA-256 mismatch ($got != $sha); refreshing" >&2
  fi
  if [[ "$offline" -eq 1 ]]; then
    echo "error: --offline set and verified hc v${hc_version} (${rust_target}) not found at $archive_path" >&2
    exit 1
  fi
  mkdir -p "$cache_dir"
  curl --fail --silent --show-error --location --retry 3 --output "$archive_path" "$url"
  got="$(sha256_of "$archive_path")"
  if [[ "$got" != "$sha" ]]; then
    echo "error: archive SHA-256 mismatch for $name (expected $sha, got $got)" >&2
    exit 1
  fi
  printf '%s\n' "$archive_path"
}

# The app is signed by Herdr, and is the pinned version. Boki checks the same signature before it
# runs it (src/code/install.rs).
verify_hc() {
  local app="$1" identifier team got
  identifier="$(jq -er '.identifier' "$hc_manifest")"
  team="$(jq -er '.team' "$hc_manifest")"
  codesign --verify --strict -R "=identifier \"$identifier\" and anchor apple generic and certificate leaf[subject.OU] = \"$team\"" "$app"
  got="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Contents/Info.plist")"
  if [[ "$got" != "$hc_version" ]]; then
    echo "error: $app is hc $got, not $hc_version" >&2
    exit 1
  fi
}

pi_bin="$(resolve_pi_runtime)"
hc_archive="$(resolve_hc)"

mkdir -p "$out_dir"
out_dir="$(cd "$out_dir" && pwd)"
scratch="$(mktemp -d "${out_dir}/.boki-verify.XXXXXXXX")"
trap 'rm -rf -- "$scratch"' EXIT

mkdir "$scratch/hc"
tar -xzf "$hc_archive" -C "$scratch/hc"
hc_app="$scratch/hc/Herdr Core.app"
verify_hc "$hc_app"

nsh_args=(package --target macos --arch "$arch" -o "$out_dir")
cargo_args=(build --release --locked -p boki-worker --target "$rust_target")
if [[ "$offline" -eq 1 ]]; then
  nsh_args+=(--offline)
  cargo_args+=(--offline)
fi

(cd "$repo_root" && nsh "${nsh_args[@]}")

app_bundle=""
if [[ -d "${out_dir}/Boki.app" ]]; then
  app_bundle="${out_dir}/Boki.app"
else
  app_bundle="$(find "$out_dir" -maxdepth 1 -type d -name '*.app' -print -quit)"
fi
if [[ -z "$app_bundle" || ! -f "${app_bundle}/Contents/Info.plist" ]]; then
  echo "error: packaged .app bundle not found in $out_dir" >&2
  exit 1
fi

bundle_exe_name="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "${app_bundle}/Contents/Info.plist")"
macos_dir="${app_bundle}/Contents/MacOS"
if [[ ! -f "${macos_dir}/${bundle_exe_name}" ]]; then
  echo "error: bundle executable missing: ${macos_dir}/${bundle_exe_name}" >&2
  exit 1
fi

worker_bin="${repo_root}/target/${rust_target}/release/boki-worker"
(cd "$repo_root" && cargo "${cargo_args[@]}")
if [[ ! -f "$worker_bin" ]]; then
  # Support split build-dir setups (e.g. huacnlee/cargo).
  worker_bin="$(
    cd "$repo_root" && cargo "${cargo_args[@]}" --message-format=json \
      | jq -er 'select(.executable != null and .target.name == "boki-worker") | .executable' \
      | tail -n 1
  )"
fi
if [[ ! -f "$worker_bin" ]]; then
  echo "error: built boki-worker binary not found" >&2
  exit 1
fi

install -m 0755 "$worker_bin" "${macos_dir}/boki-worker"
cp "$pi_bin" "${macos_dir}/pi-runtime"
chmod 0755 "${macos_dir}/pi-runtime"

got_pi_sha="$(sha256_of "${macos_dir}/pi-runtime")"
if [[ "$got_pi_sha" != "$exe_sha" ]]; then
  echo "error: bundled pi-runtime SHA-256 mismatch before signing (expected $exe_sha, got $got_pi_sha)" >&2
  exit 1
fi

# Sign sidecars and outer bundle inside-out with Hardened Runtime (and
# --timestamp for non-ad-hoc identities). byok-worker verifies pi-runtime via
# its signing-invariant `codeSha256` manifest digest.
messenger="${app_bundle}/Contents/Resources/messenger"
messenger_args=("$messenger" "$rust_target")
if [[ "$offline" -eq 1 ]]; then
  messenger_args+=(--offline)
fi
"${BOKI_NODE_BIN:-node}" "$repo_root/scripts/package-messenger.mjs" "${messenger_args[@]}"
xattr -cr "$app_bundle"
sign_flags=(--force --options runtime)
if [[ "$sign_id" != "-" ]]; then
  sign_flags+=(--timestamp)
fi
codesign "${sign_flags[@]}" --entitlements "$repo_root/scripts/messenger-node.entitlements" --sign "$sign_id" "$messenger/node"
codesign "${sign_flags[@]}" --sign "$sign_id" "${macos_dir}/pi-runtime"
codesign "${sign_flags[@]}" --sign "$sign_id" "${macos_dir}/boki-worker"

# Never signed again: its signature and its notarization ticket are Herdr's. The texts stand in
# Resources because Helpers may only hold code.
bundled_hc="${app_bundle}/Contents/Helpers/Herdr Core.app"
install -m 0644 "$repo_root/LICENSE" "$app_bundle/Contents/Resources/LICENSE"
hc_texts="${app_bundle}/Contents/Resources/licenses/herdr-core"
rm -rf -- "$bundled_hc" "$hc_texts"
mkdir -p "$(dirname "$bundled_hc")" "$hc_texts"
ditto --norsrc --noextattr --noacl "$hc_app" "$bundled_hc"
install -m 0644 "$scratch/hc/LICENSE" "$scratch/hc/THIRD-PARTY-NOTICES" "$hc_texts/"
# Herdr's archive keeps its seals readable by their owner alone, and to another account of the
# computer the copy would look damaged. A signature does not cover modes.
chmod -R a+rX "$app_bundle"
plist="$app_bundle/Contents/Info.plist"
plutil -replace NSAppleEventsUsageDescription -string 'Boki controls Messages only when you connect iMessage.' "$plist"
plutil -replace NSMicrophoneUsageDescription -string 'Boki listens while you dictate a message draft.' "$plist"
plutil -replace NSSpeechRecognitionUsageDescription -string 'Boki uses system dictation to transcribe your draft.' "$plist"
codesign "${sign_flags[@]}" --entitlements "$repo_root/scripts/desktop.entitlements" --sign "$sign_id" "$app_bundle"
codesign -d --entitlements :- "$app_bundle" 2>/dev/null | plutil -convert json -o - - | jq -e '. == {"com.apple.security.device.audio-input": true}' >/dev/null

codesign --verify --strict --verbose=2 "${macos_dir}/pi-runtime"
codesign --verify --strict --verbose=2 "${macos_dir}/boki-worker"
codesign --verify --deep --strict --verbose=2 "$app_bundle"
verify_hc "$bundled_hc"
diff -r "$hc_app" "$bundled_hc"

# Archive only after signing the complete tree. A bare NSH archive cannot run the agent.
# The updater extracts ZIP members literally. AppleDouble entries invalidate the seal.
ditto -c -k --norsrc --noextattr --noacl --keepParent "$app_bundle" "$scratch/Boki.zip"
unzip -q "$scratch/Boki.zip" -d "$scratch/check"
readback="$scratch/check/$(basename "$app_bundle")"
codesign --verify --deep --strict "$readback"
for file in "$bundle_exe_name" boki-worker pi-runtime; do
  test -x "$readback/Contents/MacOS/$file"
  cmp "$macos_dir/$file" "$readback/Contents/MacOS/$file"
done
cmp "$repo_root/LICENSE" "$readback/Contents/Resources/LICENSE"
diff -r "$messenger" "$readback/Contents/Resources/messenger"
codesign --verify --strict "$readback/Contents/Resources/messenger/node"
verify_hc "$readback/Contents/Helpers/Herdr Core.app"
diff -r "$hc_app" "$readback/Contents/Helpers/Herdr Core.app"
test -x "$readback/Contents/Helpers/Herdr Core.app/Contents/MacOS/herdr-core"
closed="$(find "$readback" \( ! -perm -444 -o -type d ! -perm -555 \) -print)"
if [[ -n "$closed" ]]; then
  echo "error: other accounts of the computer cannot read: $closed" >&2
  exit 1
fi
mv "$scratch/Boki.zip" "$out_dir/Boki.zip"

echo "Packaged: ${app_bundle}"
echo "Executable: ${macos_dir}/${bundle_exe_name}"
echo "Worker: ${macos_dir}/boki-worker"
echo "Runtime: ${macos_dir}/pi-runtime (v${version}, codeSha256=${code_sha})"
echo "hc: ${bundled_hc} (v${hc_version})"
