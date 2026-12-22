//! Live system and agent process telemetry sampler (macOS native via libproc,
//! Mach host_statistics64, sysctl, and statvfs).
//!
//! Tracks machine-wide CPU, memory, swap, memory pressure, and disk space plus
//! every child process subtree spawned by Chat (agents, MCP servers, dev
//! servers, language servers, terminals), including thread counts, power
//! estimates, disk read/write rates, 10-second deltas, and a live event log.

use chrono::Local;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Number of samples retained for sparklines and the 60-second detail chart.
pub const HISTORY_LEN: usize = 60;
const MAX_EVENTS: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MonitorSort {
    #[default]
    Cpu,
    Memory,
    Power,
    Disk,
}

impl MonitorSort {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Memory => "MEMORY",
            Self::Power => "POWER",
            Self::Disk => "DISK",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Cpu => Self::Memory,
            Self::Memory => Self::Power,
            Self::Power => Self::Disk,
            Self::Disk => Self::Cpu,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MonitorViewMode {
    #[default]
    Agents,
    Processes,
}

impl MonitorViewMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Agents => Self::Processes,
            Self::Processes => Self::Agents,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MemoryPressure {
    #[default]
    Normal,
    Warn,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupKind {
    App,
    Agent,
    DevServer,
    Terminal,
    Tool,
}

impl GroupKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Agent => "agent",
            Self::DevServer => "server",
            Self::Terminal => "term",
            Self::Tool => "tool",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    Info,
    Spike,
    Port,
}

#[derive(Clone, Debug)]
pub struct MonitorEvent {
    pub time: String,
    pub kind: EventKind,
    pub subject: String,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub struct ProcSample {
    pub pid: u32,
    pub ppid: u32,
    pub root_pid: u32,
    pub color_slot: usize,
    pub name: String,
    pub cpu_pct: f64,
    pub peak_cpu_pct: f64,
    pub mem_bytes: u64,
    pub power_watts: f64,
    pub disk_read_bps: f64,
    pub disk_write_bps: f64,
    pub threads: u32,
    pub uptime_secs: u64,
    pub cpu_delta_10s: Option<f64>,
    pub cpu_history: Vec<f64>,
    pub mem_history: Vec<f64>,
    pub disk_history: Vec<f64>,
}

impl ProcSample {
    pub fn disk_total_bps(&self) -> f64 {
        self.disk_read_bps + self.disk_write_bps
    }
}

#[derive(Clone, Debug)]
pub struct AgentGroup {
    pub root_pid: u32,
    pub label: String,
    pub kind: GroupKind,
    pub color_slot: usize,
    pub cpu_pct: f64,
    pub peak_cpu_pct: f64,
    pub mem_bytes: u64,
    pub power_watts: f64,
    pub disk_read_bps: f64,
    pub disk_write_bps: f64,
    pub threads: u32,
    pub uptime_secs: u64,
    pub cpu_delta_10s: Option<f64>,
    pub ports: Vec<u16>,
    pub process_count: usize,
    pub children: Vec<ProcSample>,
    pub cpu_history: Vec<f64>,
    pub mem_history: Vec<f64>,
    pub power_history: Vec<f64>,
    pub disk_history: Vec<f64>,
}

impl AgentGroup {
    pub fn disk_total_bps(&self) -> f64 {
        self.disk_read_bps + self.disk_write_bps
    }
}

#[derive(Clone, Debug, Default)]
pub struct MonitorSnapshot {
    pub sampled_at: String,
    pub total_agents: usize,
    pub total_processes: usize,
    pub cpu_cores: usize,
    /// Whole-machine CPU utilization in 0..=100.
    pub system_cpu_pct: f64,
    /// Sum of tracked Chat + child CPU in 0..=100 normalized to machine cores.
    pub agents_cpu_machine_pct: f64,
    /// Raw sum of tracked CPU across cores (e.g. 172%).
    pub agents_cpu_raw_pct: f64,
    pub mem_total_bytes: u64,
    pub mem_used_bytes: u64,
    pub mem_cached_bytes: u64,
    pub mem_agents_bytes: u64,
    pub swap_used_bytes: u64,
    pub pressure: MemoryPressure,
    pub power_watts: f64,
    pub disk_total_bytes: u64,
    pub disk_used_bytes: u64,
    pub disk_avail_bytes: u64,
    pub disk_read_bps: f64,
    pub disk_write_bps: f64,
    pub cpu_history: Vec<f64>,
    pub mem_history: Vec<f64>,
    pub power_history: Vec<f64>,
    pub disk_io_history: Vec<f64>,
    pub groups: Vec<AgentGroup>,
    pub events: Vec<MonitorEvent>,
}

impl MonitorSnapshot {
    pub fn disk_used_pct(&self) -> f64 {
        if self.disk_total_bytes == 0 {
            return 0.0;
        }
        (self.disk_used_bytes as f64 / self.disk_total_bytes as f64 * 100.0).clamp(0.0, 100.0)
    }

