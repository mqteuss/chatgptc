use std::path::Path;
use std::process::Command;

use serde::Serialize;

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const MAX_GIT_OUTPUT_CHARS: usize = 18_000;

#[derive(Debug, Clone, Serialize)]
pub struct GitStatusSummary {
    pub is_git_repo: bool,
    pub branch: String,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub staged: Vec<String>,
    pub unstaged: Vec<String>,
    pub untracked: Vec<String>,
    pub conflicts: Vec<String>,
}

fn run_git_readonly(cwd: &Path, args: &[&str]) -> anyhow::Result<String> {
    let mut cmd = Command::new("git");
    cmd.current_dir(cwd)
        .args([
            "-c",
            "core.quotepath=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "diff.external=",
            "-c",
            "core.sshCommand=false",
        ])
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let out = cmd
        .output()
        .map_err(|e| anyhow::anyhow!("Falha ao executar git (verifique se esta instalado): {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(anyhow::anyhow!(
            "git {} falhou: {}",
            args.first().copied().unwrap_or(""),
            if err.is_empty() { "erro desconhecido".to_string() } else { err }
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn validate_git_pathspec(cwd: &Path, path_filter: Option<&str>) -> anyhow::Result<String> {
    let Some(raw) = path_filter.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(".".to_string());
    };
    if raw.starts_with('-') {
        return Err(anyhow::anyhow!("Caminho invalido para git: '{raw}'"));
    }
    let p = Path::new(raw);
    if p.is_absolute()
        || p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::Prefix(_)))
    {
        return Err(anyhow::anyhow!(
            "Caminho fora do diretorio autorizado nao permitido no git_inspect: '{raw}'"
        ));
    }
    let joined = cwd.join(p);
    if joined.exists() {
        let canon_cwd = crate::security::clean_canonical_path(cwd)?;
        let canon_target = crate::security::clean_canonical_path(&joined)?;
        let c_norm = canon_cwd.to_string_lossy().to_ascii_lowercase();
        let t_norm = canon_target.to_string_lossy().to_ascii_lowercase();
        if t_norm != c_norm && !t_norm.starts_with(&format!("{c_norm}\\")) && !t_norm.starts_with(&format!("{c_norm}/")) {
            return Err(anyhow::anyhow!(
                "Caminho fora do diretorio autorizado nao permitido no git_inspect: '{raw}'"
            ));
        }
    }
    Ok(raw.replace('\\', "/"))
}

fn redact_sensitive_git_diff(raw_diff: &str) -> String {
    if !raw_diff.contains("diff --git ") {
        return raw_diff.to_string();
    }
    let mut out = String::with_capacity(raw_diff.len());
    for chunk in raw_diff.split_inclusive("diff --git ") {
        if chunk == "diff --git " {
            out.push_str(chunk);
            continue;
        }
        // When splitting inclusive on "diff --git ", chunks after the first start with the previous separator stripped except at end.
        // Better: split cleanly by line!
        let _ = chunk;
        out.clear();
        break;
    }
    let mut current_sensitive = false;
    for line in raw_diff.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            current_sensitive = false;
            let mut parts = rest.split_whitespace();
            let a_path = parts.next().unwrap_or("").trim_start_matches("a/");
            let b_path = parts.next().unwrap_or("").trim_start_matches("b/");
            if crate::security::is_sensitive_path(Path::new(a_path))
                || crate::security::is_sensitive_path(Path::new(b_path))
            {
                current_sensitive = true;
                out.push_str(line);
                out.push_str("[conteudo sensivel omitido por seguranca]\n");
                continue;
            }
        }
        if !current_sensitive {
            out.push_str(line);
        }
    }
    out
}

fn clip_text(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max_chars).collect();
        format!("{cut}\n...[truncado em {max_chars} chars]")
    }
}

fn ensure_git_repo(cwd: &Path) -> anyhow::Result<()> {
    let out = run_git_readonly(cwd, &["rev-parse", "--is-inside-work-tree"])?;
    if out.trim() != "true" {
        return Err(anyhow::anyhow!(
            "Diretorio '{}' nao e um repositorio Git.",
            cwd.display()
        ));
    }
    Ok(())
}

