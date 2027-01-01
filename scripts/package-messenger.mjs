// Build the transport from the very same SDK source as the desktop Host.
import {execFileSync} from "node:child_process";
import {dirname, join, resolve} from "node:path";
import assert from "node:assert/strict";

const [dest, target, mode] = process.argv.slice(2);
assert(dest && target, "Supply the output directory and Rust target");
const offline = mode === "--offline";
const arch = target.split("-")[0];
assert.equal(process.arch, {aarch64: "arm64", x86_64: "x64"}[arch], "Build with a Node distribution for the target CPU");
const args = ["metadata", "--format-version=1", "--locked", "--filter-platform", target];
if (offline) args.push("--offline");
const metadata = JSON.parse(execFileSync("cargo", args, {
  cwd: resolve(import.meta.dirname, ".."), encoding: "utf8", maxBuffer: 64 * 1024 * 1024,
}));
const packages = metadata.packages.filter(p => p.name === "byok-channels");
assert.equal(packages.length, 1, "The desktop must pin one byok-channels");
const bundle = join(dirname(packages[0].manifest_path), "bridge", "package.mjs");
const source = process.env.BOKI_MINGLE_CHECKOUT;
if (offline) assert(source, "--offline needs BOKI_MINGLE_CHECKOUT at the SDK's pinned revision");
const options = [bundle, resolve(dest)];
if (source) options.push(resolve(source));
execFileSync(process.execPath, options, {
  stdio: "inherit",
  env: offline ? {...process.env, npm_config_offline: "true"} : process.env,
});
