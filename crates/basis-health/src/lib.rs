//! The health endpoint and the REST API.

pub mod api;
mod http;

use basis_process::{Memory, Observer, Usage};
use basis_status::Status;
use chrono::Utc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const USAGE_INTERVAL: Duration = Duration::from_millis(200);

/// Looks at this process at most every [`USAGE_INTERVAL`]: the share of the processor is measured
/// between two looks.
struct Sampler {
    process: Observer,
    usage: Usage,
    looked: Instant,
}

impl Sampler {
    fn new() -> Self {
        let mut process = Observer::new();
        let mut usage = process.usage().unwrap_or_default();
        usage.cpu_percent = 0.0;
        Self {
            process,
            usage,
            looked: Instant::now(),
        }
    }

    fn sample(&mut self) -> (Usage, Memory) {
        let memory = self.process.memory();
        if self.looked.elapsed() >= USAGE_INTERVAL {
            self.usage = self.process.usage().unwrap_or(self.usage);
            self.looked = Instant::now();
        }
        (self.usage, memory)
    }
}

fn runtime_json(usage: &Usage, memory: &Memory) -> String {
    let threads = usage
        .threads
        .map_or_else(|| "null".to_string(), |count| count.to_string());
    format!(
        "\"process\":{{\"rssBytes\":{},\"cpuPercent\":{:.2},\"threads\":{},\"allocator\":\"system\"}},\"memory\":{{\"totalBytes\":{},\"availableBytes\":{}}}",
        usage.memory_bytes,
        usage.cpu_percent / basis_process::cores() as f32,
        threads,
        memory.total,
        memory.available,
    )
}

#[derive(Clone)]
pub struct HealthConfig {
    pub host: String,
    pub port: u16,
    pub path: String,
    pub enable_statistics: bool,
    pub version: String,
}

pub fn start(config: HealthConfig, status: Arc<Status>) {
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
    let sampler = Mutex::new(Sampler::new());
    std::thread::spawn(move || {
        http::serve(listener, move |request| {
            respond(&config, &status, &sampler, request)
        });
    });
}

fn respond(
    config: &HealthConfig,
    status: &Status,
    sampler: &Mutex<Sampler>,
    request: &http::Request,
) -> http::Response {
    if !request.method.eq_ignore_ascii_case("GET") {
        return http::Response::empty(405);
    }
    if request.path.trim_end_matches('/') != config.path.trim_end_matches('/') {
        return http::Response::empty(404);
    }
    let now = Utc::now();
    let mut sampler = sampler.lock().unwrap_or_else(|e| e.into_inner());
    let (usage, memory) = sampler.sample();
    drop(sampler);
    let counters = if config.enable_statistics {
        let counters = &status.counters;
        format!(
            "\"visitors\":{},\"capacity\":{},\"sent\":{},\"recv\":{},\"packetsSent\":{},\"packetsRecv\":{},",
            status.visitors.load(Ordering::Relaxed),
            status.peer_limit.load(Ordering::Relaxed),
            counters.tx_bytes.load(Ordering::Relaxed),
            counters.rx_bytes.load(Ordering::Relaxed),
            counters.tx_packets.load(Ordering::Relaxed),
            counters.rx_packets.load(Ordering::Relaxed),
        )
    } else {
        String::new()
    };
    http::Response::json(
        200,
        format!(
            "{{\"listening\":true,\"ready\":true,{counters}\"currentTime\":\"{}\",\"startTime\":\"{}\",\"version\":\"{}\",{}}}",
            now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            status.started.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            config.version,
            runtime_json(&usage, &memory),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_json_reports_measured_process_and_memory() {
        let mut usage = Usage {
            memory_bytes: 12_345,
            cpu_percent: 1.25 * basis_process::cores() as f32,
            threads: Some(4),
        };
        let memory = Memory {
            total: 1_000,
            available: 250,
        };
        let json = runtime_json(&usage, &memory);
        assert!(json.contains("\"rssBytes\":12345"));
        assert!(json.contains("\"cpuPercent\":1.25"));
        assert!(json.contains("\"threads\":4"));
        assert!(json.contains("\"memory\":{\"totalBytes\":1000,\"availableBytes\":250}"));
        assert!(!json.contains("gc"));
        usage.threads = None;
        assert!(runtime_json(&usage, &memory).contains("\"threads\":null"));
    }
}
