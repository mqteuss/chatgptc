use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::db::{Database, normalize_workspace_key};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const DIAGNOSIS_CACHE_TTL: Duration = Duration::from_secs(60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BuildCommandSet {
    pub build: Option<String>,
    pub test: Option<String>,
    pub lint: Option<String>,
    pub typecheck: Option<String>,
    pub install_deps: Option<String>,
    pub dev: Option<String>,
    pub pkg_manager: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SubprojectSummary {
    pub rel_path: String,
    pub stacks: Vec<String>,
    pub package_manager: Option<String>,
    pub manifests: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DetectedProject {
    pub workspace_path: String,
    pub stacks: Vec<String>,
    pub config_files: Vec<String>,
    pub package_manager: Option<String>,
    pub commands: BuildCommandSet,
    pub custom_overrides_applied: bool,
    pub available_npm_scripts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subprojects: Vec<SubprojectSummary>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub per_stack_commands: HashMap<String, BuildCommandSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monorepo_root: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolchainEntry {
    pub name: String,
    pub available: bool,
    pub executable: bool,
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_parity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnvironmentDiagnosis {
    pub generated_at: String,
    pub cached: bool,
    pub path_fingerprint: u64,
    pub toolchains: Vec<ToolchainEntry>,
}

struct CachedDiagnosis {
    report: EnvironmentDiagnosis,
    cached_at: Instant,
    path_fingerprint: u64,
}

static TOOLCHAIN_CACHE: OnceLock<RwLock<Option<CachedDiagnosis>>> = OnceLock::new();

pub fn invalidate_toolchain_cache() {
    if let Some(lock) = TOOLCHAIN_CACHE.get() {
        if let Ok(mut guard) = lock.write() {
            *guard = None;
        }
    }
}

#[cfg(windows)]
fn read_registry_env_path(hkey_root: windows_sys::Win32::System::Registry::HKEY, subkey: &str) -> Option<String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::System::Registry::{
        HKEY, KEY_READ, REG_EXPAND_SZ, REG_SZ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };

    let subkey_w: Vec<u16> = std::ffi::OsStr::new(subkey)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let value_w: Vec<u16> = std::ffi::OsStr::new("Path")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(hkey_root, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return None;
        }
        let mut reg_type: u32 = 0;
        let mut byte_len: u32 = 0;
        let rc = RegQueryValueExW(
            hkey,
            value_w.as_ptr(),
            std::ptr::null(),
            &mut reg_type,
            std::ptr::null_mut(),
            &mut byte_len,
        );
        if rc != 0 || byte_len == 0 {
            RegCloseKey(hkey);
            return None;
        }
        let mut buf: Vec<u16> = vec![0u16; (byte_len as usize).div_ceil(2) + 1];
        let mut actual_bytes = (buf.len() * 2) as u32;
        let rc2 = RegQueryValueExW(
            hkey,
            value_w.as_ptr(),
            std::ptr::null(),
            &mut reg_type,
            buf.as_mut_ptr().cast::<u8>(),
            &mut actual_bytes,
        );
        RegCloseKey(hkey);
        if rc2 != 0 || (reg_type != REG_SZ && reg_type != REG_EXPAND_SZ) {
            return None;
        }
        let u16_len = (actual_bytes as usize) / 2;
        let slice = &buf[..u16_len.min(buf.len())];
        let trimmed_end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        Some(OsString::from_wide(&slice[..trimmed_end]).to_string_lossy().to_string())
    }
}

fn expand_windows_env_vars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    let env_map: HashMap<String, String> = std::env::vars()
        .map(|(k, v)| (k.to_ascii_uppercase(), v))
        .collect();

    while i < chars.len() {
        if chars[i] == '%' {
            if let Some(end_rel) = chars[i + 1..].iter().position(|&c| c == '%') {
                if end_rel > 0 {
                    let var_name: String = chars[i + 1..i + 1 + end_rel].iter().collect();
                    if let Some(val) = env_map.get(&var_name.to_ascii_uppercase()) {
                        out.push_str(val);
                        i += end_rel + 2;
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

pub fn effective_windows_path() -> Vec<PathBuf> {
    let mut raw_segments: Vec<String> = Vec::new();
    if let Ok(proc_path) = std::env::var("PATH") {
        raw_segments.push(proc_path);
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        if let Some(machine_path) = read_registry_env_path(
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        ) {
            raw_segments.push(machine_path);
        }
        if let Some(user_path) = read_registry_env_path(HKEY_CURRENT_USER, "Environment") {
            raw_segments.push(user_path);
        }
        // Standard fallback user/system tool locations on Windows
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            raw_segments.push(format!(r"{local_app}\Python\bin"));
            raw_segments.push(format!(r"{local_app}\Programs\Python\Launcher"));
        }
        if let Ok(user_prof) = std::env::var("USERPROFILE") {
            raw_segments.push(format!(r"{user_prof}\.cargo\bin"));
            raw_segments.push(format!(r"{user_prof}\.local\bin"));
        }
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for seg in raw_segments {
        let expanded = expand_windows_env_vars(&seg);
        for dir in std::env::split_paths(&expanded) {
            let s = dir.to_string_lossy().trim().trim_end_matches(['\\', '/']).to_string();
            if s.is_empty() {
                continue;
            }
            let key = s.to_ascii_lowercase();
            if seen.insert(key) {
                dirs.push(PathBuf::from(s));
            }
        }
    }
    dirs
}

fn effective_pathext() -> Vec<String> {
    let raw = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
    let mut exts: Vec<String> = raw
        .split(';')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.starts_with('.'))
        .collect();
    for required in [".exe", ".cmd", ".bat", ".com"] {
        if !exts.iter().any(|e| e == required) {
            exts.push(required.to_string());
        }
    }
    exts
}

fn compute_path_fingerprint(dirs: &[PathBuf], exts: &[String]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for d in dirs {
        d.to_string_lossy().to_ascii_lowercase().hash(&mut h);
    }
    for e in exts {
        e.hash(&mut h);
    }
    h.finish()
}

pub fn resolve_executable_candidates(bin: &str) -> Vec<PathBuf> {
    let dirs = effective_windows_path();
    let exts = effective_pathext();
    let has_ext = Path::new(bin).extension().is_some();
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    // Order extensions so Windows native executables/scripts (.exe, .cmd, .bat) are tried
    // cleanly without stopping at extensionless POSIX shims (like `nodejs/npm`).
    let mut ordered_exts: Vec<String> = Vec::new();
    for pref in [".exe", ".cmd", ".bat", ".com"] {
        if exts.iter().any(|e| e == pref) {
            ordered_exts.push(pref.to_string());
        }
    }
    for e in &exts {
        if !ordered_exts.iter().any(|x| x == e) {
            ordered_exts.push(e.clone());
        }
    }

    for dir in &dirs {
        if !dir.is_dir() {
            continue;
        }
        if has_ext {
            let p = dir.join(bin);
            if p.is_file() {
                let k = p.to_string_lossy().to_ascii_lowercase();
                if seen.insert(k) {
                    out.push(p);
                }
            }
            continue;
        }
        for ext in &ordered_exts {
            let p = dir.join(format!("{bin}{ext}"));
            if p.is_file() {
                let k = p.to_string_lossy().to_ascii_lowercase();
                if seen.insert(k) {
                    out.push(p);
                }
            }
        }
    }
    out
}

fn is_windows_apps_alias(path: &Path) -> bool {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if !lower.contains(r"\microsoft\windowsapps\") {
        return false;
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
                meta.len() == 0 || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            }
            #[cfg(not(windows))]
            {
                meta.len() == 0
            }
        }
        Err(_) => true,
    }
}

fn is_stub_output(exit_code: Option<i32>, text: &str) -> bool {
    if exit_code == Some(9009) {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    lower.contains("microsoft store")
        || lower.contains("aliases de execu")
        || lower.contains("app execution alias")
        || lower.contains("executar sem argumentos para instalar")
        || lower.contains("run without arguments to install")
        || lower.contains("was not found; run without arguments")
}

fn classify_candidate_kind(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("cmd") => "cmd",
        Some("bat") => "bat",
        Some("com") => "com",
        Some("exe") => "exe",
        _ => "bin",
    }
}

fn compute_shell_parity(resolved: &Path) -> String {
    let proc_path_dirs: Vec<String> = std::env::var("PATH")
        .unwrap_or_default()
        .split(';')
        .map(|s| s.trim().trim_end_matches(['\\', '/']).to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let parent = resolved
        .parent()
        .map(|p| p.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase())
        .unwrap_or_default();
    if proc_path_dirs.iter().any(|d| d == &parent) {
        "cmd+pwsh".to_string()
    } else {
        "registry_path_only".to_string()
    }
}

fn run_candidate_with_timeout(
    candidate: &Path,
    args: &[&str],
    merged_path: &str,
    timeout: Duration,
) -> Option<(bool, Option<i32>, String)> {
    let kind = classify_candidate_kind(candidate);
    let mut cmd = if matches!(kind, "cmd" | "bat") {
        let mut inner = format!("\"{}\"", candidate.display());
        for a in args {
            inner.push(' ');
            if a.contains(' ') || a.contains('"') {
                inner.push('"');
                inner.push_str(&a.replace('"', ""));
                inner.push('"');
            } else {
                inner.push_str(a);
            }
        }
        let mut c = std::process::Command::new("cmd.exe");
        #[cfg(windows)]
        {
            c.raw_arg(format!("/d /s /c \"{inner}\""));
        }
        #[cfg(not(windows))]
        {
            c.args(["/d", "/s", "/c", &inner]);
        }
        c
    } else {
        let mut c = std::process::Command::new(candidate);
        c.args(args);
        c
    };

    if !merged_path.is_empty() {
        cmd.env("PATH", merged_path);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().ok()?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let out_handle = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        if let Some(mut s) = stdout_pipe {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        if let Some(mut s) = stderr_pipe {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => break None,
        }
    };

    let stdout_bytes = out_handle.join().unwrap_or_default();
    let stderr_bytes = err_handle.join().unwrap_or_default();
    let st = status?;
    let stdout_s = String::from_utf8_lossy(&stdout_bytes).to_string();
    let stderr_s = String::from_utf8_lossy(&stderr_bytes).to_string();
    let combined = if !stdout_s.trim().is_empty() {
        stdout_s
    } else {
        stderr_s
    };
    Some((st.success(), st.code(), combined))
}

fn extract_first_line(raw: &str) -> Option<String> {
    raw.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(120).collect::<String>())
}

fn probe_command_version(bin: &str, args: &[&str], merged_path: &str) -> ToolchainEntry {
    if bin == "python" {
        return probe_python_toolchain(merged_path);
    }
    let candidates = resolve_executable_candidates(bin);
    let mut saw_alias = false;
    let mut last_warning: Option<String> = None;

    for cand in &candidates {
        if is_windows_apps_alias(cand) {
            saw_alias = true;
        }
        if let Some((ok, code, output)) =
            run_candidate_with_timeout(cand, args, merged_path, PROBE_TIMEOUT)
        {
            if is_stub_output(code, &output) {
                saw_alias = true;
                last_warning = Some(format!(
                    "Stub/alias ignorado em {}",
                    cand.display()
                ));
                continue;
            }
            if ok {
                let first_line = extract_first_line(&output);
                let kind = classify_candidate_kind(cand).to_string();
                let parity = compute_shell_parity(cand);
                let warning = if saw_alias {
                    Some("Alias da Microsoft Store em WindowsApps ignorado em favor do binario real.".to_string())
                } else {
                    None
                };
                return ToolchainEntry {
                    name: bin.to_string(),
                    available: true,
                    executable: true,
                    version: first_line,
                    resolved_path: Some(cand.display().to_string()),
                    kind: Some(kind),
                    shell_parity: Some(parity),
                    warning,
                };
            } else {
                last_warning = Some(format!(
                    "Comando {} retornou codigo {:?}",
                    cand.display(),
                    code
                ));
            }
        } else {
            last_warning = Some(format!(
                "Falha ou timeout ao executar {} ({}s)",
                cand.display(),
                PROBE_TIMEOUT.as_secs()
            ));
        }
    }

    // Fallback direct process spawn if not resolved through PATH walk
    if candidates.is_empty() {
        if let Some((ok, code, output)) =
            run_candidate_with_timeout(Path::new(bin), args, merged_path, PROBE_TIMEOUT)
        {
            if ok && !is_stub_output(code, &output) {
                return ToolchainEntry {
                    name: bin.to_string(),
                    available: true,
                    executable: true,
                    version: extract_first_line(&output),
                    resolved_path: None,
                    kind: Some("direct".to_string()),
                    shell_parity: Some("cmd+pwsh".to_string()),
                    warning: None,
                };
            }
        }
    }

    ToolchainEntry {
        name: bin.to_string(),
        available: false,
        executable: false,
        version: None,
        resolved_path: None,
        kind: None,
        shell_parity: None,
        warning: last_warning,
    }
}

fn probe_python_toolchain(merged_path: &str) -> ToolchainEntry {
    let mut saw_windows_apps_stub = false;
    let probe_sets: &[(&str, &[&str])] = &[
        ("python", &["--version"]),
        ("python3", &["--version"]),
        ("py", &["-3", "--version"]),
        ("py", &["--version"]),
    ];

    for (exe_name, args) in probe_sets {
        let candidates = resolve_executable_candidates(exe_name);
        for cand in candidates {
            let is_alias = is_windows_apps_alias(&cand);
            if let Some((ok, code, output)) =
                run_candidate_with_timeout(&cand, args, merged_path, PROBE_TIMEOUT)
            {
                if is_stub_output(code, &output) {
                    saw_windows_apps_stub = true;
                    continue;
                }
                if ok {
                    if let Some(first) = extract_first_line(&output) {
                        if first.to_ascii_lowercase().starts_with("python ") {
                            let kind = if *exe_name == "py" {
                                "launcher".to_string()
                            } else {
                                classify_candidate_kind(&cand).to_string()
                            };
                            let parity = compute_shell_parity(&cand);
                            let warning = if saw_windows_apps_stub {
                                Some("Alias da Microsoft Store em WindowsApps precede a instalacao real do Python no PATH.".to_string())
                            } else {
                                None
                            };
                            return ToolchainEntry {
                                name: "python".to_string(),
                                available: true,
                                executable: true,
                                version: Some(first),
                                resolved_path: Some(cand.display().to_string()),
                                kind: Some(kind),
                                shell_parity: Some(parity),
                                warning,
                            };
                        }
                    }
                }
            } else if is_alias {
                saw_windows_apps_stub = true;
            }
        }
    }

    ToolchainEntry {
        name: "python".to_string(),
        available: false,
        executable: false,
        version: None,
        resolved_path: None,
        kind: None,
        shell_parity: None,
        warning: if saw_windows_apps_stub {
            Some("Apenas alias de execucao da Microsoft Store encontrado para Python.".to_string())
        } else {
            None
        },
    }
}

fn probe_known_binary(name: &str, path_opt: Option<PathBuf>, args: &[&str], merged_path: &str) -> ToolchainEntry {
    match path_opt {
        Some(p) => {
            let exec_res = run_candidate_with_timeout(&p, args, merged_path, PROBE_TIMEOUT);
            match exec_res {
                Some((ok, code, out)) if ok && !is_stub_output(code, &out) => ToolchainEntry {
                    name: name.to_string(),
                    available: true,
                    executable: true,
                    version: extract_first_line(&out).or_else(|| Some(p.display().to_string())),
                    resolved_path: Some(p.display().to_string()),
                    kind: Some(classify_candidate_kind(&p).to_string()),
                    shell_parity: Some(compute_shell_parity(&p)),
                    warning: None,
                },
                _ => {
                    // Edge headless/GUI binary on Windows may not print to stdout on --version;
                    // confirm binary exists and is executable if file size > 0.
                    let exists_nonempty = std::fs::metadata(&p).map(|m| m.len() > 0).unwrap_or(false);
                    ToolchainEntry {
                        name: name.to_string(),
                        available: exists_nonempty,
                        executable: exists_nonempty,
                        version: if exists_nonempty {
                            Some(p.display().to_string())
                        } else {
                            None
                        },
                        resolved_path: Some(p.display().to_string()),
                        kind: Some(classify_candidate_kind(&p).to_string()),
                        shell_parity: Some(compute_shell_parity(&p)),
                        warning: if exists_nonempty && name != "msedge" {
                            Some("Binario encontrado mas --version nao retornou exit 0.".to_string())
                        } else {
                            None
                        },
                    }
                }
            }
        }
        None => ToolchainEntry {
            name: name.to_string(),
            available: false,
            executable: false,
            version: None,
            resolved_path: None,
            kind: None,
            shell_parity: None,
            warning: None,
        },
    }
}

/// Runs parallel toolchain detection across common ecosystems with TTL & PATH-fingerprint caching.
pub async fn diagnose_environment(force_refresh: bool) -> EnvironmentDiagnosis {
    let dirs = effective_windows_path();
    let exts = effective_pathext();
    let path_fp = compute_path_fingerprint(&dirs, &exts);
    let merged_path = std::env::join_paths(&dirs)
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|_| std::env::var("PATH").unwrap_or_default());

    let lock = TOOLCHAIN_CACHE.get_or_init(|| RwLock::new(None));
    if !force_refresh {
        if let Ok(guard) = lock.read() {
            if let Some(existing) = guard.as_ref() {
                if existing.path_fingerprint == path_fp
                    && existing.cached_at.elapsed() < DIAGNOSIS_CACHE_TTL
                {
                    let mut copy = existing.report.clone();
                    copy.cached = true;
                    return copy;
                }
            }
        }
    }

    let probes: Vec<(&'static str, &'static [&'static str])> = vec![
        ("node", &["--version"]),
        ("npm", &["--version"]),
        ("npx", &["--version"]),
        ("pnpm", &["--version"]),
        ("yarn", &["--version"]),
        ("bun", &["--version"]),
        ("rustc", &["--version"]),
        ("cargo", &["--version"]),
        ("python", &["--version"]),
        ("py", &["--version"]),
        ("pip", &["--version"]),
        ("uv", &["--version"]),
        ("poetry", &["--version"]),
        ("git", &["--version"]),
        ("dotnet", &["--version"]),
        ("java", &["-version"]),
        ("mvn", &["--version"]),
        ("gradle", &["--version"]),
        ("go", &["version"]),
        ("cmake", &["--version"]),
        ("gcc", &["--version"]),
        ("clang", &["--version"]),
        ("powershell", &["-NoProfile", "-Command", "$PSVersionTable.PSVersion.ToString()"]),
        ("pwsh", &["--version"]),
    ];

    let mut handles = Vec::with_capacity(probes.len() + 2);
    for (bin, args) in probes {
        let mp = merged_path.clone();
        handles.push(tokio::task::spawn_blocking(move || {
            probe_command_version(bin, args, &mp)
        }));
    }
    let mp_edge = merged_path.clone();
    handles.push(tokio::task::spawn_blocking(move || {
        probe_known_binary(
            "msedge",
            crate::browser_tool::find_edge_executable(),
            &["--version"],
            &mp_edge,
        )
    }));
    let mp_cf = merged_path.clone();
    handles.push(tokio::task::spawn_blocking(move || {
        probe_known_binary(
            "cloudflared",
            crate::tunnel::find_cloudflared(),
            &["--version"],
            &mp_cf,
        )
    }));

    let mut toolchains = Vec::with_capacity(handles.len());
    for h in handles {
        if let Ok(entry) = h.await {
            toolchains.push(entry);
        }
    }

    let report = EnvironmentDiagnosis {
        generated_at: Utc::now().to_rfc3339(),
        cached: false,
        path_fingerprint: path_fp,
        toolchains,
    };
    if let Ok(mut guard) = lock.write() {
        *guard = Some(CachedDiagnosis {
            report: report.clone(),
            cached_at: Instant::now(),
            path_fingerprint: path_fp,
        });
    }
    report
}

pub fn load_workspace_build_config(
    db: &Database,
    workspace_path: &str,
) -> anyhow::Result<Option<BuildCommandSet>> {
    let key = normalize_workspace_key(workspace_path);
    db.with_conn(|conn| {
        let raw: Option<String> = conn
            .query_row(
                "SELECT config_json FROM workspace_build_config WHERE workspace_key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        match raw {
            Some(json_str) => Ok(serde_json::from_str::<BuildCommandSet>(&json_str).ok()),
            None => Ok(None),
        }
    })
}

pub fn save_workspace_build_config(
    db: &Database,
    workspace_path: &str,
    cfg: &BuildCommandSet,
) -> anyhow::Result<()> {
    let key = normalize_workspace_key(workspace_path);
    let json_str = serde_json::to_string(cfg)?;
    let now = Utc::now().to_rfc3339();
    db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO workspace_build_config (workspace_key, config_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(workspace_key) DO UPDATE SET config_json = excluded.config_json, updated_at = excluded.updated_at",
            params![key, json_str, now],
        )?;
        Ok(())
    })
}

fn parse_package_manager_field(pkg_json: &serde_json::Value) -> Option<&'static str> {
    let raw = pkg_json.get("packageManager")?.as_str()?.trim().to_ascii_lowercase();
    if raw.starts_with("pnpm@") || raw == "pnpm" {
        Some("pnpm")
    } else if raw.starts_with("yarn@") || raw == "yarn" {
        Some("yarn")
    } else if raw.starts_with("bun@") || raw == "bun" {
        Some("bun")
    } else if raw.starts_with("npm@") || raw == "npm" {
        Some("npm")
    } else {
        None
    }
}

fn detect_lockfile_pm_in_dir(dir: &Path) -> Option<&'static str> {
    if dir.join("pnpm-lock.yaml").is_file() {
        Some("pnpm")
    } else if dir.join("yarn.lock").is_file() {
        Some("yarn")
    } else if dir.join("bun.lockb").is_file() || dir.join("bun.lock").is_file() {
        Some("bun")
    } else if dir.join("package-lock.json").is_file() {
        Some("npm")
    } else {
        None
    }
}

fn detect_node_pm_with_ancestors(root: &Path, pkg_json: Option<&serde_json::Value>) -> (&'static str, Option<String>) {
    if let Some(val) = pkg_json {
        if let Some(pm) = parse_package_manager_field(val) {
            return (pm, None);
        }
    }
    if let Some(pm) = detect_lockfile_pm_in_dir(root) {
        return (pm, None);
    }
    let mut cur = root.parent();
    for _ in 0..4 {
        let Some(dir) = cur else { break };
        if let Some(pm) = detect_lockfile_pm_in_dir(dir) {
            return (pm, Some(dir.to_string_lossy().to_string()));
        }
        if dir.join("pnpm-workspace.yaml").is_file() || dir.join(".git").exists() {
            break;
        }
        cur = dir.parent();
    }
    ("npm", None)
}

fn pm_run_script(pm: &str, script: &str) -> String {
    match pm {
        "pnpm" => format!("pnpm run {script}"),
        "yarn" => format!("yarn {script}"),
        "bun" => format!("bun run {script}"),
        _ => format!("npm run {script}"),
    }
}

fn pm_exec_tsc(pm: &str) -> String {
    match pm {
        "pnpm" => "pnpm exec tsc --noEmit".to_string(),
        "yarn" => "yarn tsc --noEmit".to_string(),
        "bun" => "bunx tsc --noEmit".to_string(),
        _ => "npx tsc --noEmit".to_string(),
    }
}

fn pm_install_deps(pm: &str) -> String {
    match pm {
        "pnpm" => "pnpm install".to_string(),
        "yarn" => "yarn install".to_string(),
        "bun" => "bun install".to_string(),
        _ => "npm install".to_string(),
    }
}

fn script_looks_like_syntax_or_typecheck_only(script_body: &str) -> bool {
    let lower = script_body.trim().to_ascii_lowercase();
    if lower.is_empty() || lower.contains("&&") || lower.contains(";") {
        return false;
    }
    lower.contains("tsc --noemit")
        || lower.contains("eslint ")
        || lower == "eslint"
        || lower.contains("py_compile")
}

fn has_toml_section(text: &str, section_prefix: &str) -> bool {
    let target_bracket = format!("[{section_prefix}");
    let target_dot = format!("{section_prefix}.");
    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with(&target_bracket) || line.starts_with(&target_dot) {
            return true;
        }
    }
    false
}

fn detect_python_interpreter(root: &Path) -> &'static str {
    if root.join(".venv").join("Scripts").join("python.exe").is_file() {
        r".venv\Scripts\python.exe"
    } else if root.join("venv").join("Scripts").join("python.exe").is_file() {
        r"venv\Scripts\python.exe"
    } else if root.join(".venv").join("bin").join("python").is_file() {
        ".venv/bin/python"
    } else {
        "python"
    }
}

