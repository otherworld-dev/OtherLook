// Regenerates every app icon from assets/: node scripts/icons.mjs
//
// 1. `tauri icon assets/icon-manifest.json` writes src-tauri/icons and the Android mipmaps
//    (legacy, round, and the adaptive foreground, background and themed monochrome) from
//    icon.svg, the Other family master, and its adaptive layers (the foreground already
//    inside the safe zone).
// 2. Everything drawn at 64 px or below (so 200% scaling too) comes from
//    assets/icon-small.svg instead, the family's bolder taskbar and tray variant (thicker
//    ring, bigger glyph), never a downscaled master: the 16 to 64 px layers of icon.ico
//    (title bar, taskbar, Explorer), 32x32.png (the Linux window icon) and 64x64.png, the
//    30 and 44 px Store tiles and the 50 px StoreLogo, and the 48 px mdpi Android
//    launchers. Don't redraw either drawing; both are the family's exports.
// The iOS set tauri also writes is dropped: OtherLook has no iOS build.
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const tauri = join(root, "node_modules", "@tauri-apps", "cli", "tauri.js");
const run = (...args) => execFileSync(process.execPath, [tauri, "icon", ...args], { cwd: root, stdio: "inherit" });
const icons = join(root, "src-tauri", "icons");
const mipmap = join(root, "src-tauri", "gen", "android", "app", "src", "main", "res", "mipmap-mdpi");

/** The ICO's small layers, as the brief's otherlook.ico has them. */
const SMALL = [16, 20, 24, 32, 40, 48, 64];

run("assets/icon-manifest.json");
rmSync(join(icons, "ios"), { recursive: true, force: true });

const tmp = mkdtempSync(join(tmpdir(), "otherlook-icons-"));
try {
  run("assets/icon-small.svg", "-o", tmp);
  run("assets/icon-small.svg", "-o", join(tmp, "png"), "-p", SMALL.join(","));

  for (const f of ["32x32.png", "64x64.png", "Square30x30Logo.png", "Square44x44Logo.png", "StoreLogo.png"]) copyFileSync(join(tmp, f), join(icons, f));
  for (const f of ["ic_launcher.png", "ic_launcher_round.png"]) copyFileSync(join(tmp, "android", "mipmap-mdpi", f), join(mipmap, f));

  const ico = join(icons, "icon.ico");
  const large = entries(readFileSync(ico)).filter((e) => e.size > Math.max(...SMALL));
  const small = SMALL.map((s) => pngEntry(s, readFileSync(join(tmp, "png", `${s}x${s}.png`))));
  const merged = [...small, ...large];
  writeFileSync(ico, build(merged));
  console.log(`icon.ico: ${merged.map((e) => `${e.size}${e.size <= 64 ? " (small)" : ""}`).join(", ")}`);
} finally {
  rmSync(tmp, { recursive: true, force: true });
}

/** The images of an .ico file, each with its 16-byte directory entry. */
function entries(buf) {
  const n = buf.readUInt16LE(4);
  return Array.from({ length: n }, (_, i) => {
    const dir = buf.subarray(6 + 16 * i, 22 + 16 * i);
    const len = dir.readUInt32LE(8);
    const off = dir.readUInt32LE(12);
    return { size: dir[0] || 256, dir: Buffer.from(dir), data: buf.subarray(off, off + len) };
  });
}

/** A PNG-compressed .ico image of the given size (32-bit, as Windows Vista and later read). */
function pngEntry(size, data) {
  const dir = Buffer.alloc(16);
  dir[0] = size % 256;
  dir[1] = size % 256;
  dir.writeUInt16LE(1, 4);
  dir.writeUInt16LE(32, 6);
  return { size, dir, data };
}

function build(list) {
  const head = Buffer.alloc(6);
  head.writeUInt16LE(1, 2);
  head.writeUInt16LE(list.length, 4);
  let off = 6 + 16 * list.length;
  const dirs = list.map((e) => {
    const d = Buffer.from(e.dir);
    d.writeUInt32LE(e.data.length, 8);
    d.writeUInt32LE(off, 12);
    off += e.data.length;
    return d;
  });
  return Buffer.concat([head, ...dirs, ...list.map((e) => e.data)]);
}