pub fn git_status(cwd: &Path) -> anyhow::Result<GitStatusSummary> {
    ensure_git_repo(cwd)?;
    let raw = run_git_readonly(cwd, &["status", "--porcelain=v1", "-b", "-uall", "--", "."])?;
    let mut branch = String::new();
    let mut upstream = None;
    let mut ahead = 0usize;
    let mut behind = 0usize;
    let mut staged = Vec::new();
    let mut unstaged = Vec::new();
    let mut untracked = Vec::new();
    let mut conflicts = Vec::new();

    for line in raw.lines() {
        if let Some(hdr) = line.strip_prefix("## ") {
            let (br_part, meta_part) = match hdr.split_once(" [") {
                Some((b, m)) => (b, Some(m.trim_end_matches(']'))),
                None => (hdr, None),
            };
            if let Some((local, up)) = br_part.split_once("...") {
                branch = local.trim().to_string();
                upstream = Some(up.trim().to_string());
            } else {
                branch = br_part.trim().to_string();
            }
            if let Some(m) = meta_part {
                for tok in m.split(',') {
                    let t = tok.trim();
                    if let Some(n) = t.strip_prefix("ahead ") {
                        ahead = n.trim().parse().unwrap_or(0);
                    } else if let Some(n) = t.strip_prefix("behind ") {
                        behind = n.trim().parse().unwrap_or(0);
                    }
                }
            }
            continue;
        }
        if line.len() < 3 {
            continue;
        }
        let bytes = line.as_bytes();
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        let path_part = line[3..].trim().to_string();
        if matches!((x, y), ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D')) {
            conflicts.push(format!("{x}{y} {path_part}"));
            continue;
        }
        if x == '?' && y == '?' {
            untracked.push(path_part);
            continue;
        }
        if x != ' ' {
            staged.push(format!("{x} {path_part}"));
        }
        if y != ' ' {
            unstaged.push(format!("{y} {path_part}"));
        }
    }

    Ok(GitStatusSummary {
        is_git_repo: true,
        branch,
        upstream,
        ahead,
        behind,
        staged,
        unstaged,
        untracked,
        conflicts,
    })
}

pub fn git_diff(
    cwd: &Path,
    staged: bool,
    path_filter: Option<&str>,
    max_chars: usize,
) -> anyhow::Result<String> {
    git_diff_with_options(cwd, staged, false, path_filter, max_chars)
}

pub fn git_diff_with_options(
    cwd: &Path,
    staged: bool,
    stat_only: bool,
    path_filter: Option<&str>,
    max_chars: usize,
) -> anyhow::Result<String> {
    ensure_git_repo(cwd)?;
    let pathspec = validate_git_pathspec(cwd, path_filter)?;
    let mut args: Vec<&str> = vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv"];
    if staged {
        args.push("--cached");
    }
    if stat_only {
        args.push("--stat");
    }
    args.push("--");
    args.push(&pathspec);
    let out = run_git_readonly(cwd, &args)?;
    let redacted = redact_sensitive_git_diff(&out);
    if redacted.trim().is_empty() {
        Ok(if staged {
            "(sem alteracoes staged)".to_string()
        } else {
            "(sem alteracoes unstaged)".to_string()
        })
    } else {
        Ok(clip_text(&redacted, max_chars.clamp(500, MAX_GIT_OUTPUT_CHARS)))
    }
}

pub fn git_log(cwd: &Path, limit: usize, path_filter: Option<&str>) -> anyhow::Result<String> {
    ensure_git_repo(cwd)?;
    let pathspec = validate_git_pathspec(cwd, path_filter)?;
    let n_arg = format!("-n{}", limit.clamp(1, 50));
    let args: Vec<&str> = vec![
        "log",
        &n_arg,
        "--date=short",
        "--pretty=format:%h | %ad | %an | %s",
        "--",
        &pathspec,
    ];
    let out = run_git_readonly(cwd, &args)?;
    if out.trim().is_empty() {
        Ok("(sem commits encontrados)".to_string())
    } else {
        Ok(clip_text(&out, MAX_GIT_OUTPUT_CHARS))
    }
}

pub fn git_branches(cwd: &Path) -> anyhow::Result<String> {
    ensure_git_repo(cwd)?;
    let out = run_git_readonly(cwd, &["branch", "-vv", "--no-color"])?;
    Ok(clip_text(out.trim(), 8_000))
}