fn discover_subprojects(root: &Path) -> Vec<SubprojectSummary> {
    let mut out = Vec::new();
    let skip_dirs = [
        ".git",
        "node_modules",
        "target",
        ".gpt-code-target",
        "dist",
        "build",
        ".next",
        ".venv",
        "venv",
        "__pycache__",
        ".cache",
        "vendor",
        "out",
    ];

    let mut queue: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = queue.pop() {
        if depth > 2 || out.len() >= 24 {
            continue;
        }
        if depth > 0 {
            let mut manifests = Vec::new();
            let mut stacks = Vec::new();
            let mut pm: Option<String> = None;

            if dir.join("package.json").is_file() {
                manifests.push("package.json".to_string());
                stacks.push("Node.js".to_string());
                let parsed = std::fs::read_to_string(dir.join("package.json"))
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
                let (detected_pm, _) = detect_node_pm_with_ancestors(&dir, parsed.as_ref());
                pm = Some(detected_pm.to_string());
            }
            if dir.join("Cargo.toml").is_file() {
                manifests.push("Cargo.toml".to_string());
                stacks.push("Rust".to_string());
                if pm.is_none() {
                    pm = Some("cargo".to_string());
                }
            }
            if dir.join("pyproject.toml").is_file() || dir.join("requirements.txt").is_file() {
                if dir.join("pyproject.toml").is_file() {
                    manifests.push("pyproject.toml".to_string());
                }
                if dir.join("requirements.txt").is_file() {
                    manifests.push("requirements.txt".to_string());
                }
                stacks.push("Python".to_string());
                if pm.is_none() {
                    pm = Some(if dir.join("uv.lock").is_file() {
                        "uv".to_string()
                    } else if dir.join("poetry.lock").is_file() {
                        "poetry".to_string()
                    } else {
                        "pip".to_string()
                    });
                }
            }
            if dir.join("go.mod").is_file() {
                manifests.push("go.mod".to_string());
                stacks.push("Go".to_string());
                if pm.is_none() {
                    pm = Some("go".to_string());
                }
            }
            if dir.join("pom.xml").is_file() {
                manifests.push("pom.xml".to_string());
                stacks.push("Java (Maven)".to_string());
                if pm.is_none() {
                    pm = Some("mvn".to_string());
                }
            }
            if dir.join("build.gradle").is_file() || dir.join("build.gradle.kts").is_file() {
                manifests.push(if dir.join("build.gradle.kts").is_file() {
                    "build.gradle.kts".to_string()
                } else {
                    "build.gradle".to_string()
                });
                stacks.push("Java (Gradle)".to_string());
                if pm.is_none() {
                    pm = Some("gradle".to_string());
                }
            }
            if dir.join("CMakeLists.txt").is_file() {
                manifests.push("CMakeLists.txt".to_string());
                stacks.push("C/C++".to_string());
            }

            if !manifests.is_empty() {
                let rel = dir
                    .strip_prefix(root)
                    .unwrap_or(&dir)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push(SubprojectSummary {
                    rel_path: rel,
                    stacks,
                    package_manager: pm,
                    manifests,
                });
            }
        }

        if depth < 2 {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                let mut children: Vec<PathBuf> = entries
                    .flatten()
                    .filter(|e| e.file_type().map(|ft| ft.is_dir()).unwrap_or(false))
                    .map(|e| e.path())
                    .filter(|p| {
                        let name = p
                            .file_name()
                            .map(|n| n.to_string_lossy().to_ascii_lowercase())
                            .unwrap_or_default();
                        !skip_dirs.iter().any(|s| *s == name) && !name.starts_with('.')
                    })
                    .collect();
                children.sort();
                for child in children.into_iter().rev() {
                    queue.push((child, depth + 1));
                }
            }
        }
    }
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    out
}

