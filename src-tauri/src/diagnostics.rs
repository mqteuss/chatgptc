use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Instant;

use serde::Serialize;

const MAX_LATENCY_SAMPLES: usize = 128;

#[derive(Default)]
struct ToolCounter {
    calls: u64,
    errors: u64,
    total_ms: u64,
    last_error: Option<String>,
    latencies_ms: VecDeque<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolMetricSnapshot {
    pub tool_name: String,
    pub calls: u64,
    pub errors: u64,
    pub error_rate_pct: f64,
    pub median_ms: u64,
    pub p95_ms: u64,
    pub avg_ms: f64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeDiagnosticsSnapshot {
    pub uptime_secs: u64,
    pub total_tool_calls: u64,
    pub total_tool_errors: u64,
    pub tools: Vec<ToolMetricSnapshot>,
}

pub struct DiagnosticsTracker {
    started_at: Instant,
    tools: Mutex<HashMap<String, ToolCounter>>,
}

impl DiagnosticsTracker {
    pub fn new() -> Self {
        Self {
            started_at: Instant::now(),
            tools: Mutex::new(HashMap::new()),
        }
    }

    pub fn reset(&self) {
        if let Ok(mut map) = self.tools.lock() {
            map.clear();
        }
    }

    pub fn record_tool_call(&self, tool_name: &str, duration_ms: u64, ok: bool, err_preview: Option<&str>) {
        if let Ok(mut map) = self.tools.lock() {
            let entry = map.entry(tool_name.to_string()).or_default();
            entry.calls = entry.calls.saturating_add(1);
            entry.total_ms = entry.total_ms.saturating_add(duration_ms);
            if !ok {
                entry.errors = entry.errors.saturating_add(1);
                entry.last_error = err_preview.map(|s| {
                    let scrubbed = crate::security::redact_secrets_in_text(s, &[]);
                    scrubbed.chars().take(180).collect()
                });
            }
            if entry.latencies_ms.len() >= MAX_LATENCY_SAMPLES {
                entry.latencies_ms.pop_front();
            }
            entry.latencies_ms.push_back(duration_ms);
        }
    }

    pub fn snapshot(&self) -> RuntimeDiagnosticsSnapshot {
        let uptime_secs = self.started_at.elapsed().as_secs();
        let mut total_tool_calls = 0u64;
        let mut total_tool_errors = 0u64;
        let mut tools = Vec::new();

        if let Ok(map) = self.tools.lock() {
            for (name, c) in map.iter() {
                total_tool_calls = total_tool_calls.saturating_add(c.calls);
                total_tool_errors = total_tool_errors.saturating_add(c.errors);
                let mut sorted: Vec<u64> = c.latencies_ms.iter().copied().collect();
                sorted.sort_unstable();
                let median_ms = percentile(&sorted, 50);
                let p95_ms = percentile(&sorted, 95);
                let avg_ms = if c.calls > 0 {
                    ((c.total_ms as f64 / c.calls as f64) * 100.0).round() / 100.0
                } else {
                    0.0
                };
                let error_rate_pct = if c.calls > 0 {
                    ((c.errors as f64 * 100.0 / c.calls as f64) * 100.0).round() / 100.0
                } else {
                    0.0
                };
                tools.push(ToolMetricSnapshot {
                    tool_name: name.clone(),
                    calls: c.calls,
                    errors: c.errors,
                    error_rate_pct,
                    median_ms,
                    p95_ms,
                    avg_ms,
                    last_error: c.last_error.clone(),
                });
            }
        }
        tools.sort_by(|a, b| b.calls.cmp(&a.calls).then_with(|| a.tool_name.cmp(&b.tool_name)));
        RuntimeDiagnosticsSnapshot {
            uptime_secs,
            total_tool_calls,
            total_tool_errors,
            tools,
        }
    }
}

fn percentile(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() * pct).div_ceil(100)).saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_tool_latency_percentiles_and_error_rates() {
        let d = DiagnosticsTracker::new();
        for ms in [10, 20, 30, 40, 200] {
            d.record_tool_call("read_file", ms, true, None);
        }
        d.record_tool_call("apply_patch", 50, false, Some("TOCTOU conflict"));

        let snap = d.snapshot();
        assert_eq!(snap.total_tool_calls, 6);
        assert_eq!(snap.total_tool_errors, 1);
        let rf = snap.tools.iter().find(|t| t.tool_name == "read_file").unwrap();
        assert_eq!(rf.median_ms, 30);
        assert_eq!(rf.p95_ms, 200);
        let ap = snap.tools.iter().find(|t| t.tool_name == "apply_patch").unwrap();
        assert_eq!(ap.errors, 1);
        assert_eq!(ap.last_error.as_deref(), Some("TOCTOU conflict"));
    }
}
