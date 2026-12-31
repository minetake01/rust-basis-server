//! Health endpoint and shared transport counters.
//!
//! The transport owns the socket; this crate owns the HTTP surface and the counters it reads.

pub mod api;
mod http;

use chrono::{DateTime, Utc};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

const PROCESS_REFRESH_INTERVAL: Duration = Duration::from_millis(200);

/// Samples the process and host memory for the health response. `cpu_usage` needs two refreshes
/// separated by at least [`PROCESS_REFRESH_INTERVAL`], so the sampler caches the last value.
struct RuntimeSampler {
    system: System,
    pid: Pid,
    cores: usize,
    cpu_percent: f32,
    rss_bytes: u64,
    threads: Option<usize>,
    last_process_refresh: Instant,
}

struct RuntimeSnapshot {
    rss_bytes: u64,
    cpu_percent: f32,
    threads: Option<usize>,
    total_bytes: u64,
    available_bytes: u64,
}

impl RuntimeSampler {
    fn new() -> Self {
        let mut system = System::new();
        let pid = Pid::from_u32(std::process::id());
        system.refresh_memory();
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, refresh_kind());
        let (rss_bytes, threads) = {
            let process = system.process(pid);
            (
                process.map(|process| process.memory()).unwrap_or(0),
                process
                    .and_then(|process| process.tasks())
                    .map(|tasks| tasks.len()),
            )
        };
        Self {
            system,
            pid,
            cores: std::thread::available_parallelism()
                .map(|count| count.get())
                .unwrap_or(1),
            cpu_percent: 0.0,
            rss_bytes,
            threads,
            last_process_refresh: Instant::now(),
        }
    }

    fn sample(&mut self) -> RuntimeSnapshot {
        self.system.refresh_memory();
        if self.last_process_refresh.elapsed() >= PROCESS_REFRESH_INTERVAL {
            let pid = self.pid;
            self.system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[pid]),
                true,
                refresh_kind(),
            );
            if let Some(process) = self.system.process(pid) {
                self.cpu_percent = process.cpu_usage() / self.cores as f32;
                self.rss_bytes = process.memory();
                self.threads = process.tasks().map(|tasks| tasks.len());
            }
            self.last_process_refresh = Instant::now();
        }
        RuntimeSnapshot {
            rss_bytes: self.rss_bytes,
            cpu_percent: self.cpu_percent,
            threads: self.threads,
            total_bytes: self.system.total_memory(),
            available_bytes: self.system.available_memory(),
        }
    }
}

fn refresh_kind() -> ProcessRefreshKind {
    ProcessRefreshKind::nothing().with_cpu().with_memory()
}

fn runtime_json(sample: &RuntimeSnapshot) -> String {
    let threads = sample
        .threads
        .map_or_else(|| "null".to_string(), |count| count.to_string());
    format!(
        "\"process\":{{\"rssBytes\":{},\"cpuPercent\":{:.2},\"threads\":{},\"allocator\":\"system\"}},\"memory\":{{\"totalBytes\":{},\"availableBytes\":{}}}",
        sample.rss_bytes,
        sample.cpu_percent,
        threads,
        sample.total_bytes,
        sample.available_bytes,
    )
}

#[derive(Default)]
pub struct HealthStats {
    pub rx_packets: AtomicU64,
    pub tx_packets: AtomicU64,
    pub rx_bytes: AtomicU64,
    pub tx_bytes: AtomicU64,
    /// Packets the operating system refused since the last telemetry report.
    pub send_failures: AtomicU64,
    pub start_time: Option<DateTime<Utc>>,
}

/// Whether a process with this number runs on this machine.
pub fn is_running(process: u32) -> bool {
    let id = Pid::from_u32(process);
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::Some(&[id]), true);
    system.process(id).is_some()
}

