//! Project dev-server runner: auto-detects frontend/backend run configs,
//! manages child process groups with live logs, and probes listening TCP ports
//! so processes started outside Chat are also visible.

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Instant,
};

/// Lines retained per dev server log tab.
pub const DEV_LOG_LINES: usize = 5000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectRole {
    #[default]
    Frontend,
    Backend,
    Custom,
}

impl ProjectRole {
    pub fn label(self) -> &'static str {
        match self {
            Self::Frontend => "Frontend",
            Self::Backend => "Backend",
            Self::Custom => "Custom",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Frontend => Self::Backend,
            Self::Backend => Self::Custom,
            Self::Custom => Self::Frontend,
        }
    }
}

/// Unique identifier for a dev server entry (either a repo's primary server
/// with `name: None`, or an extra/custom named script with `name: Some(...)`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DevServerId {
    pub root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl DevServerId {
    pub fn primary(root: PathBuf) -> Self {
        Self { root, name: None }
    }

    pub fn named(root: PathBuf, name: impl Into<String>) -> Self {
        Self {
            root,
            name: Some(name.into()),
        }
    }

    pub fn is_primary(&self) -> bool {
        self.name.is_none()
    }

    pub fn display_name(&self) -> String {
        let folder = crate::model::folder_name(&self.root);
        match &self.name {
            Some(name) => format!("{folder} · {name}"),
            None => folder,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRunConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub role: ProjectRole,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_port: Option<u16>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub auto_detected: bool,
    #[serde(default)]
    pub from_repo_config: bool,
}

impl ProjectRunConfig {
    /// Effective port: configured override if set, otherwise the detected default.
    pub fn effective_port(&self) -> Option<u16> {
        self.port.or(self.default_port)
    }

    pub fn is_custom_port(&self) -> bool {
        self.port.is_some() && self.port != self.default_port
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalListener {
    pub pid: u32,
    pub command: String,
    pub port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootRuntimeStatus {
    RunningManaged {
        pid: u32,
        port: Option<u16>,
        memory: Option<u64>,
    },
    RunningExternal {
        pid: u32,
        process_name: String,
        port: u16,
    },
    Stopped,
}

pub enum DevServerEvent {
    Output { id: DevServerId, line: String },
    Exited { id: DevServerId, pid: u32, code: Option<i32> },
}

pub struct ManagedDevProcess {
    pub id: DevServerId,
    pub pid: u32,
    pub port: Option<u16>,
    pub command: String,
    pub started_at: Instant,
    pub memory: Option<u64>,
    child: Child,
}

impl ManagedDevProcess {
    pub fn try_wait(&mut self) -> Option<Option<i32>> {
        match self.child.try_wait() {
            Ok(Some(status)) => Some(status.code()),
            Ok(None) => None,
            Err(_) => Some(None),
        }
    }

    pub fn terminate(&mut self) {
        terminate_pid_group(self.pid);
        let deadline = Instant::now() + std::time::Duration::from_millis(250);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        }
        kill_pid_group(self.pid);
        let _ = self.child.wait();
    }
}

impl Drop for ManagedDevProcess {
    fn drop(&mut self) {
        if self.child.try_wait().is_ok_and(|s| s.is_none()) {
            self.terminate();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveCrash {
    pub root: PathBuf,
    pub summary: String,
    pub trace_excerpt: String,
    pub file_hint: Option<PathBuf>,
    pub line_hint: Option<usize>,
    pub at_unix_ms: i64,
}

#[derive(Default)]
pub struct DevServerManager {
    pub managed: HashMap<DevServerId, ManagedDevProcess>,
    pub external_ports: HashMap<u16, ExternalListener>,
    pub logs: HashMap<DevServerId, VecDeque<String>>,
    pub last_error: HashMap<DevServerId, String>,
    pub live_crashes: HashMap<DevServerId, LiveCrash>,
    pub rx: Option<mpsc::Receiver<DevServerEvent>>,
    tx: Option<mpsc::Sender<DevServerEvent>>,
}

impl DevServerManager {
    fn sender(&mut self) -> mpsc::Sender<DevServerEvent> {
        if let Some(tx) = &self.tx {
            return tx.clone();
        }
        let (tx, rx) = mpsc::channel();
        self.tx = Some(tx.clone());
        self.rx = Some(rx);
        tx
    }

    pub fn push_log(&mut self, id: &DevServerId, line: &str) {
        let stamp = chrono::Local::now().format("%H:%M:%S%.3f");
        let lines = self.logs.entry(id.clone()).or_default();
        let mut detected: Option<(String, Option<PathBuf>, Option<usize>)> = None;
        for part in line.lines() {
            lines.push_back(format!("{stamp}  {part}"));
            if let Some(hit) = detect_crash_in_line(&id.root, part) {
                detected = Some(hit);
            }
        }
        while lines.len() > DEV_LOG_LINES {
            lines.pop_front();
        }
        if let Some((summary, file_hint, line_hint)) = detected {
            let skip = lines.len().saturating_sub(15);
            let trace_excerpt = lines.iter().skip(skip).cloned().collect::<Vec<_>>().join("\n");
            self.live_crashes.insert(
                id.clone(),
                LiveCrash {
                    root: id.root.clone(),
                    summary,
                    trace_excerpt,
                    file_hint,
                    line_hint,
                    at_unix_ms: chrono::Utc::now().timestamp_millis(),
                },
            );
        }
    }

    pub fn dismiss_crash(&mut self, root: &Path) {
        self.live_crashes.retain(|id, _| id.root != root);
    }

    pub fn latest_crash_for_root(&self, root: &Path) -> Option<&LiveCrash> {
        self.live_crashes
            .iter()
            .filter(|(id, _)| id.root == root)
            .map(|(_, crash)| crash)
            .max_by_key(|crash| crash.at_unix_ms)
    }

    pub fn status_for(
        &self,
        id: &DevServerId,
        config: Option<&ProjectRunConfig>,
    ) -> RootRuntimeStatus {
        if let Some(proc) = self.managed.get(id) {
            return RootRuntimeStatus::RunningManaged {
                pid: proc.pid,
                port: proc.port,
                memory: proc.memory,
            };
        }
        if let Some(port) = config.and_then(ProjectRunConfig::effective_port)
            && let Some(ext) = self.external_ports.get(&port)
        {
            return RootRuntimeStatus::RunningExternal {
                pid: ext.pid,
                process_name: ext.command.clone(),
                port,
            };
        }
        RootRuntimeStatus::Stopped
    }

    pub fn running_pids(&self) -> Vec<u32> {
        let mut pids: Vec<u32> = self.managed.values().map(|p| p.pid).collect();
        for ext in self.external_ports.values() {
            if !pids.contains(&ext.pid) {
                pids.push(ext.pid);
            }
        }
        pids
    }

    pub fn start(&mut self, id: &DevServerId, config: &ProjectRunConfig) -> Result<u32, String> {
        if self.managed.contains_key(id) {
            return Err("Already running".to_string());
        }
        let cmd_text = config.command.trim();
        if cmd_text.is_empty() {
            return Err("No run command configured".to_string());
        }
        let (shell_cmd, envs) = build_launch_command(config);
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-lc")
            .arg(&shell_cmd)
            .current_dir(&id.root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        let mut child = cmd.spawn().map_err(|e| format!("Failed to start: {e}"))?;
        let pid = child.id();
        let tx = self.sender();

        if let Some(stdout) = child.stdout.take() {
            spawn_pipe_reader(stdout, id.clone(), tx.clone());
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_pipe_reader(stderr, id.clone(), tx);
        }

        self.last_error.remove(id);
        self.live_crashes.remove(id);
        self.push_log(id, &format!("$ {shell_cmd} (pid {pid})"));
        self.managed.insert(
            id.clone(),
            ManagedDevProcess {
                id: id.clone(),
                pid,
                port: config.effective_port(),
                command: shell_cmd,
                started_at: Instant::now(),
                memory: None,
                child,
            },
        );
        Ok(pid)
    }

    pub fn stop(&mut self, id: &DevServerId) -> bool {
        let Some(mut proc) = self.managed.remove(id) else {
            return false;
        };
        let pid = proc.pid;
        proc.terminate();
        self.push_log(id, &format!("Stopped process (pid {pid})"));
        true
    }

    pub fn stop_all(&mut self) {
        let ids: Vec<DevServerId> = self.managed.keys().cloned().collect();
        for id in ids {
            self.stop(&id);
        }
    }
}

fn spawn_pipe_reader<R: std::io::Read + Send + 'static>(
    reader: R,
    id: DevServerId,
    tx: mpsc::Sender<DevServerEvent>,
) {
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader};
        let buf = BufReader::new(reader);
        for line in buf.lines().map_while(Result::ok) {
            if tx
                .send(DevServerEvent::Output {
                    id: id.clone(),
                    line,
                })
                .is_err()
            {
                break;
            }
        }
    });
}

/// Send SIGTERM to an entire process group (`-pid`), or to `pid` directly.
pub fn terminate_pid_group(pid: u32) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &format!("-{pid}")])
            .status();
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
    }
}

