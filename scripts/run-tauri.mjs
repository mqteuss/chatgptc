import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { finalizeNsisInstaller } from "./finalize-installer.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PROJECT_ROOT = path.resolve(__dirname, "..");
const TAURI_BIN = path.join(PROJECT_ROOT, "node_modules", "@tauri-apps", "cli", "tauri.js");

const args = process.argv.slice(2);
const result = spawnSync(process.execPath, [TAURI_BIN, ...args], {
  cwd: PROJECT_ROOT,
  stdio: "inherit",
});

if (result.error) {
  throw result.error;
}
if ((result.status ?? 1) !== 0) {
  process.exit(result.status ?? 1);
}

function buildIncludesNsis(cliArgs) {
  let sawBundlesFlag = false;
  let bundles = [];
  for (let i = 0; i < cliArgs.length; i += 1) {
    const arg = cliArgs[i];
    if (arg.startsWith("--bundles=") || arg.startsWith("-b=")) {
      sawBundlesFlag = true;
      bundles.push(...arg.slice(arg.indexOf("=") + 1).split(","));
    } else if (arg === "--bundles" || arg === "-b") {
      sawBundlesFlag = true;
      for (let j = i + 1; j < cliArgs.length; j += 1) {
        if (cliArgs[j].startsWith("-")) break;
        bundles.push(...cliArgs[j].split(","));
        i = j;
      }
    }
  }
  if (!sawBundlesFlag) return true;
  const normalized = bundles.map((b) => b.trim().toLowerCase()).filter(Boolean);
  return normalized.length === 0 || normalized.includes("all") || normalized.includes("nsis");
}

const isBuild = args[0] === "build";
const skipHelpOrNoBundle =
  args.includes("--help") ||
  args.includes("-h") ||
  args.includes("--version") ||
  args.includes("-V") ||
  args.includes("--no-bundle");

if (isBuild && !skipHelpOrNoBundle && buildIncludesNsis(args)) {
  const debug = args.includes("--debug") || args.includes("-d");
  finalizeNsisInstaller({ debug });
}