    pub fn mem_used_pct(&self) -> f64 {
        if self.mem_total_bytes == 0 {
            return 0.0;
        }
        (self.mem_used_bytes as f64 / self.mem_total_bytes as f64 * 100.0).clamp(0.0, 100.0)
    }

    pub fn disk_total_bps(&self) -> f64 {
        self.disk_read_bps + self.disk_write_bps
    }
}

#[derive(Clone, Copy, Debug)]
struct PrevProcCounters {
    cpu_ns: u64,
    disk_read: u64,
    disk_write: u64,
}

#[derive(Default)]
struct ProcHistory {
    peak_cpu_pct: f64,
    cpu: VecDeque<f64>,
    mem: VecDeque<f64>,
    disk: VecDeque<f64>,
}

#[derive(Default)]
struct GroupHistory {
    color_slot: usize,
    peak_cpu_pct: f64,
    cpu: VecDeque<f64>,
    mem: VecDeque<f64>,
    power: VecDeque<f64>,
    disk: VecDeque<f64>,
}

/// Stateful system and process-tree telemetry sampler.
pub struct MonitorSampler {
    last_sample: Option<Instant>,
    prev_host_cpu: Option<(u64, u64)>,
    prev_procs: HashMap<u32, PrevProcCounters>,
    proc_history: HashMap<u32, ProcHistory>,
    cpu_history: VecDeque<f64>,
    mem_history: VecDeque<f64>,
    power_history: VecDeque<f64>,
    disk_io_history: VecDeque<f64>,
    group_history: HashMap<u32, GroupHistory>,
    next_color_slot: usize,
    events: VecDeque<MonitorEvent>,
    seen_roots: HashSet<u32>,
    last_spike_at: HashMap<(u32, &'static str), Instant>,
    initialized_events: bool,
}

impl Default for MonitorSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl MonitorSampler {
    pub fn new() -> Self {
        Self {
            last_sample: None,
            prev_host_cpu: None,
            prev_procs: HashMap::new(),
            proc_history: HashMap::new(),
            cpu_history: VecDeque::with_capacity(HISTORY_LEN),
            mem_history: VecDeque::with_capacity(HISTORY_LEN),
            power_history: VecDeque::with_capacity(HISTORY_LEN),
            disk_io_history: VecDeque::with_capacity(HISTORY_LEN),
            group_history: HashMap::new(),
            next_color_slot: 0,
            events: VecDeque::with_capacity(MAX_EVENTS),
            seen_roots: HashSet::new(),
            last_spike_at: HashMap::new(),
            initialized_events: false,
        }
    }

