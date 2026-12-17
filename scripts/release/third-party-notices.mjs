// Regenerates THIRD-PARTY-NOTICES.txt at the repo root: the licences of every Rust crate and
// JavaScript package that ships in OtherLook. tauri.conf.json bundles the file next to the
// app (bundle.resources) and the About dialog shows it. Run after changing dependencies:
//
//   node scripts/release/third-party-notices.mjs
//
// Needs cargo-about (`cargo install cargo-about --locked --features cli`). The JavaScript
// side comes from license-checker (fetched through npx), limited to the packages whose code
// actually ends up in the built frontend, found from a source-mapped Vite build.

import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const here = join(root, "scripts", "release");
const run = (cmd, args, opts = {}) =>
  execFileSync(cmd, args, { cwd: root, encoding: "utf8", maxBuffer: 64 * 1024 * 1024, ...opts });
// npx through node itself: Windows won't spawn npx.cmd without a shell.
const npxCli = join(dirname(process.execPath), "node_modules", "npm", "bin", "npx-cli.js");
const npx = (args, opts) =>
  existsSync(npxCli) ? run(process.execPath, [npxCli, ...args], opts) : run("npx", args, { shell: true, ...opts });

const work = mkdtempSync(join(tmpdir(), "otherlook-notices-"));
try {
  // Rust: every crate in the Windows build, grouped by licence with the full texts.
  console.log("notices: cargo about generate");
  const rustOut = join(work, "rust.txt");
  run("cargo", ["about", "generate", "--workspace", "-c", join(here, "about.toml"), join(here, "about.hbs"), "-o", rustOut], {
    stdio: ["ignore", "inherit", "pipe"],
  });
  const rust = readFileSync(rustOut, "utf8").trim();

  // JavaScript: the packages Vite bundles (svelte is a devDependency, but its runtime ships).
  console.log("notices: vite build with source maps");
  const dist = join(work, "dist");
  run(process.execPath, [join(root, "node_modules", "vite", "bin", "vite.js"), "build", "--sourcemap", "--outDir", dist, "--emptyOutDir", "--logLevel", "warn"], { stdio: "inherit" });
  const shipped = new Set();
  const walk = (dir) => {
    for (const e of readdirSync(dir, { withFileTypes: true })) {
      const p = join(dir, e.name);
      if (e.isDirectory()) walk(p);
      else if (e.name.endsWith(".map")) {
        for (const src of JSON.parse(readFileSync(p, "utf8")).sources ?? []) {
          const m = /node_modules\/((?:@[^/]+\/)?[^/]+)\//.exec(src.replace(/\\/g, "/"));
          if (m) shipped.add(m[1]);
        }
      }
    }
  };
  walk(dist);
  // Runtime dependencies count even when tree-shaken down to nothing.
  const pkg = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));
  for (const name of Object.keys(pkg.dependencies ?? {})) shipped.add(name);

  console.log("notices: license-checker");
  const all = JSON.parse(npx(["--yes", "license-checker@25", "--json", "--start", root], { stdio: ["ignore", "pipe", "ignore"] }));
  const js = Object.entries(all)
    .map(([id, info]) => ({ id, name: id.slice(0, id.lastIndexOf("@")), ...info }))
    .filter((p) => shipped.has(p.name) && p.name !== pkg.name)
    .sort((a, b) => a.id.localeCompare(b.id));
  const missing = [...shipped].filter((n) => !js.some((p) => p.name === n));
  if (missing.length) throw new Error(`no licence information for: ${missing.join(", ")}`);

  const jsText = js
    .map((p) => {
      const text = p.licenseFile && existsSync(p.licenseFile) && !/readme/i.test(p.licenseFile)
        ? readFileSync(p.licenseFile, "utf8").trim()
        : `Licensed under ${p.licenses}.`;
      return `${"-".repeat(80)}\n${p.id}  (${p.licenses})${p.repository ? `  ${p.repository}` : ""}\n\n${text}\n`;
    })
    .join("\n");

  const year = new Date().getFullYear();
  const out = [
    "OtherLook: third-party notices",
    "=".repeat(30),
    "",
    `OtherLook is Copyright ${year} Otherworld Dev Ltd, free software under the GNU AGPL v3 or later (see LICENSE).`,
    "",
    "OtherLook includes the open-source software listed below. Each component is used under",
    "its own licence, reproduced here. Where a component is offered under a choice of licences",
    "(for example \"MIT OR Apache-2.0\"), OtherLook uses it under the one shown.",
    "",
    "The Windows installer is built with NSIS (zlib/libpng licence). OtherLook uses the",
    "Microsoft Edge WebView2 runtime that ships with Windows; it is not part of this package.",
    "",
    "",
    "RUST CRATES",
    "=".repeat(11),
    "",
    rust,
    "",
    "",
    "JAVASCRIPT PACKAGES",
    "=".repeat(19),
    "",
    jsText,
  ].join("\n").replace(/\r\n/g, "\n");
  writeFileSync(join(root, "THIRD-PARTY-NOTICES.txt"), out);
  console.log(`notices: wrote THIRD-PARTY-NOTICES.txt (${js.length} JavaScript packages)`);
} finally {
  rmSync(work, { recursive: true, force: true });
}
