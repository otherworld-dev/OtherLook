// Builds the Android APK: `node scripts/android-build.mjs [--release] [--aab] [--symbols] [--target aarch64|armv7|i686|x86_64 ...]`
// (debug and aarch64 + x86_64 by default; --aab makes an App Bundle for Google Play instead of
// an APK). Release builds are signed with the upload key if one is set up (see
// the private Android release notes). Debug builds leave out Rust debug info, and release builds the
// symbol table, unless --symbols is given: with it a debug library is ~300 MB per ABI. Runs `tauri android build`; when that can't
// symlink the Rust library into jniLibs (Windows without Developer Mode refuses symlinks),
// it copies the freshly built library there and runs the Gradle build itself. Needs
// ANDROID_HOME, NDK_HOME and a JDK 17+; see the README's Android section.

import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, statSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const android = join(root, "src-tauri", "gen", "android");

// target -> [Rust triple, Android ABI, Gradle flavour]
const TARGETS = {
  aarch64: ["aarch64-linux-android", "arm64-v8a", "arm64"],
  armv7: ["armv7-linux-androideabi", "armeabi-v7a", "arm"],
  i686: ["i686-linux-android", "x86", "x86"],
  x86_64: ["x86_64-linux-android", "x86_64", "x86_64"],
};

const argv = process.argv.slice(2);
const release = argv.includes("--release");
const aab = argv.includes("--aab");
const format = aab ? "--aab" : "--apk";
const targets = argv.flatMap((a, i) => (argv[i - 1] === "--target" ? [a] : []));
if (!targets.length) targets.push("aarch64", "x86_64");
for (const t of targets) if (!TARGETS[t]) throw new Error(`unknown target ${t} (use ${Object.keys(TARGETS).join(", ")})`);

const profile = release ? "release" : "debug";
const Profile = release ? "Release" : "Debug";
const cap = (s) => s.charAt(0).toUpperCase() + s.slice(1);
const flavour = targets.length === 1 ? TARGETS[targets[0]][2] : "universal";

function run(cmd, args, cwd = root) {
  console.log(`android-build: ${cmd} ${args.join(" ")}`);
  return spawnSync(cmd, args, { cwd, stdio: "inherit", shell: process.platform === "win32" }).status ?? 1;
}

if (!release && !argv.includes("--symbols")) process.env.CARGO_PROFILE_DEV_STRIP = "debuginfo";
// Release libraries lose their symbol tables too (about a third of their size); Gradle's own
// strip step only removes debug info. Desktop release builds are left as they are.
if (release && !argv.includes("--symbols")) process.env.CARGO_PROFILE_RELEASE_STRIP = "symbols";

const started = Date.now();
const cli = ["tauri", "android", "build", format, ...(release ? [] : ["--debug"]), "--target", ...targets];
if (run("npx", cli) === 0) process.exit(0);

// The CLI stops at the first library it can't link, so build the rest one target at a
// time, then carry on only if every library was built just now.
const fresh = (lib) => existsSync(lib) && statSync(lib).mtimeMs >= started;
for (const t of targets) {
  const [triple, abi] = TARGETS[t];
  const lib = join(root, "target", triple, profile, "libotherlook_lib.so");
  if (!fresh(lib)) run("npx", ["tauri", "android", "build", format, ...(release ? [] : ["--debug"]), "--target", t]);
  if (!fresh(lib)) {
    console.error(`android-build: ${lib} wasn't rebuilt, so the failure above is a real one.`);
    process.exit(1);
  }
  const dest = join(android, "app", "src", "main", "jniLibs", abi, "libotherlook_lib.so");
  mkdirSync(dirname(dest), { recursive: true });
  copyFileSync(lib, dest);
  console.log(`android-build: copied ${lib} -> ${dest}`);
}

const gradlew = join(android, process.platform === "win32" ? "gradlew.bat" : "gradlew");
const task = `${aab ? "bundle" : "assemble"}${cap(flavour)}${Profile}`;
const status = run(gradlew, [task, "-x", `rustBuild${cap(flavour)}${Profile}`], android);
if (status === 0) {
  const out = aab
    ? join(android, "app", "build", "outputs", "bundle", `${flavour}${Profile}`)
    : join(android, "app", "build", "outputs", "apk", flavour, profile);
  console.log(`android-build: ${aab ? "App Bundle" : "APK"} in ${out}`);
}
process.exit(status);