/// Send SIGKILL to an entire process group (`-pid`), or to `pid` directly.
pub fn kill_pid_group(pid: u32) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .status();
        let _ = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
    }
}

/// Send SIGTERM to an external process by PID.
pub fn stop_external_pid(pid: u32) -> bool {
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// Probe listening TCP ports via `lsof` so Chat knows about processes started outside Chat.
pub fn probe_listening_ports(ports: &[u16]) -> HashMap<u16, ExternalListener> {
    if ports.is_empty() {
        return HashMap::new();
    }
    let port_list = ports
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let Ok(out) = Command::new("lsof")
        .args(["-nP", &format!("-iTCP:{port_list}"), "-sTCP:LISTEN", "-F", "pcn"])
        .output()
    else {
        return HashMap::new();
    };
    parse_lsof_listeners(&String::from_utf8_lossy(&out.stdout))
}

pub fn parse_lsof_listeners(stdout: &str) -> HashMap<u16, ExternalListener> {
    let mut map = HashMap::new();
    let mut cur_pid: Option<u32> = None;
    let mut cur_cmd: Option<String> = None;

    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix('p') {
            cur_pid = rest.trim().parse::<u32>().ok();
            cur_cmd = None;
        } else if let Some(rest) = line.strip_prefix('c') {
            cur_cmd = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix('n') {
            if let Some(port_str) = rest.rsplit(':').next()
                && let Ok(port) = port_str.trim().parse::<u16>()
                && let Some(pid) = cur_pid
            {
                map.entry(port).or_insert_with(|| ExternalListener {
                    pid,
                    command: cur_cmd.clone().unwrap_or_else(|| "process".to_string()),
                    port,
                });
            }
        }
    }
    map
}

#[derive(Deserialize)]
struct RepoScriptEntry {
    name: String,
    #[serde(default)]
    role: Option<ProjectRole>,
    command: String,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RepoRunFile {
    #[serde(default)]
    role: Option<ProjectRole>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    scripts: Vec<RepoScriptEntry>,
}

fn detect_package_manager(root: &Path) -> &'static str {
    if root.join("bun.lockb").exists() || root.join("bun.lock").exists() {
        "bun"
    } else if root.join("pnpm-lock.yaml").exists() {
        "pnpm"
    } else if root.join("yarn.lock").exists() {
        "yarn"
    } else {
        "npm"
    }
}

fn infer_script_role(name: &str) -> ProjectRole {
    let lower = name.to_ascii_lowercase();
    if lower.contains("both") || lower.contains("all") || lower.contains("full") {
        ProjectRole::Custom
    } else if lower.contains("back") || lower.contains("api") || lower.contains("server") {
        ProjectRole::Backend
    } else if lower.contains("front") || lower.contains("web") || lower.contains("client") {
        ProjectRole::Frontend
    } else {
        ProjectRole::Custom
    }
}

fn format_pm_run_command(pm: &str, script: &str) -> String {
    if pm == "npm" && script == "start" {
        "npm start".to_string()
    } else {
        format!("{pm} run {script}")
    }
}

/// Auto-detect how to start a project root (`.chat/run.json`, `package.json`, `Cargo.toml`, `go.mod`, Python).
pub fn detect_run_config(root: &Path) -> Option<ProjectRunConfig> {
    // 1. Explicit `.chat/run.json`
    let run_file = root.join(".chat/run.json");
    if let Ok(raw) = std::fs::read_to_string(&run_file)
        && let Ok(parsed) = serde_json::from_str::<RepoRunFile>(&raw)
        && let Some(command) = parsed.command.filter(|c| !c.trim().is_empty())
    {
        return Some(ProjectRunConfig {
            name: None,
            role: parsed.role.unwrap_or(ProjectRole::Frontend),
            command,
            port: parsed.port,
            default_port: parsed.port,
            env: parsed.env,
            auto_detected: true,
            from_repo_config: true,
        });
    }

    // 2. Node / Frontend / JS Backend (`package.json`)
    if let Ok(raw) = std::fs::read_to_string(root.join("package.json"))
        && let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw)
    {
        let pm = detect_package_manager(root);
        let scripts = json.get("scripts").and_then(|s| s.as_object());
        let script_name = scripts.and_then(|map| {
            ["dev", "start", "serve", "preview"]
                .into_iter()
                .find(|k| map.contains_key(*k))
        });

        if let Some(script) = script_name {
            let script_body = scripts
                .and_then(|m| m.get(script))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let has_dep = |name: &str| -> bool {
                ["dependencies", "devDependencies"].iter().any(|sec| {
                    json.get(*sec)
                        .and_then(|d| d.as_object())
                        .is_some_and(|m| m.contains_key(name))
                })
            };
            let is_backend = (has_dep("express")
                || has_dep("fastify")
                || has_dep("hono")
                || has_dep("@nestjs/core")
                || has_dep("koa"))
                && !has_dep("vite")
                && !has_dep("next")
                && !has_dep("react-scripts")
                && !has_dep("astro")
                && !has_dep("@sveltejs/kit");

            let default_port = if let Some(p) = extract_port_from_script(script_body) {
                Some(p)
            } else if has_dep("vite") || script_body.contains("vite") || has_dep("@sveltejs/kit") {
                Some(5173)
            } else if has_dep("astro") || script_body.contains("astro") {
                Some(4321)
            } else if has_dep("@angular/core") || script_body.contains("ng serve") {
                Some(4200)
            } else if has_dep("wrangler") || script_body.contains("wrangler") {
                Some(8787)
            } else if is_backend {
                Some(3001)
            } else {
                Some(3000)
            };

            let command = format_pm_run_command(pm, script);

            return Some(ProjectRunConfig {
                name: None,
                role: if is_backend {
                    ProjectRole::Backend
                } else {
                    ProjectRole::Frontend
                },
                command,
                port: None,
                default_port,
                env: BTreeMap::new(),
                auto_detected: true,
                from_repo_config: false,
            });
        }
    }

    // 3. Rust (`Cargo.toml`)
    if root.join("Cargo.toml").exists() {
        return Some(ProjectRunConfig {
            name: None,
            role: ProjectRole::Backend,
            command: "cargo run".to_string(),
            port: None,
            default_port: Some(8080),
            env: BTreeMap::new(),
            auto_detected: true,
            from_repo_config: false,
        });
    }

    // 4. Go (`go.mod`)
    if root.join("go.mod").exists() {
        return Some(ProjectRunConfig {
            name: None,
            role: ProjectRole::Backend,
            command: "go run .".to_string(),
            port: None,
            default_port: Some(8080),
            env: BTreeMap::new(),
            auto_detected: true,
            from_repo_config: false,
        });
    }

    // 5. Python (`manage.py`, `pyproject.toml`, `requirements.txt`)
    if root.join("manage.py").exists() {
        return Some(ProjectRunConfig {
            name: None,
            role: ProjectRole::Backend,
            command: "python3 manage.py runserver".to_string(),
            port: None,
            default_port: Some(8000),
            env: BTreeMap::new(),
            auto_detected: true,
            from_repo_config: false,
        });
    }
    if root.join("pyproject.toml").exists() || root.join("requirements.txt").exists() {
        let py_deps = [
            std::fs::read_to_string(root.join("pyproject.toml")).unwrap_or_default(),
            std::fs::read_to_string(root.join("requirements.txt")).unwrap_or_default(),
        ]
        .join("\n")
        .to_lowercase();
        if py_deps.contains("fastapi") || py_deps.contains("uvicorn") {
            return Some(ProjectRunConfig {
                name: None,
                role: ProjectRole::Backend,
                command: "uvicorn main:app --reload".to_string(),
                port: None,
                default_port: Some(8000),
                env: BTreeMap::new(),
                auto_detected: true,
                from_repo_config: false,
            });
        }
        if py_deps.contains("flask") {
            return Some(ProjectRunConfig {
                name: None,
                role: ProjectRole::Backend,
                command: "flask run".to_string(),
                port: None,
                default_port: Some(5000),
                env: BTreeMap::new(),
                auto_detected: true,
                from_repo_config: false,
            });
        }
    }

    None
}