fn merge_command_set(dst: &mut BuildCommandSet, src: &BuildCommandSet) {
    if dst.build.is_none() {
        dst.build = src.build.clone();
    }
    if dst.test.is_none() {
        dst.test = src.test.clone();
    }
    if dst.lint.is_none() {
        dst.lint = src.lint.clone();
    }
    if dst.typecheck.is_none() {
        dst.typecheck = src.typecheck.clone();
    }
    if dst.install_deps.is_none() {
        dst.install_deps = src.install_deps.clone();
    }
    if dst.dev.is_none() {
        dst.dev = src.dev.clone();
    }
    if dst.pkg_manager.is_none() {
        dst.pkg_manager = src.pkg_manager.clone();
    }
}

/// Detects project stacks and concrete verified commands from actual configuration files on disk.
/// Never invents scripts that do not exist in package.json or project manifests.
pub fn detect_project(root: &Path, db: Option<&Database>) -> DetectedProject {
    let ws_str = root.to_string_lossy().to_string();
    let mut stacks: Vec<String> = Vec::new();
    let mut config_files: Vec<String> = Vec::new();
    let mut cmds = BuildCommandSet::default();
    let mut available_npm_scripts: Vec<String> = Vec::new();
    let mut package_manager: Option<String> = None;
    let mut warnings: Vec<String> = Vec::new();
    let mut per_stack_commands: HashMap<String, BuildCommandSet> = HashMap::new();
    let mut monorepo_root: Option<String> = None;

    // 1. JavaScript / TypeScript / React / Vite / Next.js / Node.js
    let pkg_json_path = root.join("package.json");
    if pkg_json_path.is_file() {
        config_files.push("package.json".to_string());
        let parsed_pkg = std::fs::read_to_string(&pkg_json_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());
        let (pm, inherited_root) = detect_node_pm_with_ancestors(root, parsed_pkg.as_ref());
        if inherited_root.is_some() {
            monorepo_root = inherited_root;
        }
        if root.join("pnpm-workspace.yaml").is_file() {
            config_files.push("pnpm-workspace.yaml".to_string());
            monorepo_root.get_or_insert_with(|| ws_str.clone());
        }
        package_manager = Some(pm.to_string());

        let mut node_cmds = BuildCommandSet {
            pkg_manager: Some(pm.to_string()),
            install_deps: Some(pm_install_deps(pm)),
            ..Default::default()
        };

        if let Some(val) = parsed_pkg.as_ref() {
            if val.get("workspaces").is_some() {
                monorepo_root.get_or_insert_with(|| ws_str.clone());
            }
            let mut deps: HashMap<String, String> = HashMap::new();
            for section in ["dependencies", "devDependencies"] {
                if let Some(obj) = val.get(section).and_then(|v| v.as_object()) {
                    for (k, v) in obj {
                        deps.insert(k.clone(), v.as_str().unwrap_or_default().to_string());
                    }
                }
            }
            if deps.contains_key("next") {
                stacks.push("Next.js".to_string());
            }
            if deps.contains_key("vite") {
                stacks.push("Vite".to_string());
            }
            if deps.contains_key("react") {
                stacks.push("React".to_string());
            }
            if deps.contains_key("typescript") || root.join("tsconfig.json").is_file() {
                stacks.push("TypeScript".to_string());
                if root.join("tsconfig.json").is_file() {
                    config_files.push("tsconfig.json".to_string());
                }
            } else {
                stacks.push("JavaScript/Node.js".to_string());
            }

            if let Some(scripts) = val.get("scripts").and_then(|v| v.as_object()) {
                let mut keys: Vec<String> = scripts.keys().cloned().collect();
                keys.sort();
                available_npm_scripts = keys;
                if let Some(build_body) = scripts.get("build").and_then(|v| v.as_str()) {
                    node_cmds.build = Some(pm_run_script(pm, "build"));
                    if script_looks_like_syntax_or_typecheck_only(build_body) {
                        warnings.push(format!(
                            "scripts.build ('{build_body}') executa apenas verificacao de tipos/sintaxe sem empacotamento completo."
                        ));
                    }
                }
                if scripts.contains_key("test") {
                    node_cmds.test = Some(pm_run_script(pm, "test"));
                }
                if scripts.contains_key("lint") {
                    node_cmds.lint = Some(pm_run_script(pm, "lint"));
                }
                if scripts.contains_key("typecheck") {
                    node_cmds.typecheck = Some(pm_run_script(pm, "typecheck"));
                } else if scripts.contains_key("type-check") {
                    node_cmds.typecheck = Some(pm_run_script(pm, "type-check"));
                } else if root.join("tsconfig.json").is_file() {
                    node_cmds.typecheck = Some(pm_exec_tsc(pm));
                }
                if scripts.contains_key("dev") {
                    node_cmds.dev = Some(pm_run_script(pm, "dev"));
                } else if scripts.contains_key("start") {
                    node_cmds.dev = Some(pm_run_script(pm, "start"));
                    warnings.push("Script 'dev' ausente; 'start' mapeado como fallback para dev server.".to_string());
                }
            } else if root.join("tsconfig.json").is_file() {
                node_cmds.typecheck = Some(pm_exec_tsc(pm));
            }
        }
        merge_command_set(&mut cmds, &node_cmds);
        per_stack_commands.insert("node".to_string(), node_cmds);
    }

    // 2. Rust (root Cargo.toml or Tauri src-tauri/Cargo.toml)
    let root_cargo = root.join("Cargo.toml");
    let tauri_cargo = root.join("src-tauri").join("Cargo.toml");
    if root_cargo.is_file() || tauri_cargo.is_file() {
        stacks.push("Rust".to_string());
        let (manifest_flag, cargo_text) = if root_cargo.is_file() {
            config_files.push("Cargo.toml".to_string());
            (
                String::new(),
                std::fs::read_to_string(&root_cargo).unwrap_or_default(),
            )
        } else {
            config_files.push("src-tauri/Cargo.toml".to_string());
            (
                " --manifest-path src-tauri/Cargo.toml".to_string(),
                std::fs::read_to_string(&tauri_cargo).unwrap_or_default(),
            )
        };
        if has_toml_section(&cargo_text, "workspace") {
            monorepo_root.get_or_insert_with(|| ws_str.clone());
        }
        if package_manager.is_none() {
            package_manager = Some("cargo".to_string());
        }
        let rust_cmds = BuildCommandSet {
            build: Some(format!("cargo build{manifest_flag}")),
            test: Some(format!("cargo test{manifest_flag}")),
            lint: Some(format!("cargo clippy{manifest_flag} --all-targets")),
            typecheck: Some(format!("cargo check{manifest_flag}")),
            install_deps: Some(format!("cargo fetch{manifest_flag}")),
            dev: None,
            pkg_manager: Some("cargo".to_string()),
        };
        merge_command_set(&mut cmds, &rust_cmds);
        per_stack_commands.insert("rust".to_string(), rust_cmds);
    }

    // 3. Python
    let has_pyproject = root.join("pyproject.toml").is_file();
    let has_reqs = root.join("requirements.txt").is_file();
    let has_setup = root.join("setup.py").is_file();
    let has_pipfile = root.join("Pipfile").is_file();
    if has_pyproject || has_reqs || has_setup || has_pipfile {
        stacks.push("Python".to_string());
        if has_pyproject {
            config_files.push("pyproject.toml".to_string());
        }
        if has_reqs {
            config_files.push("requirements.txt".to_string());
        }
        if has_setup {
            config_files.push("setup.py".to_string());
        }
        if has_pipfile {
            config_files.push("Pipfile".to_string());
        }

        let py_bin = detect_python_interpreter(root);
        let py_pm = if root.join("uv.lock").is_file() {
            config_files.push("uv.lock".to_string());
            "uv"
        } else if root.join("poetry.lock").is_file() {
            config_files.push("poetry.lock".to_string());
            "poetry"
        } else if root.join("pdm.lock").is_file() {
            config_files.push("pdm.lock".to_string());
            "pdm"
        } else if has_pipfile {
            "pipenv"
        } else {
            "pip"
        };

        if package_manager.is_none() {
            package_manager = Some(py_pm.to_string());
        }

        let pyproject_text = if has_pyproject {
            std::fs::read_to_string(root.join("pyproject.toml")).unwrap_or_default()
        } else {
            String::new()
        };

        let mut py_cmds = BuildCommandSet {
            pkg_manager: Some(py_pm.to_string()),
            ..Default::default()
        };

        // Install deps
        py_cmds.install_deps = match py_pm {
            "uv" => Some("uv sync".to_string()),
            "poetry" => Some("poetry install".to_string()),
            "pdm" => Some("pdm install".to_string()),
            "pipenv" => Some("pipenv install".to_string()),
            _ if has_reqs => Some(format!("{py_bin} -m pip install -r requirements.txt")),
            _ if has_pyproject || has_setup => Some(format!("{py_bin} -m pip install -e .")),
            _ => None,
        };

        // Build ONLY if [build-system] exists (never py_compile!)
        if has_toml_section(&pyproject_text, "build-system") {
            py_cmds.build = match py_pm {
                "uv" => Some("uv build".to_string()),
                "poetry" => Some("poetry build".to_string()),
                "pdm" => Some("pdm build".to_string()),
                _ => Some(format!("{py_bin} -m build")),
            };
        }

        let run_prefix = match py_pm {
            "uv" => "uv run ",
            "poetry" => "poetry run ",
            "pdm" => "pdm run ",
            "pipenv" => "pipenv run ",
            _ => "",
        };

        if root.join("pytest.ini").is_file()
            || root.join("tests").is_dir()
            || has_toml_section(&pyproject_text, "tool.pytest")
        {
            py_cmds.test = Some(if run_prefix.is_empty() {
                format!("{py_bin} -m pytest")
            } else {
                format!("{run_prefix}pytest")
            });
        }
        if root.join("ruff.toml").is_file()
            || root.join(".ruff.toml").is_file()
            || has_toml_section(&pyproject_text, "tool.ruff")
        {
            py_cmds.lint = Some(format!("{run_prefix}ruff check ."));
        }
        if root.join("mypy.ini").is_file()
            || has_toml_section(&pyproject_text, "tool.mypy")
        {
            py_cmds.typecheck = Some(if run_prefix.is_empty() {
                format!("{py_bin} -m mypy .")
            } else {
                format!("{run_prefix}mypy .")
            });
        } else if root.join("pyrightconfig.json").is_file()
            || has_toml_section(&pyproject_text, "tool.pyright")
        {
            py_cmds.typecheck = Some(format!("{run_prefix}pyright"));
        }

        merge_command_set(&mut cmds, &py_cmds);
        per_stack_commands.insert("python".to_string(), py_cmds);
    }

    // 4. Go
    if root.join("go.mod").is_file() || root.join("go.work").is_file() {
        stacks.push("Go".to_string());
        if root.join("go.mod").is_file() {
            config_files.push("go.mod".to_string());
        }
        if root.join("go.work").is_file() {
            config_files.push("go.work".to_string());
            monorepo_root.get_or_insert_with(|| ws_str.clone());
        }
        if package_manager.is_none() {
            package_manager = Some("go".to_string());
        }
        let go_cmds = BuildCommandSet {
            build: Some("go build ./...".to_string()),
            test: Some("go test ./...".to_string()),
            lint: Some("go vet ./...".to_string()),
            typecheck: None,
            install_deps: Some("go mod download".to_string()),
            dev: None,
            pkg_manager: Some("go".to_string()),
        };
        merge_command_set(&mut cmds, &go_cmds);
        per_stack_commands.insert("go".to_string(), go_cmds);
    }

    // 5. C / C++ (CMake, Meson, Make, MSBuild)
    if root.join("CMakeLists.txt").is_file() {
        stacks.push("C/C++ (CMake)".to_string());
        config_files.push("CMakeLists.txt".to_string());
        if root.join("CMakePresets.json").is_file() {
            config_files.push("CMakePresets.json".to_string());
        }
        let cpp_cmds = BuildCommandSet {
            build: Some("cmake -B build && cmake --build build".to_string()),
            test: Some("ctest --test-dir build --output-on-failure".to_string()),
            ..Default::default()
        };
        merge_command_set(&mut cmds, &cpp_cmds);
        per_stack_commands.insert("cpp".to_string(), cpp_cmds);
    } else if root.join("meson.build").is_file() {
        stacks.push("C/C++ (Meson)".to_string());
        config_files.push("meson.build".to_string());
        let cpp_cmds = BuildCommandSet {
            build: Some("meson setup build --reconfigure && meson compile -C build".to_string()),
            test: Some("meson test -C build".to_string()),
            ..Default::default()
        };
        merge_command_set(&mut cmds, &cpp_cmds);
        per_stack_commands.insert("cpp".to_string(), cpp_cmds);
    } else if root.join("Makefile").is_file() && stacks.is_empty() {
        stacks.push("C/C++ (Make)".to_string());
        config_files.push("Makefile".to_string());
        let cpp_cmds = BuildCommandSet {
            build: Some("make".to_string()),
            test: Some("make test".to_string()),
            ..Default::default()
        };
        merge_command_set(&mut cmds, &cpp_cmds);
        per_stack_commands.insert("cpp".to_string(), cpp_cmds);
    }

    // 6. .NET
    let dotnet_files: Vec<String> = std::fs::read_dir(root)
        .ok()
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    let lower = name.to_ascii_lowercase();
                    if lower.ends_with(".csproj")
                        || lower.ends_with(".fsproj")
                        || lower.ends_with(".vbproj")
                        || lower.ends_with(".sln")
                        || lower.ends_with(".slnx")
                    {
                        Some(name)
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    if !dotnet_files.is_empty() {
        stacks.push(".NET".to_string());
        for f in dotnet_files {
            config_files.push(f);
        }
        if package_manager.is_none() {
            package_manager = Some("dotnet".to_string());
        }
        let dotnet_cmds = BuildCommandSet {
            build: Some("dotnet build".to_string()),
            test: Some("dotnet test".to_string()),
            lint: Some("dotnet format --verify-no-changes".to_string()),
            typecheck: None,
            install_deps: Some("dotnet restore".to_string()),
            dev: None,
            pkg_manager: Some("dotnet".to_string()),
        };
        merge_command_set(&mut cmds, &dotnet_cmds);
        per_stack_commands.insert("dotnet".to_string(), dotnet_cmds);
    }

    // 7. Java (Maven / Gradle - checked independently)
    if root.join("pom.xml").is_file() {
        stacks.push("Java (Maven)".to_string());
        config_files.push("pom.xml".to_string());
        let mvn_cmd = if root.join("mvnw.cmd").is_file() {
            "mvnw.cmd"
        } else {
            "mvn"
        };
        if package_manager.is_none() {
            package_manager = Some("mvn".to_string());
        }
        let java_cmds = BuildCommandSet {
            build: Some(format!("{mvn_cmd} package -DskipTests")),
            typecheck: Some(format!("{mvn_cmd} test-compile")),
            test: Some(format!("{mvn_cmd} test")),
            install_deps: Some(format!("{mvn_cmd} dependency:resolve")),
            pkg_manager: Some("mvn".to_string()),
            ..Default::default()
        };
        merge_command_set(&mut cmds, &java_cmds);
        per_stack_commands.insert("java".to_string(), java_cmds);
    }
    if root.join("build.gradle").is_file() || root.join("build.gradle.kts").is_file() {
        stacks.push("Java (Gradle)".to_string());
        config_files.push(if root.join("build.gradle.kts").is_file() {
            "build.gradle.kts".to_string()
        } else {
            "build.gradle".to_string()
        });
        let gradle_cmd = if root.join("gradlew.bat").is_file() {
            "gradlew.bat"
        } else {
            "gradle"
        };
        if package_manager.is_none() {
            package_manager = Some("gradle".to_string());
        }
        let gradle_cmds = BuildCommandSet {
            build: Some(format!("{gradle_cmd} assemble")),
            typecheck: Some(format!("{gradle_cmd} compileJava")),
            lint: Some(format!("{gradle_cmd} check -x test")),
            test: Some(format!("{gradle_cmd} test")),
            pkg_manager: Some("gradle".to_string()),
            ..Default::default()
        };
        merge_command_set(&mut cmds, &gradle_cmds);
        per_stack_commands
            .entry("java".to_string())
            .or_insert(gradle_cmds);
    }

    let subprojects = discover_subprojects(root);

    // Apply per-workspace/subproject custom overrides from SQLite if present
    let mut custom_overrides_applied = false;
    if let Some(db) = db {
        if let Ok(Some(ov)) = load_workspace_build_config(db, &ws_str) {
            custom_overrides_applied = true;
            if ov.build.is_some() { cmds.build = ov.build; }
            if ov.test.is_some() { cmds.test = ov.test; }
            if ov.lint.is_some() { cmds.lint = ov.lint; }
            if ov.typecheck.is_some() { cmds.typecheck = ov.typecheck; }
            if ov.install_deps.is_some() { cmds.install_deps = ov.install_deps; }
            if ov.dev.is_some() { cmds.dev = ov.dev; }
            if ov.pkg_manager.is_some() {
                package_manager = ov.pkg_manager.clone();
                cmds.pkg_manager = ov.pkg_manager;
            }
        }
    }

    DetectedProject {
        workspace_path: ws_str,
        stacks,
        config_files,
        package_manager,
        commands: cmds,
        custom_overrides_applied,
        available_npm_scripts,
        warnings,
        subprojects,
        per_stack_commands,
        monorepo_root,
    }
}

fn validate_packages_for_pm(packages: &[String], allow_version_comparators: bool) -> anyhow::Result<Vec<String>> {
    if packages.is_empty() {
        return Err(anyhow::anyhow!("Informe ao menos um pacote para instalar."));
    }
    if packages.len() > 25 {
        return Err(anyhow::anyhow!("Limite maximo de 25 pacotes por operacao."));
    }
    let mut clean = Vec::with_capacity(packages.len());
    for raw in packages {
        let p = raw.trim();
        if p.is_empty() || p.len() > 140 {
            return Err(anyhow::anyhow!("Nome de pacote invalido: '{raw}'"));
        }
        if p.starts_with('-') {
            return Err(anyhow::anyhow!(
                "Flags nao sao permitidas como nome de pacote: '{p}'"
            ));
        }
        let valid = p.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '@' | '/' | '.' | '_' | '-' | ':' | '^' | '~' | '=')
                || (allow_version_comparators && matches!(c, '<' | '>'))
        });
        if !valid {
            return Err(anyhow::anyhow!(
                "Caractere nao permitido no nome de pacote: '{p}'"
            ));
        }
        // Reject bare '>' or '<' unless immediately adjacent to a Python version specifier (`>=`, `<=`, `~=`, `!=` or package>=1.0)
        if !allow_version_comparators && (p.contains('<') || p.contains('>')) {
            return Err(anyhow::anyhow!(
                "Operador '<' ou '>' nao permitido neste gerenciador de pacotes: '{p}'"
            ));
        }
        if allow_version_comparators && (p.starts_with('>') || p.starts_with('<')) {
            return Err(anyhow::anyhow!(
                "Especificador de pacote invalido (inicia com redirecionamento): '{p}'"
            ));
        }
        clean.push(p.to_string());
    }
    Ok(clean)
}

