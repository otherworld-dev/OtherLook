// Builds a signed release and the files the auto-updater reads. See scripts/release/README.md.
//
//   node scripts/release/build.mjs [--notes "What changed" | --notes-file notes.md]
//                                  [--base-url https://api.otherworld.dev/downloads/otherlook]
//                                  [--out target/release/updates]
//                                  [--publish [--channel stable|beta] [--rollout 1-100]]
//                                  [-- <extra `tauri build` args>]
//
// 1. Runs `tauri build` with updater artifacts switched on (`--config`; tauri.conf.json keeps
//    them off, so a plain `npm run tauri build` works without the key) and
//    TAURI_SIGNING_PRIVATE_KEY set, so the bundler writes an updater signature (.sig) next to
//    the installer. The key comes from TAURI_SIGNING_PRIVATE_KEY if
//    set, else the file in OTHERLOOK_UPDATER_KEY, else ~/.tauri/otherlook-updater.key; its
//    password from TAURI_SIGNING_PRIVATE_KEY_PASSWORD, else <key file>.password.txt.
//    Neither is ever printed. Windows code signing (scripts/release/sign.mjs) happens during
//    the same build when its environment variables are set.
// 2. Copies the installer to <out>/<version>/ and writes <out>/latest.json, a static
//    manifest kept for reference and for testing an update locally.
// 3. With --publish, uploads the installer to Otherworld Web Services and then publishes the
//    release on --channel (default stable) to --rollout percent of installs (default 100),
//    through publish.mjs. A failed upload stops it before anything is published. The admin
//    token comes from OTHERWORLD_ADMIN_TOKEN, is never printed, and is checked before the
//    build starts.

import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { adminToken, checkPublishOptions, DEFAULT_API_BASE, PRODUCT, publish } from "./publish.mjs";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");

function parseArgs(argv) {
  const apiBase = (process.env.OTHERWORLD_API_BASE || DEFAULT_API_BASE).replace(/[/]+$/, "");
  const opts = {
    apiBase,
    // Where installers are served: the Otherworld Web Services downloads area.
    downloadsBase: `${apiBase}/downloads/${PRODUCT}`,
    baseUrl: process.env.OTHERLOOK_RELEASE_BASE_URL || "",
    notes: "",
    out: join(root, "target", "release", "updates"),
    publish: false,
    channel: "stable",
    rollout: 100,
    extra: [],
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const value = () => {
      if (i + 1 >= argv.length) throw new Error(`${a} needs a value`);
      return argv[++i];
    };
    if (a === "--") {
      opts.extra = argv.slice(i + 1);
      break;
    } else if (a === "--base-url") opts.baseUrl = value();
    else if (a === "--notes") opts.notes = value();
    else if (a === "--notes-file") opts.notes = readFileSync(value(), "utf8").trim();
    else if (a === "--out") opts.out = resolve(value());
    else if (a === "--publish") opts.publish = true;
    else if (a === "--channel" || a === "--rollout") {
      const v = value().trim();
      if (a === "--channel") opts.channel = v.toLowerCase();
      else opts.rollout = Number(v.replace(/%$/, ""));
      opts.publishFlags = true;
    }
    else throw new Error(`unknown option ${a}`);
  }
  opts.baseUrl = (opts.baseUrl || opts.downloadsBase).replace(/[/]+$/, "");
  return opts;
}

function signingEnv() {
  const env = { ...process.env };
  if (!env.TAURI_SIGNING_PRIVATE_KEY) {
    const keyFile = env.OTHERLOOK_UPDATER_KEY || join(homedir(), ".tauri", "otherlook-updater.key");
    if (!existsSync(keyFile)) throw new Error(`no updater signing key: set TAURI_SIGNING_PRIVATE_KEY or put the key at ${keyFile}`);
    env.TAURI_SIGNING_PRIVATE_KEY = readFileSync(keyFile, "utf8").trim();
    const pwFile = `${keyFile}.password.txt`;
    if (!env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD && existsSync(pwFile)) {
      env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD = readFileSync(pwFile, "utf8").trim();
    }
  }
  if (env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD == null) env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD = "";
  return env;
}