pub fn git_conflicts(cwd: &Path) -> anyhow::Result<Vec<String>> {
    ensure_git_repo(cwd)?;
    let out = run_git_readonly(cwd, &["diff", "--name-only", "--diff-filter=U", "--", "."])?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect())
}

pub fn git_changed_files(cwd: &Path) -> anyhow::Result<String> {
    let st = git_status(cwd)?;
    let mut lines = Vec::new();
    if !st.conflicts.is_empty() {
        lines.push(format!("CONFLITOS ({}):", st.conflicts.len()));
        for c in &st.conflicts {
            lines.push(format!("  {c}"));
        }
    }
    if !st.staged.is_empty() {
        lines.push(format!("STAGED ({}):", st.staged.len()));
        for f in &st.staged {
            lines.push(format!("  {f}"));
        }
    }
    if !st.unstaged.is_empty() {
        lines.push(format!("UNSTAGED ({}):", st.unstaged.len()));
        for f in &st.unstaged {
            lines.push(format!("  {f}"));
        }
    }
    if !st.untracked.is_empty() {
        lines.push(format!("UNTRACKED ({}):", st.untracked.len()));
        for f in &st.untracked {
            lines.push(format!("  ?? {f}"));
        }
    }
    if lines.is_empty() {
        Ok(format!("Branch '{}' limpo (sem arquivos modificados).", st.branch))
    } else {
        Ok(format!("Branch: {}\n{}", st.branch, lines.join("\n")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static GSEQ: AtomicU64 = AtomicU64::new(1);
    struct TempGuard(PathBuf);
    impl TempGuard {
        fn new() -> Self {
            let n = GSEQ.fetch_add(1, Ordering::Relaxed);
            let d = std::env::temp_dir().join(format!("gptc_git_test_{}_{n}", std::process::id()));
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
    fn git_engine_inspects_status_diff_log_and_branches_safely() {
        let g = TempGuard::new();
        // Init a tiny real repo
        let init_ok = Command::new("git")
            .current_dir(&g.0)
            .args(["init"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !init_ok {
            return;
        }
        let _ = Command::new("git").current_dir(&g.0).args(["config", "user.email", "test@example.com"]).status();
        let _ = Command::new("git").current_dir(&g.0).args(["config", "user.name", "Tester"]).status();
        std::fs::write(g.0.join("hello.txt"), "v1\n").unwrap();
        let _ = Command::new("git").current_dir(&g.0).args(["add", "hello.txt"]).status();
        let _ = Command::new("git").current_dir(&g.0).args(["commit", "-m", "initial commit"]).status();

        // Modify unstaged + add untracked
        std::fs::write(g.0.join("hello.txt"), "v2\n").unwrap();
        std::fs::write(g.0.join("extra.txt"), "untracked\n").unwrap();

        let st = git_status(&g.0).unwrap();
        assert!(st.is_git_repo);
        assert_eq!(st.unstaged.len(), 1);
        assert_eq!(st.untracked.len(), 1);

        let diff = git_diff(&g.0, false, Some("hello.txt"), 4000).unwrap();
        assert!(diff.contains("+v2"));
        assert!(git_diff(&g.0, false, Some("--exec=bad"), 4000).is_err());

        let log = git_log(&g.0, 5, None).unwrap();
        assert!(log.contains("initial commit"));
        assert!(!git_branches(&g.0).unwrap().is_empty());
        assert!(git_conflicts(&g.0).unwrap().is_empty());

        // Sensitive path diff redaction & traversal blocking
        std::fs::write(g.0.join(".env"), "API_KEY=supersecret\n").unwrap();
        let _ = Command::new("git").current_dir(&g.0).args(["add", ".env"]).status();
        let staged_diff = git_diff(&g.0, true, None, 4000).unwrap();
        assert!(!staged_diff.contains("supersecret"));
        assert!(staged_diff.contains("conteudo sensivel omitido"));
        assert!(git_diff(&g.0, false, Some("../outside"), 4000).is_err());

        // Subdirectory workspace must not leak parent repo changes
        let sub = g.0.join("subws");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("inside.txt"), "sub\n").unwrap();
        let sub_st = git_status(&sub).unwrap();
        assert!(sub_st.untracked.iter().any(|p| p.contains("inside.txt")));
        assert!(!sub_st.untracked.iter().any(|p| p.contains("extra.txt")));
    }
}