/// Auto-detect extra named scripts from `.chat/run.json` (`scripts` array) and
/// `package.json` (`runway.scripts` or `scripts` matching `dev:*`, `start:*`, `serve:*`).
pub fn detect_extra_scripts(
    root: &Path,
    primary: Option<&ProjectRunConfig>,
) -> Vec<ProjectRunConfig> {
    let mut out = Vec::new();
    let mut seen_names = std::collections::HashSet::new();
    let primary_cmd = primary.map(|c| c.command.trim());

    let push_unique = |out: &mut Vec<ProjectRunConfig>,
                       seen: &mut std::collections::HashSet<String>,
                       cfg: ProjectRunConfig| {
        let Some(name) = cfg.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) else {
            return;
        };
        if cfg.command.trim().is_empty() {
            return;
        }
        if primary_cmd.is_some_and(|pc| pc == cfg.command.trim()) {
            return;
        }
        if seen.insert(name.to_string()) {
            out.push(cfg);
        }
    };

    // 1. Explicit `.chat/run.json` `scripts` array
    let run_file = root.join(".chat/run.json");
    if let Ok(raw) = std::fs::read_to_string(&run_file)
        && let Ok(parsed) = serde_json::from_str::<RepoRunFile>(&raw)
    {
        for entry in parsed.scripts {
            let name = entry.name.trim().to_string();
            let role = entry.role.unwrap_or_else(|| infer_script_role(&name));
            push_unique(
                &mut out,
                &mut seen_names,
                ProjectRunConfig {
                    name: Some(name),
                    role,
                    command: entry.command.trim().to_string(),
                    port: entry.port,
                    default_port: entry.port,
                    env: entry.env,
                    auto_detected: true,
                    from_repo_config: true,
                },
            );
        }
    }

    // 2. `package.json`: `runway.scripts` and `dev:*` / `start:*` / `serve:*`
    if let Ok(raw) = std::fs::read_to_string(root.join("package.json"))
        && let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw)
    {
        let pm = detect_package_manager(root);
        let pkg_scripts = json.get("scripts").and_then(|s| s.as_object());

        if let Some(runway_scripts) = json.get("runway").and_then(|r| r.get("scripts")) {
            match runway_scripts {
                serde_json::Value::Array(items) => {
                    for item in items {
                        if let Some(name) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            let body = pkg_scripts
                                .and_then(|m| m.get(name))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            push_unique(
                                &mut out,
                                &mut seen_names,
                                ProjectRunConfig {
                                    name: Some(name.to_string()),
                                    role: infer_script_role(name),
                                    command: format_pm_run_command(pm, name),
                                    port: None,
                                    default_port: extract_port_from_script(body),
                                    env: BTreeMap::new(),
                                    auto_detected: true,
                                    from_repo_config: false,
                                },
                            );
                        }
                    }
                }
                serde_json::Value::Object(map) => {
                    for (name, val) in map {
                        let (cmd, port) = match val {
                            serde_json::Value::String(s) => {
                                let port = extract_port_from_script(s);
                                let cmd = if pkg_scripts.is_some_and(|m| m.contains_key(name)) {
                                    format_pm_run_command(pm, name)
                                } else {
                                    s.trim().to_string()
                                };
                                (cmd, port)
                            }
                            serde_json::Value::Object(obj) => {
                                let cmd = obj
                                    .get("command")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.trim().to_string())
                                    .unwrap_or_else(|| format_pm_run_command(pm, name));
                                let port = obj
                                    .get("port")
                                    .and_then(|v| v.as_u64())
                                    .and_then(|p| u16::try_from(p).ok());
                                (cmd, port)
                            }
                            _ => {
                                if pkg_scripts.is_some_and(|m| m.contains_key(name)) {
                                    let body = pkg_scripts
                                        .and_then(|m| m.get(name))
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    (format_pm_run_command(pm, name), extract_port_from_script(body))
                                } else {
                                    continue;
                                }
                            }
                        };
                        push_unique(
                            &mut out,
                            &mut seen_names,
                            ProjectRunConfig {
                                name: Some(name.clone()),
                                role: infer_script_role(name),
                                command: cmd,
                                port,
                                default_port: port,
                                env: BTreeMap::new(),
                                auto_detected: true,
                                from_repo_config: false,
                            },
                        );
                    }
                }
                _ => {}
            }
        }

        if let Some(scripts) = pkg_scripts {
            for (name, val) in scripts {
                if name.starts_with("dev:")
                    || name.starts_with("start:")
                    || name.starts_with("serve:")
                {
                    let body = val.as_str().unwrap_or("");
                    push_unique(
                        &mut out,
                        &mut seen_names,
                        ProjectRunConfig {
                            name: Some(name.clone()),
                            role: infer_script_role(name),
                            command: format_pm_run_command(pm, name),
                            port: None,
                            default_port: extract_port_from_script(body),
                            env: BTreeMap::new(),
                            auto_detected: true,
                            from_repo_config: false,
                        },
                    );
                }
            }
        }
    }

    out
}