    pub fn sample(&mut self, dev_server_pids: &[u32]) -> MonitorSnapshot {
        let now = Instant::now();
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let clock_str = Local::now().format("%H:%M:%S").to_string();
        let elapsed_secs = self
            .last_sample
            .map(|prev| now.saturating_duration_since(prev).as_secs_f64())
            .unwrap_or(0.0);
        self.last_sample = Some(now);

        let cpu_cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .max(1);

        let host_mem = platform::read_host_memory();
        let disk_space = platform::read_disk_space("/");

        let system_cpu_pct = match platform::read_host_cpu_ticks() {
            Some((busy, total)) => {
                let pct = if let Some((prev_busy, prev_total)) = self.prev_host_cpu {
                    let db = busy.saturating_sub(prev_busy);
                    let dt = total.saturating_sub(prev_total);
                    if dt > 0 {
                        (db as f64 / dt as f64 * 100.0).clamp(0.0, 100.0)
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                self.prev_host_cpu = Some((busy, total));
                pct
            }
            None => 0.0,
        };

        let self_pid = std::process::id();
        let dev_set: HashSet<u32> = dev_server_pids.iter().copied().collect();
        let proc_table = platform::list_processes();

        let mut children_by_ppid: HashMap<u32, Vec<u32>> = HashMap::new();
        for p in proc_table.values() {
            children_by_ppid.entry(p.ppid).or_default().push(p.pid);
        }

        let mut top_roots: Vec<(u32, GroupKind)> = Vec::new();
        let mut claimed: HashSet<u32> = HashSet::new();
        claimed.insert(self_pid);

        let mut direct_children = children_by_ppid
            .get(&self_pid)
            .cloned()
            .unwrap_or_default();
        direct_children.sort_unstable();
        for child_pid in direct_children {
            let kind = if dev_set.contains(&child_pid) {
                GroupKind::DevServer
            } else if let Some(info) = proc_table.get(&child_pid) {
                classify_process_name(&info.name)
            } else {
                GroupKind::Tool
            };
            top_roots.push((child_pid, kind));
            claimed.insert(child_pid);
        }

        for &pid in dev_server_pids {
            if !claimed.contains(&pid) && proc_table.contains_key(&pid) {
                top_roots.push((pid, GroupKind::DevServer));
                claimed.insert(pid);
            }
        }

        let prev_procs = std::mem::take(&mut self.prev_procs);
        let mut next_prev_procs: HashMap<u32, PrevProcCounters> = HashMap::new();
        let mut live_pids: HashSet<u32> = HashSet::new();

        // Helper to sample one PID and update its per-process rolling history.
        let mut sample_pid = |pid: u32,
                              root_pid: u32,
                              color_slot: usize,
                              name: String,
                              ppid: u32,
                              start_sec: u64,
                              proc_history: &mut HashMap<u32, ProcHistory>|
         -> ProcSample {
            live_pids.insert(pid);
            let rusage = platform::read_pid_rusage(pid);
            let threads = platform::read_pid_threads(pid);
            let (cpu_pct, disk_read_bps, disk_write_bps, mem_bytes) = if let Some(r) = rusage {
                next_prev_procs.insert(
                    pid,
                    PrevProcCounters {
                        cpu_ns: r.cpu_ns,
                        disk_read: r.disk_read,
                        disk_write: r.disk_write,
                    },
                );
                let (cpu, rd_bps, wr_bps) = if elapsed_secs > 0.05 {
                    if let Some(prev) = prev_procs.get(&pid) {
                        let d_cpu_ns = r.cpu_ns.saturating_sub(prev.cpu_ns) as f64;
                        let cpu_pct = (d_cpu_ns / (elapsed_secs * 1e9) * 100.0).max(0.0);
                        let rd = r.disk_read.saturating_sub(prev.disk_read) as f64 / elapsed_secs;
                        let wr = r.disk_write.saturating_sub(prev.disk_write) as f64 / elapsed_secs;
                        (cpu_pct, rd.max(0.0), wr.max(0.0))
                    } else {
                        (0.0, 0.0, 0.0)
                    }
                } else {
                    (0.0, 0.0, 0.0)
                };
                (cpu, rd_bps, wr_bps, r.phys_footprint)
            } else {
                (0.0, 0.0, 0.0, 0)
            };

            // Approximate Apple Silicon active core power draw (~3.2W per 100% core + tiny I/O).
            let power_watts = (cpu_pct / 100.0) * 3.2
                + ((disk_read_bps + disk_write_bps) / (100.0 * 1024.0 * 1024.0)) * 0.4;
            let uptime_secs = if start_sec > 0 && now_unix >= start_sec {
                now_unix - start_sec
            } else {
                0
            };

            let ph = proc_history.entry(pid).or_default();
            if cpu_pct > ph.peak_cpu_pct {
                ph.peak_cpu_pct = cpu_pct;
            }
            push_ring(&mut ph.cpu, cpu_pct);
            push_ring(&mut ph.mem, mem_bytes as f64 / (1024.0 * 1024.0));
            push_ring(&mut ph.disk, disk_read_bps + disk_write_bps);
            let cpu_delta_10s = delta_10s(&ph.cpu);

            ProcSample {
                pid,
                ppid,
                root_pid,
                color_slot,
                name,
                cpu_pct,
                peak_cpu_pct: ph.peak_cpu_pct,
                mem_bytes,
                power_watts,
                disk_read_bps,
                disk_write_bps,
                threads,
                uptime_secs,
                cpu_delta_10s,
                cpu_history: ph.cpu.iter().copied().collect(),
                mem_history: ph.mem.iter().copied().collect(),
                disk_history: ph.disk.iter().copied().collect(),
            }
        };

        let mut proc_history = std::mem::take(&mut self.proc_history);
        let mut groups: Vec<AgentGroup> = Vec::new();
        let mut live_root_pids: HashSet<u32> = HashSet::new();

        // 1. Group for Chat itself.
        let self_slot = self.ensure_color_slot(self_pid);
        let (self_name, self_start) = proc_table
            .get(&self_pid)
            .map(|p| (p.name.clone(), p.start_sec))
            .unwrap_or_else(|| ("chat".into(), 0));
        let self_sample = sample_pid(
            self_pid,
            self_pid,
            self_slot,
            self_name,
            0,
            self_start,
            &mut proc_history,
        );
        live_root_pids.insert(self_pid);
        groups.push(self.build_group(
            self_pid,
            "chat".into(),
            GroupKind::App,
            vec![self_sample],
        ));

        // 2. One group per top-level child subtree.
        for (root_pid, kind) in top_roots {
            let slot = self.ensure_color_slot(root_pid);
            let mut subtree_pids = Vec::new();
            let mut stack = vec![root_pid];
            let mut visited = HashSet::new();
            while let Some(pid) = stack.pop() {
                if !visited.insert(pid) {
                    continue;
                }
                subtree_pids.push(pid);
                if let Some(kids) = children_by_ppid.get(&pid) {
                    for &kid in kids {
                        stack.push(kid);
                    }
                }
            }

            let mut samples = Vec::with_capacity(subtree_pids.len());
            for pid in subtree_pids {
                let (name, ppid, start_sec) = proc_table
                    .get(&pid)
                    .map(|p| (p.name.clone(), p.ppid, p.start_sec))
                    .unwrap_or_else(|| (format!("pid {pid}"), root_pid, 0));
                samples.push(sample_pid(
                    pid,
                    root_pid,
                    slot,
                    name,
                    ppid,
                    start_sec,
                    &mut proc_history,
                ));
            }

            let label = proc_table
                .get(&root_pid)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| format!("pid {root_pid}"));
            live_root_pids.insert(root_pid);
            groups.push(self.build_group(root_pid, label, kind, samples));
        }

        proc_history.retain(|pid, _| live_pids.contains(pid));
        self.proc_history = proc_history;
        self.prev_procs = next_prev_procs;
        self.group_history.retain(|pid, _| live_root_pids.contains(pid));

        let total_processes: usize = groups.iter().map(|g| g.process_count).sum();
        let total_agents = groups
            .iter()
            .filter(|g| g.kind != GroupKind::App)
            .count();
        let agents_cpu_raw_pct: f64 = groups.iter().map(|g| g.cpu_pct).sum();
        let agents_cpu_machine_pct = (agents_cpu_raw_pct / cpu_cores as f64).clamp(0.0, 100.0);
        let mem_agents_bytes: u64 = groups.iter().map(|g| g.mem_bytes).sum();
        let power_watts: f64 = groups.iter().map(|g| g.power_watts).sum();
        let disk_read_bps: f64 = groups.iter().map(|g| g.disk_read_bps).sum();
        let disk_write_bps: f64 = groups.iter().map(|g| g.disk_write_bps).sum();

        push_ring(&mut self.cpu_history, agents_cpu_raw_pct);
        push_ring(
            &mut self.mem_history,
            mem_agents_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
        );
        push_ring(&mut self.power_history, power_watts);
        push_ring(&mut self.disk_io_history, disk_read_bps + disk_write_bps);

        // Emit live events (startup, new agents, CPU/RAM/disk spikes).
        if !self.initialized_events {
            self.initialized_events = true;
            for g in &groups {
                self.seen_roots.insert(g.root_pid);
            }
            self.push_event(
                &clock_str,
                EventKind::Info,
                format!("watching {} agents", total_agents.max(1)),
                format!("{} processes", total_processes),
            );
        } else {
            for g in &groups {
                if self.seen_roots.insert(g.root_pid) && g.kind != GroupKind::App {
                    self.push_event(
                        &clock_str,
                        EventKind::Port,
                        g.label.clone(),
                        format!("started · pid {}", g.root_pid),
                    );
                }
                if g.cpu_pct >= 85.0 && self.can_log_spike(now, g.root_pid, "cpu") {
                    self.push_event(
                        &clock_str,
                        EventKind::Spike,
                        g.label.clone(),
                        format!("{} CPU", format_pct(g.cpu_pct)),
                    );
                }
                if g.mem_bytes >= 1024 * 1024 * 1024 && self.can_log_spike(now, g.root_pid, "mem") {
                    self.push_event(
                        &clock_str,
                        EventKind::Spike,
                        g.label.clone(),
                        format!("uses {}", format_bytes_compact(g.mem_bytes)),
                    );
                }
                if g.disk_total_bps() >= 4.0 * 1024.0 * 1024.0
                    && self.can_log_spike(now, g.root_pid, "disk")
                {
                    self.push_event(
                        &clock_str,
                        EventKind::Spike,
                        g.label.clone(),
                        format!("disk {}", format_rate(g.disk_total_bps())),
                    );
                }
            }
            self.seen_roots.retain(|pid| live_root_pids.contains(pid));
        }

        MonitorSnapshot {
            sampled_at: clock_str,
            total_agents,
            total_processes,
            cpu_cores,
            system_cpu_pct,
            agents_cpu_machine_pct,
            agents_cpu_raw_pct,
            mem_total_bytes: host_mem.total_bytes,
            mem_used_bytes: host_mem.used_bytes,
            mem_cached_bytes: host_mem.cached_bytes,
            mem_agents_bytes,
            swap_used_bytes: host_mem.swap_used_bytes,
            pressure: host_mem.pressure,
            power_watts,
            disk_total_bytes: disk_space.total_bytes,
            disk_used_bytes: disk_space.used_bytes,
            disk_avail_bytes: disk_space.avail_bytes,
            disk_read_bps,
            disk_write_bps,
            cpu_history: self.cpu_history.iter().copied().collect(),
            mem_history: self.mem_history.iter().copied().collect(),
            power_history: self.power_history.iter().copied().collect(),
            disk_io_history: self.disk_io_history.iter().copied().collect(),
            groups,
            events: self.events.iter().cloned().collect(),
        }
    }

    fn ensure_color_slot(&mut self, root_pid: u32) -> usize {
        if let Some(entry) = self.group_history.get(&root_pid) {
            return entry.color_slot;
        }
        let slot = self.next_color_slot;
        self.next_color_slot = self.next_color_slot.wrapping_add(1);
        self.group_history.insert(
            root_pid,
            GroupHistory {
                color_slot: slot,
                peak_cpu_pct: 0.0,
                cpu: VecDeque::with_capacity(HISTORY_LEN),
                mem: VecDeque::with_capacity(HISTORY_LEN),
                power: VecDeque::with_capacity(HISTORY_LEN),
                disk: VecDeque::with_capacity(HISTORY_LEN),
            },
        );
        slot
    }

    fn can_log_spike(&mut self, now: Instant, pid: u32, kind: &'static str) -> bool {
        let key = (pid, kind);
        if let Some(last) = self.last_spike_at.get(&key)
            && now.saturating_duration_since(*last).as_secs() < 20
        {
            return false;
        }
        self.last_spike_at.insert(key, now);
        true
    }

    fn push_event(&mut self, time: &str, kind: EventKind, subject: String, detail: String) {
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_back();
        }
        self.events.push_front(MonitorEvent {
            time: time.to_string(),
            kind,
            subject,
            detail,
        });
    }

