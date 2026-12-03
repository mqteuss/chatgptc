use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use regex::Regex;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::job_object::WindowsJob;
use crate::models::{TunnelState, TunnelStatus};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct RunningTunnel {
    child: Child,
    _job: Option<WindowsJob>,
    tasks: Vec<JoinHandle<()>>,
}

pub struct TunnelManager {
    mcp_port: u16,
    state: Arc<Mutex<TunnelState>>,
    live_token: Arc<Mutex<String>>,
    generation: Arc<AtomicU64>,
    process: Arc<Mutex<Option<RunningTunnel>>>,
    lifecycle: Arc<Mutex<()>>,
    on_change: Arc<dyn Fn() + Send + Sync>,
}

impl TunnelManager {
    pub fn new(
        mcp_port: u16,
        capability_token: &str,
        on_change: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let local_mcp_url = format!("http://127.0.0.1:{mcp_port}/mcp/{capability_token}");
        Self {
            mcp_port,
            state: Arc::new(Mutex::new(TunnelState {
                status: TunnelStatus::Stopped,
                public_base_url: None,
                mcp_url: None,
                local_mcp_url,
                error_message: None,
                started_at: None,
            })),
            live_token: Arc::new(Mutex::new(capability_token.to_string())),
            generation: Arc::new(AtomicU64::new(0)),
            process: Arc::new(Mutex::new(None)),
            lifecycle: Arc::new(Mutex::new(())),
            on_change,
        }
    }

    pub async fn get_state(&self) -> TunnelState {
        self.state.lock().await.clone()
    }

    #[cfg(test)]
    pub async fn set_test_public_base_url(&self, base: Option<&str>) {
        let tok = self.live_token.lock().await.clone();
        let mut st = self.state.lock().await;
        st.public_base_url = base.map(ToString::to_string);
        st.mcp_url = base.map(|b| format!("{b}/mcp/{tok}"));
        st.status = if base.is_some() {
            TunnelStatus::Connected
        } else {
            TunnelStatus::Stopped
        };
    }

    pub async fn mark_starting(&self) {
        let mut st = self.state.lock().await;
        if matches!(st.status, TunnelStatus::Stopped) {
            st.status = TunnelStatus::Starting;
            st.error_message = None;
            st.started_at = Some(Utc::now().to_rfc3339());
        }
        drop(st);
        (self.on_change)();
    }

    pub async fn update_token(&self, new_token: &str) {
        {
            let mut tok = self.live_token.lock().await;
            *tok = new_token.to_string();
        }
        let mut st = self.state.lock().await;
        st.local_mcp_url = format!("http://127.0.0.1:{}/mcp/{new_token}", self.mcp_port);
        if let Some(base) = &st.public_base_url {
            st.mcp_url = Some(format!("{base}/mcp/{new_token}"));
        }
        drop(st);
        (self.on_change)();
    }

