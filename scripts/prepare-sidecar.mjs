// Builds the MCP server in release mode and copies it to
// src-tauri/binaries/otherlook-mcp-<target triple>[.exe], where `bundle.externalBin`
// expects it, so the installer ships it next to otherlook.exe (as otherlook-mcp.exe).
// Runs from tauri.conf.json's beforeBuildCommand.

import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");

function hostTriple() {
  const out = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
  const line = out.split(/\r?\n/).find((l) => l.startsWith("host:"));
  if (!line) throw new Error("couldn't read the host target from `rustc -vV`");
  return line.slice(5).trim();
}

const host = hostTriple();
const triple = process.env.TAURI_ENV_TARGET_TRIPLE || host;
const cross = triple !== host;
const ext = triple.includes("windows") ? ".exe" : "";
const cargoArgs = ["build", "--release", "-p", "otherlook-mcp"];
// Only cross builds need --target (and its own target folder); native ones share target/release.
if (cross) cargoArgs.push("--target", triple);
// CARGO_TARGET_DIR moves the whole target folder (the Linux build in Docker uses target/linux).
const targetDir = process.env.CARGO_TARGET_DIR ? resolve(root, process.env.CARGO_TARGET_DIR) : join(root, "target");

console.log(`prepare-sidecar: cargo ${cargoArgs.join(" ")}`);
execFileSync("cargo", cargoArgs, { cwd: root, stdio: "inherit" });

const built = cross
  ? join(targetDir, triple, "release", `otherlook-mcp${ext}`)
  : join(targetDir, "release", `otherlook-mcp${ext}`);
const dest = join(root, "src-tauri", "binaries", `otherlook-mcp-${triple}${ext}`);
mkdirSync(dirname(dest), { recursive: true });
copyFileSync(built, dest);
console.log(`prepare-sidecar: ${built} -> ${dest}`);