    fn build_group(
        &mut self,
        root_pid: u32,
        label: String,
        kind: GroupKind,
        children: Vec<ProcSample>,
    ) -> AgentGroup {
        let cpu_pct: f64 = children.iter().map(|c| c.cpu_pct).sum();
        let mem_bytes: u64 = children.iter().map(|c| c.mem_bytes).sum();
        let power_watts: f64 = children.iter().map(|c| c.power_watts).sum();
        let disk_read_bps: f64 = children.iter().map(|c| c.disk_read_bps).sum();
        let disk_write_bps: f64 = children.iter().map(|c| c.disk_write_bps).sum();
        let threads: u32 = children.iter().map(|c| c.threads).sum();
        let uptime_secs = children
            .iter()
            .find(|c| c.pid == root_pid)
            .map(|c| c.uptime_secs)
            .unwrap_or(0);
        let process_count = children.len();

        let slot = self.ensure_color_slot(root_pid);
        let entry = self.group_history.get_mut(&root_pid).unwrap();
        if cpu_pct > entry.peak_cpu_pct {
            entry.peak_cpu_pct = cpu_pct;
        }
        push_ring(&mut entry.cpu, cpu_pct);
        push_ring(&mut entry.mem, mem_bytes as f64 / (1024.0 * 1024.0));
        push_ring(&mut entry.power, power_watts);
        push_ring(&mut entry.disk, disk_read_bps + disk_write_bps);
        let cpu_delta_10s = delta_10s(&entry.cpu);

        AgentGroup {
            root_pid,
            label,
            kind,
            color_slot: slot,
            cpu_pct,
            peak_cpu_pct: entry.peak_cpu_pct,
            mem_bytes,
            power_watts,
            disk_read_bps,
            disk_write_bps,
            threads,
            uptime_secs,
            cpu_delta_10s,
            ports: Vec::new(),
            process_count,
            children,
            cpu_history: entry.cpu.iter().copied().collect(),
            mem_history: entry.mem.iter().copied().collect(),
            power_history: entry.power.iter().copied().collect(),
            disk_history: entry.disk.iter().copied().collect(),
        }
    }
}

fn delta_10s(history: &VecDeque<f64>) -> Option<f64> {
    if history.len() < 4 {
        return None;
    }
    let back = *history.back()?;
    let idx = history.len().saturating_sub(9);
    let earlier = *history.get(idx)?;
    let diff = back - earlier;
    (diff.abs() >= 5.0).then_some(diff)
}

fn push_ring(buf: &mut VecDeque<f64>, val: f64) {
    if buf.len() >= HISTORY_LEN {
        buf.pop_front();
    }
    buf.push_back(val);
}

fn classify_process_name(name: &str) -> GroupKind {
    let lower = name.to_ascii_lowercase();
    if lower.contains("claude")
        || lower.contains("codex")
        || lower.contains("gemini")
        || lower.contains("opencode")
        || lower.contains("agy")
        || lower.contains("agent")
    {
        GroupKind::Agent
    } else if lower == "zsh" || lower == "bash" || lower == "fish" || lower == "sh" || lower == "login" {
        GroupKind::Terminal
    } else if lower.contains("vite")
        || lower.contains("next")
        || lower.contains("uvicorn")
        || lower.contains("bun")
        || lower.contains("cargo")
    {
        GroupKind::DevServer
    } else {
        GroupKind::Tool
    }
}

/// Formats bytes as "7.4 GB", "373 MB", "84 KB", or "0 B".
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * KB;
    const GB: f64 = 1024.0 * MB;
    const TB: f64 = 1024.0 * GB;
    let b = bytes as f64;
    if b >= TB {
        format!("{:.1} TB", b / TB)
    } else if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        if b >= 100.0 * MB {
            format!("{:.0} MB", b / MB)
        } else {
            format!("{:.1} MB", b / MB)
        }
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Compact size for stacked bar legends: "30G", "7.4G", "373M", "84K".
pub fn format_bytes_compact(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * KB;
    const GB: f64 = 1024.0 * MB;
    const TB: f64 = 1024.0 * GB;
    let b = bytes as f64;
    if b >= TB {
        format!("{:.1}T", b / TB)
    } else if b >= 10.0 * GB {
        format!("{:.0}G", b / GB)
    } else if b >= GB {
        format!("{:.1}G", b / GB)
    } else if b >= MB {
        format!("{:.0}M", b / MB)
    } else if b >= KB {
        format!("{:.0}K", b / KB)
    } else {
        format!("{bytes}B")
    }
}

/// Formats throughput in bytes/sec as "4.1 KB/s", "12.4 MB/s", or "0 B/s".
pub fn format_rate(bps: f64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * KB;
    const GB: f64 = 1024.0 * MB;
    let v = bps.max(0.0);
    if v >= GB {
        format!("{:.1} GB/s", v / GB)
    } else if v >= MB {
        format!("{:.1} MB/s", v / MB)
    } else if v >= KB {
        format!("{:.1} KB/s", v / KB)
    } else if v >= 1.0 {
        format!("{:.0} B/s", v)
    } else {
        "0 B/s".into()
    }
}

/// Compact throughput without `/s` for tight inline rows: "16M", "4.1K", "·".
pub fn format_rate_compact(bps: f64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * KB;
    const GB: f64 = 1024.0 * MB;
    let v = bps.max(0.0);
    if v < 1.0 {
        "·".into()
    } else if v >= GB {
        format!("{:.1}G", v / GB)
    } else if v >= 10.0 * MB {
        format!("{:.0}M", v / MB)
    } else if v >= MB {
        format!("{:.1}M", v / MB)
    } else if v >= KB {
        format!("{:.0}K", v / KB)
    } else {
        format!("{:.0}B", v)
    }
}

pub fn format_watts(w: f64) -> String {
    let v = w.max(0.0);
    if v >= 10.0 {
        format!("{:.1} W", v)
    } else if v >= 0.01 {
        format!("{:.2} W", v)
    } else {
        "0.00 W".into()
    }
}

pub fn format_uptime(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

pub fn format_pct(pct: f64) -> String {
    let v = pct.max(0.0);
    if v >= 10.0 || v < 0.05 {
        format!("{:.0}%", v)
    } else {
        format!("{:.1}%", v)
    }
}

#[derive(Clone, Debug, Default)]
struct HostMemory {
    total_bytes: u64,
    used_bytes: u64,
    cached_bytes: u64,
    swap_used_bytes: u64,
    pressure: MemoryPressure,
}

#[derive(Clone, Debug, Default)]
struct DiskSpace {
    total_bytes: u64,
    used_bytes: u64,
    avail_bytes: u64,
}

#[derive(Clone, Debug)]
struct BasicProc {
    pid: u32,
    ppid: u32,
    name: String,
    start_sec: u64,
}

#[derive(Clone, Copy, Debug)]
struct PidRusage {
    cpu_ns: u64,
    phys_footprint: u64,
    disk_read: u64,
    disk_write: u64,
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::mem::{MaybeUninit, size_of};
    use std::sync::OnceLock;

    const HOST_CPU_LOAD_INFO: libc::c_int = 3;
    const HOST_VM_INFO64: libc::c_int = 4;
    const PROC_ALL_PIDS: u32 = 1;
    const CPU_STATE_USER: usize = 0;
    const CPU_STATE_SYSTEM: usize = 1;
    const CPU_STATE_IDLE: usize = 2;
    const CPU_STATE_NICE: usize = 3;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MachTimebaseInfo {
        numer: u32,
        denom: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct XswUsage {
        xsu_total: u64,
        xsu_avail: u64,
        xsu_used: u64,
        xsu_pagesize: u32,
        xsu_encrypted: u8,
        _pad: [u8; 3],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct HostCpuLoadInfo {
        cpu_ticks: [u32; 4],
    }

    unsafe extern "C" {
        fn mach_host_self() -> u32;
        fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
        fn host_statistics(
            host_priv: u32,
            flavor: libc::c_int,
            host_info_out: *mut libc::c_int,
            host_info_out_cnt: *mut u32,
        ) -> i32;
        fn host_statistics64(
            host_priv: u32,
            flavor: libc::c_int,
            host_info_out: *mut libc::c_int,
            host_info_out_cnt: *mut u32,
        ) -> i32;
        fn proc_listpids(
            r#type: u32,
            typeinfo: u32,
            buffer: *mut libc::c_void,
            buffersize: libc::c_int,
        ) -> libc::c_int;
        fn proc_pidinfo(
            pid: libc::c_int,
            flavor: libc::c_int,
            arg: u64,
            buffer: *mut libc::c_void,
            buffersize: libc::c_int,
        ) -> libc::c_int;
        fn proc_pid_rusage(
            pid: libc::c_int,
            flavor: libc::c_int,
            buffer: *mut libc::c_void,
        ) -> libc::c_int;
    }

    fn timebase() -> (u64, u64) {
        static TB: OnceLock<(u64, u64)> = OnceLock::new();
        *TB.get_or_init(|| {
            let mut info = MachTimebaseInfo { numer: 1, denom: 1 };
            unsafe {
                let _ = mach_timebase_info(&mut info);
            }
            (info.numer.max(1) as u64, info.denom.max(1) as u64)
        })
    }

    fn mach_ticks_to_ns(ticks: u64) -> u64 {
        let (numer, denom) = timebase();
        ((ticks as u128 * numer as u128) / denom as u128) as u64
    }

    fn sysctl_u64(name: &str) -> Option<u64> {
        let c = CString::new(name).ok()?;
        let mut val: u64 = 0;
        let mut size = size_of::<u64>();
        let rc = unsafe {
            libc::sysctlbyname(
                c.as_ptr(),
                (&mut val as *mut u64).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        (rc == 0).then_some(val)
    }

    fn sysctl_u32(name: &str) -> Option<u32> {
        let c = CString::new(name).ok()?;
        let mut val: u32 = 0;
        let mut size = size_of::<u32>();
        let rc = unsafe {
            libc::sysctlbyname(
                c.as_ptr(),
                (&mut val as *mut u32).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        (rc == 0).then_some(val)
    }

    pub(super) fn read_host_memory() -> HostMemory {
        let total_bytes = sysctl_u64("hw.memsize").unwrap_or(0);
        let page_size = sysctl_u64("hw.pagesize").unwrap_or(4096);

        let mut used_bytes = 0u64;
        let mut cached_bytes = 0u64;

        unsafe {
            let mut vm = MaybeUninit::<libc::vm_statistics64>::zeroed();
            let mut count = (size_of::<libc::vm_statistics64>() / size_of::<u32>()) as u32;
            let kr = host_statistics64(
                mach_host_self(),
                HOST_VM_INFO64,
                vm.as_mut_ptr().cast(),
                &mut count,
            );
            if kr == 0 {
                let vm = vm.assume_init();
                let app_pages = (vm.internal_page_count as u64)
                    .saturating_sub(vm.purgeable_count as u64);
                let wired_pages = vm.wire_count as u64;
                let compressed_pages = vm.compressor_page_count as u64;
                used_bytes = app_pages
                    .saturating_add(wired_pages)
                    .saturating_add(compressed_pages)
                    .saturating_mul(page_size)
                    .min(total_bytes);
                let cached_pages = (vm.external_page_count as u64)
                    .saturating_add(vm.purgeable_count as u64);
                cached_bytes = cached_pages.saturating_mul(page_size);
            }
        }

        let swap_used_bytes = unsafe {
            let mut xsw = MaybeUninit::<XswUsage>::zeroed();
            let mut size = size_of::<XswUsage>();
            let name = CString::new("vm.swapusage").unwrap();
            let rc = libc::sysctlbyname(
                name.as_ptr(),
                xsw.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            );
            if rc == 0 {
                xsw.assume_init().xsu_used
            } else {
                0
            }
        };

        let pressure = match sysctl_u32("kern.memorystatus_vm_pressure_level").unwrap_or(1) {
            4.. => MemoryPressure::Critical,
            2..=3 => MemoryPressure::Warn,
            _ => MemoryPressure::Normal,
        };

        HostMemory {
            total_bytes,
            used_bytes,
            cached_bytes,
            swap_used_bytes,
            pressure,
        }
    }

    pub(super) fn read_host_cpu_ticks() -> Option<(u64, u64)> {
        unsafe {
            let mut info = HostCpuLoadInfo { cpu_ticks: [0; 4] };
            let mut count = (size_of::<HostCpuLoadInfo>() / size_of::<u32>()) as u32;
            let kr = host_statistics(
                mach_host_self(),
                HOST_CPU_LOAD_INFO,
                (&mut info as *mut HostCpuLoadInfo).cast(),
                &mut count,
            );
            if kr != 0 {
                return None;
            }
            let user = info.cpu_ticks[CPU_STATE_USER] as u64;
            let sys = info.cpu_ticks[CPU_STATE_SYSTEM] as u64;
            let idle = info.cpu_ticks[CPU_STATE_IDLE] as u64;
            let nice = info.cpu_ticks[CPU_STATE_NICE] as u64;
            let busy = user + sys + nice;
            let total = busy + idle;
            Some((busy, total))
        }
    }

    pub(super) fn read_disk_space(path: &str) -> DiskSpace {
        let Ok(c_path) = CString::new(path) else {
            return DiskSpace::default();
        };
        unsafe {
            let mut stat = MaybeUninit::<libc::statvfs>::zeroed();
            if libc::statvfs(c_path.as_ptr(), stat.as_mut_ptr()) != 0 {
                return DiskSpace::default();
            }
            let s = stat.assume_init();
            let block_size = if s.f_frsize > 0 {
                s.f_frsize as u64
            } else {
                s.f_bsize as u64
            };
            let total = (s.f_blocks as u64).saturating_mul(block_size);
            let avail = (s.f_bavail as u64).saturating_mul(block_size);
            let used = total.saturating_sub(avail);
            DiskSpace {
                total_bytes: total,
                used_bytes: used,
                avail_bytes: avail,
            }
        }
    }

    pub(super) fn list_processes() -> HashMap<u32, BasicProc> {
        let mut out = HashMap::new();
        unsafe {
            let bytes = proc_listpids(PROC_ALL_PIDS, 0, std::ptr::null_mut(), 0);
            if bytes <= 0 {
                return out;
            }
            let cap = (bytes as usize / size_of::<libc::c_int>()) + 64;
            let mut pids = vec![0i32; cap];
            let filled = proc_listpids(
                PROC_ALL_PIDS,
                0,
                pids.as_mut_ptr().cast(),
                (pids.len() * size_of::<libc::c_int>()) as libc::c_int,
            );
            if filled <= 0 {
                return out;
            }
            let count = (filled as usize) / size_of::<libc::c_int>();
            let bsd_size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
            for &pid in &pids[..count] {
                if pid <= 0 {
                    continue;
                }
                let mut info = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
                let n = proc_pidinfo(
                    pid,
                    libc::PROC_PIDTBSDINFO,
                    0,
                    info.as_mut_ptr().cast(),
                    bsd_size,
                );
                if n == bsd_size {
                    let info = info.assume_init();
                    let name = CStr::from_ptr(info.pbi_name.as_ptr())
                        .to_string_lossy()
                        .into_owned();
                    let name = if name.is_empty() {
                        CStr::from_ptr(info.pbi_comm.as_ptr())
                            .to_string_lossy()
                            .into_owned()
                    } else {
                        name
                    };
                    out.insert(
                        pid as u32,
                        BasicProc {
                            pid: pid as u32,
                            ppid: info.pbi_ppid,
                            name,
                            start_sec: info.pbi_start_tvsec,
                        },
                    );
                }
            }
        }
        out
    }

    pub(super) fn read_pid_threads(pid: u32) -> u32 {
        unsafe {
            let mut info = MaybeUninit::<libc::proc_taskinfo>::zeroed();
            let size = size_of::<libc::proc_taskinfo>() as libc::c_int;
            let n = proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDTASKINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            );
            if n == size {
                info.assume_init().pti_threadnum.max(0) as u32
            } else {
                0
            }
        }
    }

    pub(super) fn read_pid_rusage(pid: u32) -> Option<PidRusage> {
        unsafe {
            let mut rusage = MaybeUninit::<libc::rusage_info_v4>::zeroed();
            let rc = proc_pid_rusage(
                pid as libc::c_int,
                libc::RUSAGE_INFO_V4,
                rusage.as_mut_ptr().cast(),
            );
            if rc != 0 {
                return None;
            }
            let r = rusage.assume_init();
            let cpu_ticks = r.ri_user_time.saturating_add(r.ri_system_time);
            Some(PidRusage {
                cpu_ns: mach_ticks_to_ns(cpu_ticks),
                phys_footprint: r.ri_phys_footprint,
                disk_read: r.ri_diskio_bytesread,
                disk_write: r.ri_diskio_byteswritten,
            })
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;

    pub(super) fn read_host_memory() -> HostMemory {
        HostMemory::default()
    }

    pub(super) fn read_host_cpu_ticks() -> Option<(u64, u64)> {
        None
    }

    pub(super) fn read_disk_space(_path: &str) -> DiskSpace {
        DiskSpace::default()
    }

    pub(super) fn list_processes() -> HashMap<u32, BasicProc> {
        HashMap::new()
    }

    pub(super) fn read_pid_threads(_pid: u32) -> u32 {
        0
    }

    pub(super) fn read_pid_rusage(_pid: u32) -> Option<PidRusage> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_rates_and_uptime_cleanly() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(84 * 1024), "84 KB");
        assert_eq!(format_bytes(373 * 1024 * 1024), "373 MB");
        assert_eq!(format_bytes((7.4 * 1024.0 * 1024.0 * 1024.0) as u64), "7.4 GB");
        assert_eq!(format_bytes_compact(30 * 1024 * 1024 * 1024), "30G");
        assert_eq!(format_bytes_compact(373 * 1024 * 1024), "373M");
        assert_eq!(format_rate(0.0), "0 B/s");
        assert_eq!(format_rate(4198.4), "4.1 KB/s");
        assert_eq!(format_rate_compact(0.0), "·");
        assert_eq!(format_rate_compact(16.0 * 1024.0 * 1024.0), "16M");
        assert_eq!(format_uptime(45), "45s");
        assert_eq!(format_uptime(69), "1m 09s");
        assert_eq!(format_uptime(14 * 3600 + 51 * 60), "14h 51m");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_sampler_reads_host_and_self_process() {
        let mut sampler = MonitorSampler::new();
        let snap = sampler.sample(&[]);
        assert!(snap.mem_total_bytes > 0, "expected nonzero host RAM");
        assert!(snap.disk_total_bytes > 0, "expected nonzero disk capacity");
        assert!(snap.cpu_cores >= 1);
        assert!(
            snap.groups.iter().any(|g| g.root_pid == std::process::id()),
            "expected current process group in snapshot"
        );
        assert!(!snap.events.is_empty(), "expected initial watching event");
    }
}