impl HealthStats {
    pub fn new() -> Self {
        Self {
            start_time: Some(Utc::now()),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PlayerSnapshot {
    pub net_id: u16,
    pub uuid: String,
    pub display_name: String,
    pub platform: String,
    pub position: [f32; 3],
}

pub type Players = Arc<Mutex<Vec<PlayerSnapshot>>>;

#[derive(Clone, Debug, Default)]
pub struct WorldSnapshot {
    pub net_id: String,
    pub url: String,
    pub persistent: bool,
    pub admin_locked: bool,
    pub strategy: u8,
}

pub type Worlds = Arc<Mutex<Vec<WorldSnapshot>>>;

#[derive(Clone, Debug)]
pub enum WorldCommand {
    Load {
        net_id: String,
        url: String,
        password: String,
        persistent: bool,
        strategy: u8,
    },
    Unload {
        net_id: String,
    },
    Clear,
    Announce {
        target: Option<String>,
        message: String,
    },
    Switch {
        net_id: String,
        url: String,
        password: String,
        persistent: bool,
        announce: String,
        delay_seconds: u32,
    },
}

pub type WorldCommands = Arc<Mutex<Vec<WorldCommand>>>;

#[derive(Clone)]
pub struct HealthConfig {
    pub host: String,
    pub port: u16,
    pub path: String,
    /// Changes while the server runs.
    pub capacity: Arc<AtomicUsize>,
    pub enable_statistics: bool,
    pub version: String,
}

struct Shared {
    stats: Arc<HealthStats>,
    visitors: Arc<AtomicUsize>,
    runtime: Mutex<RuntimeSampler>,
}

pub fn start(config: HealthConfig, stats: Arc<HealthStats>, visitors: Arc<AtomicUsize>) {
    if config.port == 0 {
        return;
    }
    let listener = match std::net::TcpListener::bind((config.host.as_str(), config.port)) {
        Ok(listener) => listener,
        Err(e) => {
            basis_logging::error!(
                "HTTP health check disabled: could not listen on 'http://{}:{}/' ({e})",
                config.host,
                config.port
            );
            return;
        }
    };
    basis_logging::info!(
        "HTTP health check started at 'http://{}:{}{}'",
        config.host,
        config.port,
        config.path
    );
    let shared = Arc::new(Shared {
        stats,
        visitors,
        runtime: Mutex::new(RuntimeSampler::new()),
    });
    std::thread::spawn(move || {
        http::serve(listener, move |request| respond(&config, &shared, request));
    });
}

fn respond(config: &HealthConfig, shared: &Shared, request: &http::Request) -> http::Response {
    if !request.method.eq_ignore_ascii_case("GET") {
        return http::Response::empty(405);
    }
    if request.path.trim_end_matches('/') != config.path.trim_end_matches('/') {
        return http::Response::empty(404);
    }
    let now = Utc::now();
    let start = shared.stats.start_time.unwrap_or(now);
    let sample = shared
        .runtime
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .sample();
    let counters = if config.enable_statistics {
        let stats = &shared.stats;
        format!(
            "\"visitors\":{},\"capacity\":{},\"sent\":{},\"recv\":{},\"packetsSent\":{},\"packetsRecv\":{},",
            shared.visitors.load(Ordering::Relaxed),
            config.capacity.load(Ordering::Relaxed),
            stats.tx_bytes.load(Ordering::Relaxed),
            stats.rx_bytes.load(Ordering::Relaxed),
            stats.tx_packets.load(Ordering::Relaxed),
            stats.rx_packets.load(Ordering::Relaxed),
        )
    } else {
        String::new()
    };
    http::Response::json(
        200,
        format!(
            "{{\"listening\":true,\"ready\":true,{counters}\"currentTime\":\"{}\",\"startTime\":\"{}\",\"version\":\"{}\",{}}}",
            now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            start.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            config.version,
            runtime_json(&sample),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_json_reports_measured_process_and_memory() {
        let sample = RuntimeSnapshot {
            rss_bytes: 12_345,
            cpu_percent: 1.25,
            threads: Some(4),
            total_bytes: 1_000,
            available_bytes: 250,
        };
        let json = runtime_json(&sample);
        assert!(json.contains("\"rssBytes\":12345"));
        assert!(json.contains("\"cpuPercent\":1.25"));
        assert!(json.contains("\"threads\":4"));
        assert!(json.contains("\"memory\":{\"totalBytes\":1000,\"availableBytes\":250}"));
        assert!(!json.contains("gc"));
    }

    #[test]
    fn runtime_json_marks_unsupported_thread_counts_null() {
        let sample = RuntimeSnapshot {
            rss_bytes: 1,
            cpu_percent: 0.0,
            threads: None,
            total_bytes: 1,
            available_bytes: 1,
        };
        assert!(runtime_json(&sample).contains("\"threads\":null"));
    }
}
