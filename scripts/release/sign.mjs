// Windows code signing hook. tauri.conf.json's bundle.windows.signCommand runs this for every
// file the bundler signs (otherlook.exe, the MCP sidecar, the installer and its uninstaller):
//
//   node scripts/release/sign.mjs <file>
//
// It signs with whichever of these is configured, and does nothing (an unsigned build) when
// neither is, so local and CI builds work without a certificate. The options are in the private code signing notes.
//
// 1. A certificate in the Windows certificate store or on a hardware token (OV or EV):
//      OTHERLOOK_SIGN_THUMBPRINT      SHA-1 thumbprint of the certificate
//      OTHERLOOK_SIGN_TIMESTAMP_URL   optional, default http://timestamp.digicert.com
//      OTHERLOOK_SIGNTOOL             optional path to signtool.exe (else PATH, else the Windows SDK)
//
// 2. Azure Trusted Signing (now "Artifact Signing"), through trusted-signing-cli
//    (`cargo install trusted-signing-cli`), which signs with signtool and Microsoft's dlib:
//      OTHERLOOK_AZURE_SIGNING_ENDPOINT   e.g. https://weu.codesigning.azure.net
//      OTHERLOOK_AZURE_SIGNING_ACCOUNT    the Trusted Signing account name
//      OTHERLOOK_AZURE_SIGNING_PROFILE    the certificate profile name
//      AZURE_TENANT_ID, AZURE_CLIENT_ID, AZURE_CLIENT_SECRET   the app registration it signs as
//
// Setting both is an error, so a build never silently signs with the wrong identity.

import { execFileSync } from "node:child_process";
import { existsSync, readdirSync } from "node:fs";
import { join } from "node:path";

const file = process.argv[2];
if (!file) {
  console.error("sign: usage: node scripts/release/sign.mjs <file>");
  process.exit(2);
}

const env = (name) => (process.env[name] ?? "").trim();
const thumbprint = env("OTHERLOOK_SIGN_THUMBPRINT").replace(/\s+/g, "");
const azure = {
  endpoint: env("OTHERLOOK_AZURE_SIGNING_ENDPOINT"),
  account: env("OTHERLOOK_AZURE_SIGNING_ACCOUNT"),
  profile: env("OTHERLOOK_AZURE_SIGNING_PROFILE"),
};
const azureSet = Object.values(azure).some(Boolean);

if (thumbprint && azureSet) {
  console.error("sign: both OTHERLOOK_SIGN_THUMBPRINT and OTHERLOOK_AZURE_SIGNING_* are set; pick one.");
  process.exit(1);
}

if (!thumbprint && !azureSet) {
  console.log(`sign: no signing configured, leaving ${file} unsigned`);
  process.exit(0);
}

/** signtool.exe: the override, then PATH, then the newest x64 one in the Windows 10/11 SDK. */
function signtool() {
  const override = env("OTHERLOOK_SIGNTOOL");
  if (override) return override;
  try {
    execFileSync("where", ["signtool"], { stdio: "ignore" });
    return "signtool";
  } catch {
    // not on PATH
  }
  const kits = join(process.env["ProgramFiles(x86)"] ?? "C:\\Program Files (x86)", "Windows Kits", "10", "bin");
  if (existsSync(kits)) {
    const versions = readdirSync(kits)
      .filter((d) => /^10\./.test(d))
      .sort((a, b) => b.localeCompare(a, undefined, { numeric: true }));
    for (const v of versions) {
      const p = join(kits, v, "x64", "signtool.exe");
      if (existsSync(p)) return p;
    }
  }
  throw new Error("signtool.exe not found: install the Windows SDK or set OTHERLOOK_SIGNTOOL");
}

function run(cmd, args) {
  console.log(`sign: ${cmd} ${args.join(" ")}`);
  execFileSync(cmd, args, { stdio: "inherit" });
}

try {
  if (thumbprint) {
    const timestamp = env("OTHERLOOK_SIGN_TIMESTAMP_URL") || "http://timestamp.digicert.com";
    run(signtool(), ["sign", "/sha1", thumbprint, "/fd", "SHA256", "/tr", timestamp, "/td", "SHA256", "/d", "OtherLook", file]);
  } else {
    const missing = Object.entries(azure).filter(([, v]) => !v).map(([k]) => k);
    if (missing.length) throw new Error(`Azure Trusted Signing needs OTHERLOOK_AZURE_SIGNING_* for: ${missing.join(", ")}`);
    run("trusted-signing-cli", ["-e", azure.endpoint, "-a", azure.account, "-c", azure.profile, "-d", "OtherLook", file]);
  }
} catch (e) {
  console.error(`sign: failed to sign ${file}: ${e.message}`);
  process.exit(1);
}
