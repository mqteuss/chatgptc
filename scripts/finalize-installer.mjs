import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const INSTALLER_FILENAME = "ChatGPT Code Installer.exe";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PROJECT_ROOT = path.resolve(__dirname, "..");

/** Resolve Cargo's target directory from env, .cargo/config.toml, or default path. */
export function resolveTargetDir(projectRoot = PROJECT_ROOT) {
  if (process.env.CARGO_TARGET_DIR) {
    return path.resolve(projectRoot, process.env.CARGO_TARGET_DIR);
  }
  const cargoConfigPath = path.join(projectRoot, ".cargo", "config.toml");
  if (fs.existsSync(cargoConfigPath)) {
    const raw = fs.readFileSync(cargoConfigPath, "utf8");
    const match = /^\s*target-dir\s*=\s*"([^"]+)"/m.exec(raw);
    if (match?.[1]) {
      return path.resolve(projectRoot, match[1]);
    }
  }
  return path.join(projectRoot, "src-tauri", "target");
}

/** Rename Tauri's generated `<product>_<version>_<arch>-setup.exe` to `ChatGPT Code Installer.exe`. */
export function finalizeNsisInstaller({ debug = false } = {}) {
  const confPath = path.join(PROJECT_ROOT, "src-tauri", "tauri.conf.json");
  const conf = JSON.parse(fs.readFileSync(confPath, "utf8"));
  const productName = String(conf.productName || "ChatGPT Code");

  const profile = debug ? "debug" : "release";
  const nsisDir = path.join(resolveTargetDir(), profile, "bundle", "nsis");
  if (!fs.existsSync(nsisDir)) {
    throw new Error(`Diretório NSIS não encontrado: ${nsisDir}`);
  }

  const setupPrefix = `${productName}_`;
  const candidates = fs
    .readdirSync(nsisDir)
    .filter((name) => name.startsWith(setupPrefix) && name.endsWith("-setup.exe"))
    .map((name) => {
      const fullPath = path.join(nsisDir, name);
      return { name, fullPath, mtimeMs: fs.statSync(fullPath).mtimeMs };
    })
    .sort((a, b) => b.mtimeMs - a.mtimeMs);

  const targetPath = path.join(nsisDir, INSTALLER_FILENAME);

  if (candidates.length === 0) {
    if (fs.existsSync(targetPath)) {
      console.log(`[finalize-installer] Instalador pronto: ${targetPath}`);
      return targetPath;
    }
    throw new Error(`Nenhum instalador *-setup.exe encontrado em ${nsisDir}`);
  }

  const newest = candidates[0];
  if (fs.existsSync(targetPath)) {
    fs.rmSync(targetPath, { force: true });
  }
  fs.renameSync(newest.fullPath, targetPath);

  for (const extra of candidates.slice(1)) {
    fs.rmSync(extra.fullPath, { force: true });
  }

  const size = fs.statSync(targetPath).size;
  console.log(
    `[finalize-installer] ${newest.name} -> ${INSTALLER_FILENAME} (${size} bytes em ${targetPath})`,
  );
  return targetPath;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const debug = process.argv.includes("--debug") || process.argv.includes("-d");
  finalizeNsisInstaller({ debug });
}