/// Validates package specifiers to prevent shell injection before constructing install commands.
pub fn validate_package_names(packages: &[String]) -> anyhow::Result<Vec<String>> {
    validate_packages_for_pm(packages, false)
}

fn quote_pkg_for_cmd(pkg: &str) -> String {
    if pkg.chars().any(|c| matches!(c, '^' | '<' | '>' | '&' | '|' | '~' | '=' | ' ')) {
        format!("\"{pkg}\"")
    } else {
        pkg.to_string()
    }
}

pub fn build_install_packages_command(
    detected: &DetectedProject,
    packages: &[String],
    dev: bool,
) -> anyhow::Result<String> {
    let pm = detected
        .package_manager
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("Nenhum gerenciador de pacotes detectado neste workspace."))?;
    let allow_cmp = matches!(pm, "pip" | "uv" | "poetry" | "pdm" | "pipenv");
    let safe_pkgs = validate_packages_for_pm(packages, allow_cmp)?;
    let quoted: Vec<String> = safe_pkgs.iter().map(|p| quote_pkg_for_cmd(p)).collect();
    let joined = quoted.join(" ");

    match pm {
        "npm" => Ok(format!("npm install {}{joined}", if dev { "-D " } else { "" })),
        "pnpm" => Ok(format!("pnpm add {}{joined}", if dev { "-D " } else { "" })),
        "yarn" => Ok(format!("yarn add {}{joined}", if dev { "-D " } else { "" })),
        "bun" => Ok(format!("bun add {}{joined}", if dev { "-d " } else { "" })),
        "cargo" => Ok(format!("cargo add {}{joined}", if dev { "--dev " } else { "" })),
        "uv" => Ok(format!("uv add {}{joined}", if dev { "--dev " } else { "" })),
        "poetry" => Ok(format!("poetry add {}{joined}", if dev { "--group dev " } else { "" })),
        "pdm" => Ok(format!("pdm add {}{joined}", if dev { "-dG dev " } else { "" })),
        "pipenv" => Ok(format!("pipenv install {}{joined}", if dev { "--dev " } else { "" })),
        "pip" => Ok(format!("python -m pip install {joined}")),
        "go" => Ok(format!("go get {joined}")),
        "dotnet" => {
            if safe_pkgs.len() != 1 {
                return Err(anyhow::anyhow!(
                    "dotnet add package aceita apenas um pacote por vez."
                ));
            }
            Ok(format!("dotnet add package {}", quoted[0]))
        }
        other => Err(anyhow::anyhow!(
            "Instalacao individual de pacotes nao suportada para '{other}'."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static BSEQ: AtomicU64 = AtomicU64::new(1);
    struct TempGuard(PathBuf);
    impl TempGuard {
        fn new() -> Self {
            let n = BSEQ.fetch_add(1, Ordering::Relaxed);
            let d = std::env::temp_dir().join(format!("gptc_build_test_{}_{n}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            Self(d)
        }
    }
    impl Drop for TempGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn detects_real_react_vite_scripts_without_guessing_missing_ones() {
        let g = TempGuard::new();
        std::fs::write(
            g.0.join("package.json"),
            r#"{"dependencies":{"react":"^19.0.0"},"devDependencies":{"vite":"^6.0.0","typescript":"^5.7.0"},"scripts":{"dev":"vite","build":"vite build"}}"#,
        )
        .unwrap();
        std::fs::write(g.0.join("tsconfig.json"), "{}").unwrap();
        std::fs::write(g.0.join("pnpm-lock.yaml"), "lockfileVersion: 9").unwrap();

        let det = detect_project(&g.0, None);
        assert!(det.stacks.contains(&"React".to_string()));
        assert!(det.stacks.contains(&"Vite".to_string()));
        assert!(det.stacks.contains(&"TypeScript".to_string()));
        assert_eq!(det.package_manager.as_deref(), Some("pnpm"));
        assert_eq!(det.commands.build.as_deref(), Some("pnpm run build"));
        assert_eq!(det.commands.dev.as_deref(), Some("pnpm run dev"));
        assert_eq!(det.commands.typecheck.as_deref(), Some("pnpm exec tsc --noEmit"));
        assert!(det.commands.test.is_none());
        assert!(det.commands.lint.is_none());
    }

    #[test]
    fn detects_nested_tauri_rust_and_persists_custom_overrides() {
        let g = TempGuard::new();
        std::fs::create_dir_all(g.0.join("src-tauri")).unwrap();
        std::fs::write(g.0.join("src-tauri/Cargo.toml"), "[package]\nname=\"x\"").unwrap();
        let db = Database::open(&g.0.join("b.db")).unwrap();

        let det = detect_project(&g.0, Some(&db));
        assert!(det.stacks.contains(&"Rust".to_string()));
        assert_eq!(
            det.commands.test.as_deref(),
            Some("cargo test --manifest-path src-tauri/Cargo.toml")
        );

        save_workspace_build_config(
            &db,
            &g.0.to_string_lossy(),
            &BuildCommandSet {
                test: Some("cargo test -- --nocapture".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        let det2 = detect_project(&g.0, Some(&db));
        assert!(det2.custom_overrides_applied);
        assert_eq!(det2.commands.test.as_deref(), Some("cargo test -- --nocapture"));
    }

    #[test]
    fn rejects_shell_injection_and_quotes_cmd_metachars_in_package_names() {
        assert!(validate_package_names(&["lodash".into(), "@types/node".into()]).is_ok());
        assert!(validate_package_names(&["lodash; calc.exe".into()]).is_err());
        assert!(validate_package_names(&["foo && whoami".into()]).is_err());
        assert!(validate_package_names(&["--global".into()]).is_err());
        assert!(validate_package_names(&["foo>evil.txt".into()]).is_err());
        assert!(validate_package_names(&["foo<in.txt".into()]).is_err());

        let node_det = DetectedProject {
            workspace_path: "C:/proj".into(),
            stacks: vec!["Node.js".into()],
            config_files: vec![],
            package_manager: Some("npm".into()),
            commands: BuildCommandSet::default(),
            custom_overrides_applied: false,
            available_npm_scripts: vec![],
            warnings: vec![],
            subprojects: vec![],
            per_stack_commands: HashMap::new(),
            monorepo_root: None,
        };
        let cmd = build_install_packages_command(&node_det, &["react@^19.0.0".into()], false).unwrap();
        assert_eq!(cmd, "npm install \"react@^19.0.0\"");
        assert!(build_install_packages_command(&node_det, &["foo>evil.txt".into()], false).is_err());

        let py_det = DetectedProject {
            package_manager: Some("pip".into()),
            ..node_det
        };
        let py_cmd = build_install_packages_command(&py_det, &["requests>=2.31".into()], false).unwrap();
        assert_eq!(py_cmd, "python -m pip install \"requests>=2.31\"");
    }

    #[test]
    fn detects_all_ecosystems_monorepos_and_strict_phase_separation() {
        // 1. Monorepo pnpm inheriting lockfile + syntax-only build warning
        let g = TempGuard::new();
        std::fs::write(g.0.join("pnpm-lock.yaml"), "lockfileVersion: 9").unwrap();
        let web = g.0.join("apps/web");
        std::fs::create_dir_all(&web).unwrap();
        std::fs::write(
            web.join("package.json"),
            r#"{"scripts":{"build":"tsc --noEmit","test":"vitest run"}}"#,
        )
        .unwrap();
        let det_web = detect_project(&web, None);
        assert_eq!(det_web.package_manager.as_deref(), Some("pnpm"));
        assert!(det_web.monorepo_root.is_some());
        assert!(!det_web.warnings.is_empty());

        // Monorepo subproject discovery from root
        let api = g.0.join("apps/api");
        std::fs::create_dir_all(&api).unwrap();
        std::fs::write(api.join("go.mod"), "module example.com/api\n").unwrap();
        let det_root = detect_project(&g.0, None);
        assert!(det_root.subprojects.iter().any(|s| s.rel_path == "apps/web"));
        assert!(det_root.subprojects.iter().any(|s| s.rel_path == "apps/api"));

        // 2. Python with uv + [build-system] + ruff + mypy + pytest
        let py_dir = TempGuard::new();
        std::fs::write(py_dir.0.join("uv.lock"), "").unwrap();
        std::fs::write(
            py_dir.0.join("pyproject.toml"),
            "[build-system]\nrequires=[\"hatchling\"]\n[tool.pytest.ini_options]\n[tool.ruff]\n[tool.mypy]\n",
        )
        .unwrap();
        let det_py = detect_project(&py_dir.0, None);
        assert_eq!(det_py.package_manager.as_deref(), Some("uv"));
        assert_eq!(det_py.commands.build.as_deref(), Some("uv build"));
        assert_eq!(det_py.commands.test.as_deref(), Some("uv run pytest"));
        assert_eq!(det_py.commands.lint.as_deref(), Some("uv run ruff check ."));
        assert_eq!(det_py.commands.typecheck.as_deref(), Some("uv run mypy ."));

        // Python without [build-system] must NOT invent py_compile build
        let py_nobuild = TempGuard::new();
        std::fs::write(py_nobuild.0.join("requirements.txt"), "# pytest ruff\nrequests\n").unwrap();
        let det_py2 = detect_project(&py_nobuild.0, None);
        assert!(det_py2.commands.build.is_none());
        assert!(det_py2.commands.lint.is_none());

        // 3. Java Gradle strict separation (assemble vs compileJava vs check vs test)
        let j_dir = TempGuard::new();
        std::fs::write(j_dir.0.join("build.gradle.kts"), "").unwrap();
        let det_j = detect_project(&j_dir.0, None);
        assert_eq!(det_j.commands.build.as_deref(), Some("gradle assemble"));
        assert_eq!(det_j.commands.typecheck.as_deref(), Some("gradle compileJava"));
        assert_eq!(det_j.commands.lint.as_deref(), Some("gradle check -x test"));
        assert_eq!(det_j.commands.test.as_deref(), Some("gradle test"));

        // 4. .NET
        let net_dir = TempGuard::new();
        std::fs::write(net_dir.0.join("App.csproj"), "<Project/>").unwrap();
        let det_net = detect_project(&net_dir.0, None);
        assert_eq!(det_net.commands.build.as_deref(), Some("dotnet build"));
        assert_eq!(det_net.commands.lint.as_deref(), Some("dotnet format --verify-no-changes"));
        assert_eq!(det_net.commands.test.as_deref(), Some("dotnet test"));
    }

    #[tokio::test]
    async fn diagnose_environment_executes_npm_python_node_rust_git_and_invalidates_cache() {
        invalidate_toolchain_cache();
        let d1 = diagnose_environment(true).await;
        assert!(!d1.cached);

        let find = |name: &str| d1.toolchains.iter().find(|t| t.name == name).cloned().unwrap();
        for tool in ["node", "npm", "python", "rustc", "cargo", "git"] {
            let entry = find(tool);
            assert!(
                entry.available && entry.executable,
                "Expected {tool} to be executable, got: {entry:?}"
            );
            assert!(
                entry.version.as_deref().map(|v| !v.is_empty()).unwrap_or(false),
                "Expected non-empty version for {tool}"
            );
        }

        let d2 = diagnose_environment(false).await;
        assert!(d2.cached);

        invalidate_toolchain_cache();
        let d3 = diagnose_environment(false).await;
        assert!(!d3.cached);
    }
}