    pub async fn start(&self, capability_token: String) -> anyhow::Result<()> {
        let _lifecycle_guard = self.lifecycle.lock().await;
        {
            let mut tok = self.live_token.lock().await;
            *tok = capability_token.clone();
        }
        {
            let mut st = self.state.lock().await;
            st.local_mcp_url = format!("http://127.0.0.1:{}/mcp/{capability_token}", self.mcp_port);
        }

        let Some(cf_path) = find_cloudflared() else {
            let mut st = self.state.lock().await;
            st.status = TunnelStatus::Error;
            st.error_message = Some(
                "cloudflared.exe nao encontrado no sistema. Instale com `winget install Cloudflare.cloudflared`."
                    .to_string(),
            );
            drop(st);
            (self.on_change)();
            return Err(anyhow::anyhow!("cloudflared nao encontrado"));
        };

        let my_gen = self.generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        self.stop_process_only().await;

        {
            let mut st = self.state.lock().await;
            st.status = TunnelStatus::Starting;
            st.public_base_url = None;
            st.mcp_url = None;
            st.error_message = None;
            st.started_at = Some(Utc::now().to_rfc3339());
        }
        (self.on_change)();

        let mut cmd = Command::new(cf_path);
        cmd.args([
            "tunnel",
            "--url",
            &format!("http://127.0.0.1:{}", self.mcp_port),
            "--metrics",
            "127.0.0.1:0",
            "--no-autoupdate",
        ])
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                let mut st = self.state.lock().await;
                st.status = TunnelStatus::Error;
                st.public_base_url = None;
                st.mcp_url = None;
                st.error_message = Some(format!("Falha ao iniciar cloudflared: {err}"));
                drop(st);
                (self.on_change)();
                return Err(err.into());
            }
        };
        let job = WindowsJob::new().ok();
        if let (Some(j), Some(pid)) = (&job, child.id()) {
            let _ = j.assign_pid(pid);
        }

        let stderr = child.stderr.take();
        let stdout = child.stdout.take();

        let url_regex = Regex::new(r"https://[a-zA-Z0-9-]+\.trycloudflare\.com")?;
        let mut tasks = Vec::new();

        if let Some(err_stream) = stderr {
            let state_ref = Arc::clone(&self.state);
            let live_tok_ref = Arc::clone(&self.live_token);
            let gen_ref = Arc::clone(&self.generation);
            let proc_ref = Arc::clone(&self.process);
            let on_change_ref = Arc::clone(&self.on_change);
            let re = url_regex.clone();
            tasks.push(tokio::spawn(async move {
                let mut lines = BufReader::new(err_stream).lines();
                let mut last_err_line = None;
                while let Ok(Some(line)) = lines.next_line().await {
                    if gen_ref.load(Ordering::Acquire) != my_gen {
                        return;
                    }
                    if let Some(mat) = re.find(&line) {
                        let base = mat.as_str().to_string();
                        let current_tok = live_tok_ref.lock().await.clone();
                        if gen_ref.load(Ordering::Acquire) != my_gen {
                            return;
                        }
                        let mut st = state_ref.lock().await;
                        st.status = TunnelStatus::Connected;
                        st.public_base_url = Some(base.clone());
                        st.mcp_url = Some(format!("{base}/mcp/{current_tok}"));
                        st.error_message = None;
                        drop(st);
                        last_err_line = None;
                        (on_change_ref)();
                    } else {
                        let lower = line.to_lowercase();
                        if lower.contains("error")
                            || lower.contains("failed")
                            || lower.contains("unable to")
                            || lower.contains("denied")
                            || lower.contains("timeout")
                        {
                            last_err_line = Some(line);
                        }
                    }
                }
                if gen_ref.load(Ordering::Acquire) != my_gen {
                    return;
                }
                if let Some(mut rt) = proc_ref.lock().await.take() {
                    let _ = rt.child.wait().await;
                }
                let mut st = state_ref.lock().await;
                if matches!(st.status, TunnelStatus::Starting) {
                    st.status = TunnelStatus::Error;
                    st.public_base_url = None;
                    st.mcp_url = None;
                    st.error_message = Some(last_err_line.unwrap_or_else(|| {
                        "cloudflared encerrou antes de abrir o túnel Cloudflare.".to_string()
                    }));
                    drop(st);
                    (on_change_ref)();
                } else if matches!(st.status, TunnelStatus::Connected) {
                    st.status = if last_err_line.is_some() {
                        TunnelStatus::Error
                    } else {
                        TunnelStatus::Stopped
                    };
                    st.public_base_url = None;
                    st.mcp_url = None;
                    if let Some(msg) = last_err_line {
                        st.error_message = Some(msg);
                    }
                    drop(st);
                    (on_change_ref)();
                }
            }));
        }

        if let Some(out_stream) = stdout {
            let state_ref = Arc::clone(&self.state);
            let live_tok_ref = Arc::clone(&self.live_token);
            let gen_ref = Arc::clone(&self.generation);
            let on_change_ref = Arc::clone(&self.on_change);
            let re = url_regex;
            tasks.push(tokio::spawn(async move {
                let mut lines = BufReader::new(out_stream).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if gen_ref.load(Ordering::Acquire) != my_gen {
                        return;
                    }
                    if let Some(mat) = re.find(&line) {
                        let base = mat.as_str().to_string();
                        let current_tok = live_tok_ref.lock().await.clone();
                        if gen_ref.load(Ordering::Acquire) != my_gen {
                            return;
                        }
                        let mut st = state_ref.lock().await;
                        st.status = TunnelStatus::Connected;
                        st.public_base_url = Some(base.clone());
                        st.mcp_url = Some(format!("{base}/mcp/{current_tok}"));
                        st.error_message = None;
                        drop(st);
                        (on_change_ref)();
                    }
                }
            }));
        }

        {
            let mut proc_guard = self.process.lock().await;
            *proc_guard = Some(RunningTunnel {
                child,
                _job: job,
                tasks,
            });
        }

        Ok(())
    }

    async fn stop_process_only(&self) {
        let running = {
            let mut guard = self.process.lock().await;
            guard.take()
        };
        if let Some(mut rt) = running {
            for handle in rt.tasks {
                handle.abort();
            }
            let _ = rt.child.kill().await;
            let _ = rt.child.wait().await;
            drop(rt._job);
        }
    }

    pub async fn stop(&self) {
        let _lifecycle_guard = self.lifecycle.lock().await;
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.stop_process_only().await;
        let mut st = self.state.lock().await;
        st.status = TunnelStatus::Stopped;
        st.public_base_url = None;
        st.mcp_url = None;
        st.error_message = None;
        st.started_at = None;
        drop(st);
        (self.on_change)();
    }
}

pub fn find_cloudflared() -> Option<PathBuf> {
    let candidates = [
        r"C:\Program Files (x86)\cloudflared\cloudflared.exe",
        r"C:\Program Files\cloudflared\cloudflared.exe",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if !dir.is_absolute() {
                continue;
            }
            let p = dir.join("cloudflared.exe");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}