fn extract_port_from_script(script: &str) -> Option<u16> {
    let tokens: Vec<&str> = script.split_whitespace().collect();
    for (i, tok) in tokens.iter().enumerate() {
        if (*tok == "--port" || *tok == "-p")
            && let Some(next) = tokens.get(i + 1)
            && let Ok(p) = next.parse::<u16>()
        {
            return Some(p);
        }
        if let Some(rest) = tok.strip_prefix("--port=").or_else(|| tok.strip_prefix("PORT="))
            && let Ok(p) = rest.parse::<u16>()
        {
            return Some(p);
        }
    }
    None
}

/// Build the shell command and environment variables for launching `config`,
/// injecting `PORT` and CLI port flags when a custom port is configured.
pub fn build_launch_command(config: &ProjectRunConfig) -> (String, Vec<(String, String)>) {
    let mut cmd = config.command.trim().to_string();
    let mut envs: Vec<(String, String)> = config
        .env
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    if let Some(port) = config.effective_port() {
        envs.push(("PORT".to_string(), port.to_string()));
        let has_port_flag = cmd.contains("--port") || cmd.contains(" -p ") || cmd.ends_with(" -p");
        if config.is_custom_port() && !has_port_flag {
            if cmd.contains("vite") || cmd.contains("astro") || cmd.contains("uvicorn") || cmd.contains("flask") {
                cmd = format!("{cmd} --port {port}");
            } else if cmd.contains("runserver") {
                cmd = format!("{cmd} 0.0.0.0:{port}");
            } else if cmd.contains("next") {
                cmd = format!("{cmd} -p {port}");
            } else if cmd.starts_with("npm run ") {
                cmd = format!("{cmd} -- --port {port}");
            } else if cmd.starts_with("bun run ") || cmd.starts_with("pnpm run ") || cmd.starts_with("yarn run ") {
                cmd = format!("{cmd} --port {port}");
            }
        }
    }

    (cmd, envs)
}