const ARCH = { x64: "x86_64", arm64: "aarch64", x86: "i686" };

/** The NSIS installers (with .sig) this build wrote, newest first. */
function builtInstallers(since) {
  const found = [];
  // Honour CARGO_TARGET_DIR, as tauri build does.
  const target = process.env.CARGO_TARGET_DIR || join(root, "target");
  for (const dir of [join(target, "release", "bundle", "nsis"), join(target, "debug", "bundle", "nsis")]) {
    if (!existsSync(dir)) continue;
    for (const f of readdirSync(dir)) {
      const m = /^(.+)_(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)_(x64|arm64|x86)-setup\.exe$/.exec(f);
      const sig = join(dir, `${f}.sig`);
      if (!m || !existsSync(sig) || statSync(sig).mtimeMs < since) continue;
      found.push({ file: join(dir, f), name: f, sig, version: m[2], arch: ARCH[m[3]], mtime: statSync(sig).mtimeMs });
    }
  }
  return found.sort((a, b) => b.mtime - a.mtime);
}

const opts = parseArgs(process.argv.slice(2));
// Everything --publish needs is checked before the (long) build, so it can't fail at the end
// for want of a token or a typo.
let token = null;
if (opts.publish) {
  checkPublishOptions(opts);
  token = adminToken();
  if (opts.baseUrl !== opts.downloadsBase) {
    throw new Error(`--publish uploads to ${opts.downloadsBase}, so --base-url (${opts.baseUrl}) can't point elsewhere`);
  }
} else if (opts.publishFlags) {
  throw new Error("--channel and --rollout only apply with --publish");
}
const started = Date.now();

console.log(`release: tauri build ${opts.extra.join(" ")}`.trim());
// Only release builds sign for the updater: with the artifacts on, `tauri build` fails
// without the private key, so tauri.conf.json leaves them off for everyday builds.
const updaterConfig = JSON.stringify({ bundle: { createUpdaterArtifacts: true } });
execFileSync(process.execPath, [join(root, "node_modules", "@tauri-apps", "cli", "tauri.js"), "build", "--config", updaterConfig, ...opts.extra], {
  cwd: root,
  env: signingEnv(),
  stdio: "inherit",
});

const installers = builtInstallers(started);
if (!installers.length) {
  throw new Error("the build wrote no signed NSIS installer: was the signing key found?");
}
const { version } = installers[0];
const platforms = {};
const copied = [];
mkdirSync(join(opts.out, version), { recursive: true });
for (const i of installers.filter((x) => x.version === version)) {
  copyFileSync(i.file, join(opts.out, version, i.name));
  copied.push({ name: i.name, file: join(opts.out, version, i.name) });
  const entry = { signature: readFileSync(i.sig, "utf8").trim(), url: `${opts.baseUrl}/${version}/${encodeURIComponent(i.name)}` };
  // The updater looks for "<os>-<arch>-<installer>" first, then "<os>-<arch>".
  platforms[`windows-${i.arch}-nsis`] = entry;
  platforms[`windows-${i.arch}`] = entry;
  console.log(`release: ${i.name} -> ${join(opts.out, version)}`);
}
const manifest = { version, notes: opts.notes || `OtherLook ${version}`, pub_date: new Date().toISOString().replace(/\.\d{3}Z$/, "Z"), platforms };
writeFileSync(join(opts.out, "latest.json"), `${JSON.stringify(manifest, null, 2)}\n`);
console.log(`release: wrote ${join(opts.out, "latest.json")} for ${version}`);

if (opts.publish) {
  await publish({ apiBase: opts.apiBase, token, manifest, installers: copied, channel: opts.channel, rollout: opts.rollout });
}