const CRASH_SIGNATURES: &[&str] = &[
    "panic!",
    "panicked at",
    "TypeError:",
    "SyntaxError:",
    "ReferenceError:",
    "UnhandledRejection",
    "HTTP 500",
    "500 Internal Server Error",
    "Traceback (most recent call last)",
    "error[E",
    "Build failed",
];

fn is_crash_line(trimmed: &str) -> bool {
    if CRASH_SIGNATURES.iter().any(|sig| trimmed.contains(sig)) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("info")
        || lower.starts_with("[info]")
        || lower.starts_with("debug")
        || lower.starts_with("[debug]")
    {
        return false;
    }
    trimmed.starts_with("Error:") || trimmed.contains(" Error:")
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for ch in chars.by_ref() {
                if ch.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn extract_path_line(root: &Path, text: &str) -> (Option<PathBuf>, Option<usize>) {
    let Ok(canon_root) = std::fs::canonicalize(root) else {
        return (None, None);
    };
    for raw in text.split(|c: char| {
        c.is_whitespace() || matches!(c, '\'' | '"' | ';' | '[' | ']' | '<' | '>')
    }) {
        let token = raw
            .trim_start_matches('(')
            .strip_prefix("file://")
            .unwrap_or_else(|| raw.trim_start_matches('('));
        if token.is_empty()
            || token.starts_with("http://")
            || token.starts_with("https://")
            || token.starts_with("ws://")
            || token.starts_with("wss://")
        {
            continue;
        }
        // Format: file.tsx(12,5)
        let (path_part, line_no) = if let Some((p, rest)) = token.split_once('(')
            && let Some(line_str) = rest.split([',', ')']).next()
            && let Ok(n) = line_str.parse::<usize>()
        {
            (p, n)
        } else {
            let trimmed = token.trim_end_matches([')', ':', ',']);
            let mut parts = trimmed.split(':');
            let Some(p) = parts.next() else {
                continue;
            };
            let Some(line_part) = parts.next() else {
                continue;
            };
            let Ok(n) = line_part.parse::<usize>() else {
                continue;
            };
            (p, n)
        };
        if line_no == 0 {
            continue;
        }
        // Require a file extension with at least one letter so IP:port or HH:MM:SS are ignored.
        let Some(ext) = Path::new(path_part).extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !ext.chars().any(|c| c.is_ascii_alphabetic()) {
            continue;
        }
        let p = Path::new(path_part);
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        };
        if let Ok(canon_target) = std::fs::canonicalize(&resolved)
            && canon_target.starts_with(&canon_root)
        {
            return (Some(canon_target), Some(line_no));
        }
    }
    (None, None)
}

/// Detect a runtime crash or build error signature in a dev-server output line
/// and extract `(summary, file_hint, line_hint)` when a `path:line` pattern is present.
pub fn detect_crash_in_line(
    root: &Path,
    line: &str,
) -> Option<(String, Option<PathBuf>, Option<usize>)> {
    let clean = strip_ansi(line);
    let trimmed = clean.trim();
    if trimmed.is_empty() || !is_crash_line(trimmed) {
        return None;
    }
    let summary: String = trimmed.chars().take(180).collect();
    let (file_hint, line_hint) = extract_path_line(root, trimmed);
    Some((summary, file_hint, line_hint))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_lsof_extracts_pid_command_and_port() {
        let sample = "p1234\ncnode\nn*:5174\np5678\nccargo-watch\nn127.0.0.1:8080\n";
        let map = parse_lsof_listeners(sample);
        assert_eq!(
            map.get(&5174),
            Some(&ExternalListener {
                pid: 1234,
                command: "node".into(),
                port: 5174,
            })
        );
        assert_eq!(
            map.get(&8080),
            Some(&ExternalListener {
                pid: 5678,
                command: "cargo-watch".into(),
                port: 8080,
            })
        );
    }

    #[test]
    fn build_launch_injects_port_env_and_custom_flag() {
        let cfg = ProjectRunConfig {
            name: None,
            role: ProjectRole::Frontend,
            command: "bun run dev".into(),
            port: Some(5174),
            default_port: Some(5173),
            env: BTreeMap::new(),
            auto_detected: true,
            from_repo_config: false,
        };
        let (cmd, envs) = build_launch_command(&cfg);
        assert_eq!(cmd, "bun run dev --port 5174");
        assert!(envs.iter().any(|(k, v)| k == "PORT" && v == "5174"));

        let default_cfg = ProjectRunConfig {
            port: None,
            ..cfg
        };
        let (cmd2, envs2) = build_launch_command(&default_cfg);
        assert_eq!(cmd2, "bun run dev");
        assert!(envs2.iter().any(|(k, v)| k == "PORT" && v == "5173"));
    }

    #[test]
    fn detect_run_config_reads_package_json_and_cargo() {
        let dir = std::env::temp_dir().join(format!("chat-detect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(
            dir.join("package.json"),
            r#"{"scripts":{"dev":"vite"},"devDependencies":{"vite":"^6.0.0"}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("bun.lock"), "").unwrap();

        let cfg = detect_run_config(&dir).unwrap();
        assert_eq!(cfg.role, ProjectRole::Frontend);
        assert_eq!(cfg.command, "bun run dev");
        assert_eq!(cfg.default_port, Some(5173));
        assert_eq!(cfg.effective_port(), Some(5173));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_for_reports_stopped_and_external() {
        let mut mgr = DevServerManager::default();
        let id = DevServerId::primary(PathBuf::from("/tmp/example-app"));
        let cfg = ProjectRunConfig {
            name: None,
            role: ProjectRole::Frontend,
            command: "npm run dev".into(),
            port: None,
            default_port: Some(5173),
            env: BTreeMap::new(),
            auto_detected: true,
            from_repo_config: false,
        };

        assert_eq!(mgr.status_for(&id, Some(&cfg)), RootRuntimeStatus::Stopped);

        mgr.external_ports.insert(
            5173,
            ExternalListener {
                pid: 4242,
                command: "vite".into(),
                port: 5173,
            },
        );
        assert_eq!(
            mgr.status_for(&id, Some(&cfg)),
            RootRuntimeStatus::RunningExternal {
                pid: 4242,
                process_name: "vite".into(),
                port: 5173,
            }
        );
    }

    #[test]
    fn build_launch_handles_npm_and_next_custom_ports() {
        let npm_cfg = ProjectRunConfig {
            name: None,
            role: ProjectRole::Frontend,
            command: "npm run dev".into(),
            port: Some(4000),
            default_port: Some(3000),
            env: BTreeMap::new(),
            auto_detected: true,
            from_repo_config: false,
        };
        let (cmd, envs) = build_launch_command(&npm_cfg);
        assert_eq!(cmd, "npm run dev -- --port 4000");
        assert!(envs.iter().any(|(k, v)| k == "PORT" && v == "4000"));

        let next_cfg = ProjectRunConfig {
            name: None,
            role: ProjectRole::Frontend,
            command: "npx next dev".into(),
            port: Some(3005),
            default_port: Some(3000),
            env: BTreeMap::new(),
            auto_detected: false,
            from_repo_config: false,
        };
        let (cmd2, _) = build_launch_command(&next_cfg);
        assert_eq!(cmd2, "npx next dev -p 3005");
    }

    #[test]
    fn parse_lsof_handles_ipv6_and_ignores_incomplete_entries() {
        let sample = "cnode\nn*:9999\np777\ncbun\nn[::1]:3000\np888\nccargo\nn127.0.0.1:3000\n";
        let map = parse_lsof_listeners(sample);
        assert!(!map.contains_key(&9999));
        assert_eq!(
            map.get(&3000),
            Some(&ExternalListener {
                pid: 777,
                command: "bun".into(),
                port: 3000,
            })
        );
    }

    #[test]
    fn detect_crash_in_line_matches_rust_panic_js_typeerror_http_500_and_ignores_info() {
        let dir = std::env::temp_dir().join(format!("chat-crash-detect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.join("src/App.tsx"), "export function App() {}\n").unwrap();
        let canon_root = std::fs::canonicalize(&dir).unwrap();

        let panic_line = "thread 'main' panicked at src/main.rs:42:5: index out of bounds";
        let (summary, file, line) = detect_crash_in_line(&dir, panic_line).expect("rust panic");
        assert!(summary.contains("panicked at"));
        assert_eq!(file, Some(canon_root.join("src/main.rs")));
        assert_eq!(line, Some(42));

        let js_line = format!(
            "TypeError: Cannot read properties of undefined at {}/src/App.tsx:15:23",
            dir.display()
        );
        let (summary, file, line) = detect_crash_in_line(&dir, &js_line).expect("js typeerror");
        assert!(summary.contains("TypeError:"));
        assert_eq!(file, Some(canon_root.join("src/App.tsx")));
        assert_eq!(line, Some(15));

        let ts_paren_line = "Error: TS2322 at src/App.tsx(12,5): Type 'string' is not assignable";
        let (_, file, line) = detect_crash_in_line(&dir, ts_paren_line).expect("ts paren");
        assert_eq!(file, Some(canon_root.join("src/App.tsx")));
        assert_eq!(line, Some(12));

        // Path traversal outside root must be rejected.
        let escape_line = "Error: leak at ../../etc/passwd:1:1";
        let (_, file, line) = detect_crash_in_line(&dir, escape_line).expect("error matched");
        assert_eq!(file, None);
        assert_eq!(line, None);

        let http_line = "GET /api/users -> HTTP 500 Internal Server Error";
        let (summary, file, line) = detect_crash_in_line(&dir, http_line).expect("http 500");
        assert!(summary.contains("HTTP 500"));
        assert_eq!(file, None);
        assert_eq!(line, None);

        let info_line = "Server listening on http://localhost:3000 (12:34:56)";
        assert_eq!(detect_crash_in_line(&dir, info_line), None);
        assert_eq!(detect_crash_in_line(&dir, "[INFO] Error: 0 errors found"), None);
        assert_eq!(detect_crash_in_line(&dir, "onError: handler registered"), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn push_log_records_and_dismisses_live_crash() {
        let dir = std::env::temp_dir().join(format!("chat-live-crash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/server.ts"), "console.log('hi');\n").unwrap();
        let canon_root = std::fs::canonicalize(&dir).unwrap();

        let mut mgr = DevServerManager::default();
        let id = DevServerId::primary(dir.clone());
        mgr.push_log(&id, "starting server...");
        mgr.push_log(&id, "Error: boom at src/server.ts:99:1");
        let crash = mgr.live_crashes.get(&id).expect("crash recorded");
        assert_eq!(crash.file_hint, Some(canon_root.join("src/server.ts")));
        assert_eq!(crash.line_hint, Some(99));
        assert!(crash.trace_excerpt.contains("starting server..."));
        assert!(crash.trace_excerpt.contains("Error: boom"));

        mgr.dismiss_crash(&dir);
        assert!(!mgr.live_crashes.contains_key(&id));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_run_config_marks_from_repo_config() {
        let dir = std::env::temp_dir().join(format!("chat-repo-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".chat")).unwrap();
        std::fs::write(
            dir.join(".chat/run.json"),
            r#"{"role":"backend","command":"cargo run","port":9090}"#,
        )
        .unwrap();

        let cfg = detect_run_config(&dir).unwrap();
        assert!(cfg.from_repo_config);
        assert_eq!(cfg.role, ProjectRole::Backend);
        assert_eq!(cfg.effective_port(), Some(9090));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_extra_scripts_reads_runway_dev_colon_and_repo_run_json() {
        let dir = std::env::temp_dir().join(format!("chat-extra-scripts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".chat")).unwrap();
        std::fs::write(dir.join("pnpm-lock.yaml"), "").unwrap();
        std::fs::write(
            dir.join("package.json"),
            r#"{
                "scripts": {
                    "dev": "vite",
                    "dev:both": "node dev-both.mjs",
                    "dev:api": "node api.mjs --port 4000",
                    "build": "vite build"
                },
                "runway": {
                    "scripts": {
                        "dev:both": "node dev-both.mjs"
                    }
                }
            }"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(".chat/run.json"),
            r#"{
                "scripts": [
                    { "name": "fullstack", "command": "pnpm run dev:both", "port": 3000 }
                ]
            }"#,
        )
        .unwrap();

        let primary = detect_run_config(&dir);
        let extras = detect_extra_scripts(&dir, primary.as_ref());
        let names: Vec<&str> = extras
            .iter()
            .filter_map(|c| c.name.as_deref())
            .collect();
        assert!(names.contains(&"fullstack"));
        assert!(names.contains(&"dev:both"));
        assert!(names.contains(&"dev:api"));
        assert!(!names.contains(&"build"));
        assert_eq!(names.iter().filter(|n| **n == "dev:both").count(), 1);

        let api = extras
            .iter()
            .find(|c| c.name.as_deref() == Some("dev:api"))
            .unwrap();
        assert_eq!(api.role, ProjectRole::Backend);
        assert_eq!(api.default_port, Some(4000));
        assert_eq!(api.command, "pnpm run dev:api");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
