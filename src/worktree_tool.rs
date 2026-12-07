//! Tools the agent can call to tell the app about its thread: which Git
//! worktree it is working in for a project folder (`set_worktree`), and what
//! the thread is called (`set_title`). The agent starts this binary again as a
//! stdio MCP server (`chat --worktree-tool …`); a call is checked and passed to
//! the running app over a Unix socket, so the Changes page and the thread list
//! can follow the thread.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{OnceLock, mpsc::SyncSender},
    time::Duration,
};

/// The flag that starts the binary as the tool server instead of the app.
pub const FLAG: &str = "--worktree-tool";
const TOOL: &str = "set_worktree";
const TITLE_TOOL: &str = "set_title";
const PROTOTYPE_CREATE_TOOL: &str = "prototype_create";
const PROTOTYPE_OPEN_TOOL: &str = "prototype_open";
const SPAWN_SUBTASK_TOOL: &str = "spawn_subtask";
const STATUS_SUBTASK_TOOL: &str = "status_subtask";
const COLLECT_SUBTASK_TOOL: &str = "collect_subtask";
/// Longer titles are cut here; the thread list shows far less anyway.
const TITLE_LIMIT: usize = 120;

/// A report from a thread's agent: `folder` is the project folder, `worktree`
/// the checkout it now works in, or `None` for the folder itself.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Report {
    pub thread: usize,
    pub folder: PathBuf,
    pub worktree: Option<PathBuf>,
}

/// What an agent's tool call tells the app.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Message {
    Worktree(Report),
    Title { thread: usize, title: String },
    Prototype { thread: usize, call: PrototypeCall },
}

/// A deliberately narrow request for the native prototype tab. Paths are
/// resolved by the app from the thread's active worktree, never supplied by
/// the agent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PrototypeCall {
    Create { name: String, platform: String },
    Open { canvas: String },
}

/// Extended client request envelope over the existing Unix socket protocol.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ClientMessage {
    Legacy(Message),
    SpawnSubtask {
        thread: usize,
        task: String,
        branch: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    StatusSubtask {
        thread: usize,
        id: String,
    },
    CollectSubtask {
        thread: usize,
        id: String,
    },
}

/// Structured server response over the existing Unix socket protocol.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ServerResponse {
    Ack(Result<String, String>),
    SubtaskSpawned {
        id: String,
        branch: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    SubtaskStatus {
        id: String,
        state: String,
        branch: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    SubtaskCollected {
        id: String,
        branch: String,
        output: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff_summary: Option<String>,
    },
    Error(String),
}

#[derive(Debug, Clone)]
struct SubtaskRecord {
    id: String,
    branch: String,
    agent: Option<String>,
    state: String,
    task: String,
}

fn subtask_registry() -> &'static std::sync::Mutex<std::collections::HashMap<String, SubtaskRecord>> {
    static REGISTRY: OnceLock<std::sync::Mutex<std::collections::HashMap<String, SubtaskRecord>>> =
        OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn next_subtask_id(thread: usize) -> String {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
    let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("subtask-{thread}-{seq}")
}

fn handle_subtask_message(message: ClientMessage) -> ServerResponse {
    let mut registry = match subtask_registry().lock() {
        Ok(guard) => guard,
        Err(_) => return ServerResponse::Error("Subtask registry lock poisoned.".into()),
    };
    match message {
        ClientMessage::SpawnSubtask {
            thread,
            task,
            branch,
            agent,
        } => {
            let id = next_subtask_id(thread);
            registry.insert(
                id.clone(),
                SubtaskRecord {
                    id: id.clone(),
                    branch: branch.clone(),
                    agent: agent.clone(),
                    state: "queued".into(),
                    task,
                },
            );
            ServerResponse::SubtaskSpawned { id, branch, agent }
        }
        ClientMessage::StatusSubtask { id, .. } => match registry.get(&id) {
            Some(record) => ServerResponse::SubtaskStatus {
                id: record.id.clone(),
                state: record.state.clone(),
                branch: record.branch.clone(),
                summary: Some(record.task.clone()),
            },
            None => ServerResponse::Error(format!("Unknown subtask {id}.")),
        },
        ClientMessage::CollectSubtask { id, .. } => match registry.get(&id) {
            Some(record) => ServerResponse::SubtaskCollected {
                id: record.id.clone(),
                branch: record.branch.clone(),
                output: format!(
                    "Subtask {} ({}) on branch {} [state: {}]",
                    record.id,
                    record.agent.as_deref().unwrap_or("default"),
                    record.branch,
                    record.state
                ),
                diff_summary: None,
            },
            None => ServerResponse::Error(format!("Unknown subtask {id}.")),
        },
        ClientMessage::Legacy(_) => ServerResponse::Error("Unexpected legacy message.".into()),
    }
}

static SOCKET: OnceLock<PathBuf> = OnceLock::new();

/// Where the app listens, once it does.
pub fn socket() -> Option<&'static Path> {
    SOCKET.get().map(PathBuf::as_path)
}

/// Listen for reports; each arrives on `send`. Failing to listen leaves the
/// tool out of new sessions and nothing else.
pub fn listen(
    send: impl Fn(Message, Option<SyncSender<Result<String, String>>>) + Send + 'static,
) -> std::io::Result<()> {
    let path = std::env::temp_dir().join(format!("chat-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    let _ = SOCKET.set(path);
    std::thread::Builder::new()
        .name("worktree-tool".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                let mut line = String::new();
                let mut reader = BufReader::new(&stream);
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let encoded_reply = if let Ok(message) = serde_json::from_str::<Message>(&line) {
                    let reply = dispatch_legacy_message(message, &send);
                    serde_json::to_string(&reply).unwrap_or_else(|_| "\"error\"".into())
                } else if let Ok(client_msg) = serde_json::from_str::<ClientMessage>(&line) {
                    let response = match client_msg {
                        ClientMessage::Legacy(message) => {
                            ServerResponse::Ack(dispatch_legacy_message(message, &send))
                        }
                        other => handle_subtask_message(other),
                    };
                    serde_json::to_string(&response)
                        .unwrap_or_else(|_| "{\"Error\":\"serialization failed\"}".into())
                } else {
                    let err: Result<String, String> = Err("bad report".into());
                    serde_json::to_string(&err).unwrap_or_else(|_| "\"error\"".into())
                };
                let _ = (&stream).write_all(format!("{encoded_reply}\n").as_bytes());
            }
        })?;
    Ok(())
}

fn dispatch_legacy_message(
    message: Message,
    send: &impl Fn(Message, Option<SyncSender<Result<String, String>>>),
) -> Result<String, String> {
    match message {
        message @ Message::Prototype { .. } => {
            let (result, received) = std::sync::mpsc::sync_channel(1);
            send(message, Some(result));
            match received.recv_timeout(Duration::from_secs(5)) {
                Ok(result) => result,
                Err(_) => Err("The app did not finish opening the prototype in time.".into()),
            }
        }
        message => {
            send(message, None);
            Ok(String::new())
        }
    }
}

/// Remove the socket as the app quits.
pub fn cleanup() {
    if let Some(path) = socket() {
        let _ = std::fs::remove_file(path);
    }
}

/// The arguments the agent starts the tool server with.
pub fn args(socket: &Path, thread: usize, folders: &[PathBuf]) -> Vec<String> {
    let mut args = vec![
        FLAG.to_owned(),
        socket.to_string_lossy().into_owned(),
        thread.to_string(),
    ];
    args.extend(folders.iter().map(|f| f.to_string_lossy().into_owned()));
    args
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .trim_end_matches('\n')
            .to_owned()
    })
}

/// A checkout's top level and the repository it belongs to, both absolute.
fn checkout(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let out = git(
        dir,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
        ],
    )?;
    let mut lines = out.lines();
    let top = std::fs::canonicalize(lines.next()?).ok()?;
    let common = std::fs::canonicalize(lines.next()?).ok()?;
    Some((top, common))
}

/// Which project folder `worktree` belongs to, and whether it is that folder's
/// own checkout. `folder`, when given, picks among several.
fn resolve(folders: &[PathBuf], folder: Option<&str>, worktree: &str) -> Result<Report, String> {
    let path = Path::new(worktree);
    if !path.is_absolute() {
        return Err(format!(
            "`worktree` must be an absolute path, not {worktree:?}."
        ));
    }
    let (top, common) =
        checkout(path).ok_or_else(|| format!("{worktree} is not inside a Git checkout."))?;
    let wanted = folder.map(|f| std::fs::canonicalize(f).unwrap_or_else(|_| PathBuf::from(f)));
    let mut matches = folders.iter().filter_map(|f| {
        let (own, repo) = checkout(f)?;
        let named = wanted
            .as_ref()
            .is_none_or(|w| std::fs::canonicalize(f).is_ok_and(|c| &c == w));
        (repo == common && named).then(|| (f.clone(), own))
    });
    let Some((folder, own)) = matches.next() else {
        let list = folders
            .iter()
            .map(|f| f.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "{} is not a worktree of any project folder ({list}).",
            top.display()
        ));
    };
    if matches.next().is_some() {
        return Err(
            "Several project folders share this repository; pass `folder` to pick one.".into(),
        );
    }
    Ok(Report {
        thread: 0,
        folder,
        worktree: (top != own).then_some(top),
    })
}

fn send(socket: &Path, message: &Message) -> Result<String, String> {
    send_json_line(socket, message)
}

fn send_client(socket: &Path, message: &ClientMessage) -> Result<ServerResponse, String> {
    send_json_line(socket, message)
}

fn send_json_line<Req: serde::Serialize, Res: serde::de::DeserializeOwned>(
    socket: &Path,
    message: &Req,
) -> Result<Res, String> {
    let mut stream =
        UnixStream::connect(socket).map_err(|e| format!("The app isn't listening: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(7)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut line = serde_json::to_string(message).map_err(|e| e.to_string())?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut reply = String::new();
    BufReader::new(&stream)
        .read_line(&mut reply)
        .map_err(|e| e.to_string())?;
    serde_json::from_str(reply.trim())
        .map_err(|error| format!("The app returned an invalid reply: {error}"))
}

/// A title as the agent gave it, on one line and not too long.
fn clean_title(title: &str) -> Result<String, String> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return Err("`title` must not be empty.".into());
    }
    Ok(match title.char_indices().nth(TITLE_LIMIT) {
        Some((at, _)) => format!("{}…", title[..at].trim_end()),
        None => title,
    })
}

fn describe_title() -> Value {
    json!({
        "name": TITLE_TOOL,
        "description": "Rename this chat thread in the user's app. The title is what the user sees in their thread \
            list, so keep it short and specific. Call this when the user asks you to name or rename the thread, or \
            once the thread's subject is clear (for example an issue key and summary).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "title": {"type": "string", "description": "The new title, on one line."}
            },
            "required": ["title"]
        }
    })
}

fn describe() -> Value {
    json!({
        "name": TOOL,
        "description": "Tell the user's app which Git worktree you are working in. Call this whenever you start \
            making changes in a worktree other than a project folder itself (for example after `git worktree add`), \
            once for each project folder involved, so the user's Changes panel shows that worktree for this thread. \
            Call it with the project folder's own path to go back to it.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "worktree": {"type": "string", "description": "Absolute path of the worktree checkout you are working in."},
                "folder": {"type": "string", "description": "The project folder this worktree belongs to. Only needed when several project folders share one repository."}
            },
            "required": ["worktree"]
        }
    })
}

fn describe_prototypes() -> [Value; 2] {
    [
        json!({
            "name": PROTOTYPE_CREATE_TOOL,
            "description": "Create and open a local prototype canvas for this thread's active project worktree. Use this before building a real app when the user asks for a proposed UX, mockup, screen flow, or pre-app concept. It creates only .chat/canvases/<name>/ with HTML screens and shared CSS; use synthetic roles/accounts for auth states and do not build real sign-in or collect credentials.",
            "inputSchema": {"type": "object", "properties": {
                "name": {"type": "string", "description": "Short canvas name, e.g. 'Team inbox'."},
                "platform": {"type": "string", "enum": ["mobile", "web"], "description": "The intended canvas frame."}
            }, "required": ["name", "platform"]}
        }),
        json!({
            "name": PROTOTYPE_OPEN_TOOL,
            "description": "Open an existing local prototype canvas in this thread's active project worktree. Use this when the user asks to continue or review a prototype that already exists; pass its canvas folder or display name, not a filesystem path.",
            "inputSchema": {"type": "object", "properties": {
                "canvas": {"type": "string", "description": "Existing canvas folder or display name."}
            }, "required": ["canvas"]}
        }),
    ]
}

fn describe_subtasks() -> [Value; 3] {
    [
        json!({
            "name": SPAWN_SUBTASK_TOOL,
            "description": "Spawn a bounded background subtask in an isolated worktree branch.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "Concise task objective for the subtask."},
                    "branch": {"type": "string", "description": "Git branch name for the subtask worktree."},
                    "agent": {"type": "string", "description": "Optional agent profile/backend name."}
                },
                "required": ["task", "branch"]
            }
        }),
        json!({
            "name": STATUS_SUBTASK_TOOL,
            "description": "Check the current execution state of a spawned subtask.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Subtask identifier returned by spawn_subtask."}
                },
                "required": ["id"]
            }
        }),
        json!({
            "name": COLLECT_SUBTASK_TOOL,
            "description": "Collect the final output and diff summary for a spawned subtask.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Subtask identifier returned by spawn_subtask."}
                },
                "required": ["id"]
            }
        }),
    ]
}

fn non_empty_arg(args: &Value, key: &str) -> Option<String> {
    args[key]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn subtask_call(name: &str, thread: usize, args: &Value) -> Result<ClientMessage, String> {
    match name {
        SPAWN_SUBTASK_TOOL => match (non_empty_arg(args, "task"), non_empty_arg(args, "branch")) {
            (Some(task), Some(branch)) => Ok(ClientMessage::SpawnSubtask {
                thread,
                task,
                branch,
                agent: non_empty_arg(args, "agent"),
            }),
            (None, _) => Err("`task` is required.".into()),
            (_, None) => Err("`branch` is required.".into()),
        },
        STATUS_SUBTASK_TOOL => non_empty_arg(args, "id")
            .map(|id| ClientMessage::StatusSubtask { thread, id })
            .ok_or_else(|| "`id` is required.".into()),
        COLLECT_SUBTASK_TOOL => non_empty_arg(args, "id")
            .map(|id| ClientMessage::CollectSubtask { thread, id })
            .ok_or_else(|| "`id` is required.".into()),
        _ => Err(format!("Unknown tool {name}.")),
    }
}

fn format_subtask_response(response: ServerResponse) -> Result<String, String> {
    match response {
        ServerResponse::Ack(res) => res,
        ServerResponse::SubtaskSpawned { id, branch, agent } => Ok(match agent {
            Some(agent) => format!("Spawned subtask {id} on branch {branch} with agent {agent}."),
            None => format!("Spawned subtask {id} on branch {branch}."),
        }),
        ServerResponse::SubtaskStatus {
            id,
            state,
            branch,
            summary,
        } => Ok(match summary {
            Some(summary) => format!("Subtask {id} [{state}] on {branch}: {summary}"),
            None => format!("Subtask {id} [{state}] on {branch}."),
        }),
        ServerResponse::SubtaskCollected {
            id,
            branch,
            output,
            diff_summary,
        } => Ok(match diff_summary {
            Some(diff) => format!("Collected {id} ({branch}):\n{output}\n\nDiff:\n{diff}"),
            None => format!("Collected {id} ({branch}):\n{output}"),
        }),
        ServerResponse::Error(err) => Err(err),
    }
}

fn prototype_call(name: &str, args: &Value) -> Result<PrototypeCall, String> {
    let text = |key: &str| {
        args[key]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    match name {
        PROTOTYPE_CREATE_TOOL => match (text("name"), text("platform")) {
            (Some(name), Some(platform)) if matches!(platform.as_str(), "mobile" | "web") => {
                Ok(PrototypeCall::Create { name, platform })
            }
            (None, _) => Err("`name` is required.".into()),
            _ => Err("`platform` must be `mobile` or `web`.".into()),
        },
        PROTOTYPE_OPEN_TOOL => text("canvas")
            .map(|canvas| PrototypeCall::Open { canvas })
            .ok_or_else(|| "`canvas` is required.".into()),
        _ => Err(format!("Unknown tool {name}.")),
    }
}

/// Answer one JSON-RPC message; `None` for notifications.
fn handle(message: &Value, socket: &Path, thread: usize, folders: &[PathBuf]) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => json!({
            "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "chat", "version": env!("CARGO_PKG_VERSION")},
        }),
        "ping" => json!({}),
        "tools/list" => {
            let mut tools = vec![describe_title()];
            if !folders.is_empty() {
                tools.push(describe());
                tools.extend(describe_prototypes());
                tools.extend(describe_subtasks());
            }
            json!({"tools": tools})
        }
        "tools/call"
            if matches!(
                message["params"]["name"].as_str(),
                Some(SPAWN_SUBTASK_TOOL | STATUS_SUBTASK_TOOL | COLLECT_SUBTASK_TOOL)
            ) =>
        {
            let name = message["params"]["name"].as_str().unwrap_or_default();
            let outcome = subtask_call(name, thread, &message["params"]["arguments"])
                .and_then(|msg| send_client(socket, &msg))
                .and_then(format_subtask_response);
            tool_result(outcome)
        }
        "tools/call"
            if matches!(
                message["params"]["name"].as_str(),
                Some(PROTOTYPE_CREATE_TOOL | PROTOTYPE_OPEN_TOOL)
            ) =>
        {
            let name = message["params"]["name"].as_str().unwrap_or_default();
            let outcome = prototype_call(name, &message["params"]["arguments"])
                .and_then(|call| send(socket, &Message::Prototype { thread, call }));
            tool_result(outcome)
        }
        "tools/call" if message["params"]["name"] == TITLE_TOOL => {
            let outcome = match message["params"]["arguments"]["title"].as_str() {
                None => Err("`title` is required.".to_owned()),
                Some(title) => clean_title(title).and_then(|title| {
                    send(
                        socket,
                        &Message::Title {
                            thread,
                            title: title.clone(),
                        },
                    )?;
                    Ok(format!("Renamed this thread to {title:?}."))
                }),
            };
            tool_result(outcome)
        }
        "tools/call" if message["params"]["name"] == TOOL => {
            let args = &message["params"]["arguments"];
            let outcome = match args["worktree"].as_str() {
                None => Err("`worktree` is required.".to_owned()),
                Some(worktree) => {
                    resolve(folders, args["folder"].as_str(), worktree).and_then(|mut report| {
                        report.thread = thread;
                        send(socket, &Message::Worktree(report.clone()))?;
                        Ok(match &report.worktree {
                            Some(w) => format!(
                                "Recorded: {} is being worked on in {}.",
                                report.folder.display(),
                                w.display()
                            ),
                            None => format!(
                                "Recorded: back to working in {} itself.",
                                report.folder.display()
                            ),
                        })
                    })
                }
            };
            tool_result(outcome)
        }
        _ => {
            return Some(
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("Unknown method {method}")}}),
            );
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn tool_result(outcome: Result<String, String>) -> Value {
    let (text, error) = match outcome {
        Ok(text) => (text, false),
        Err(text) => (text, true),
    };
    json!({"content": [{"type": "text", "text": text}], "isError": error})
}

/// Run as the tool server: `FLAG socket thread folder…`, MCP over stdio.
pub fn serve(args: &[String]) {
    let (Some(socket), Some(thread)) = (args.first(), args.get(1).and_then(|t| t.parse().ok()))
    else {
        eprintln!("usage: chat {FLAG} <socket> <thread> <folder>…");
        std::process::exit(2);
    };
    let folders: Vec<PathBuf> = args[2..].iter().map(PathBuf::from).collect();
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(reply) = handle(&message, Path::new(socket), thread, &folders) {
            let _ = writeln!(out, "{reply}");
            let _ = out.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "chat-wt-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("main")).unwrap();
        let main = root.join("main");
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@e",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
            &["worktree", "add", "-q", "-b", "side", "../side"],
        ] {
            assert!(
                Command::new("git")
                    .arg("-c")
                    .arg("core.hooksPath=/dev/null")
                    .arg("-C")
                    .arg(&main)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        std::fs::canonicalize(root).unwrap()
    }

    #[test]
    fn resolves_worktrees_to_their_project_folder() {
        let root = repo();
        let folders = vec![root.join("main")];
        let side = root.join("side");
        let report = resolve(&folders, None, side.to_str().unwrap()).unwrap();
        assert_eq!(
            (report.folder, report.worktree),
            (root.join("main"), Some(side.clone()))
        );
        // The folder itself clears the report.
        let report = resolve(&folders, None, root.join("main").to_str().unwrap()).unwrap();
        assert_eq!(report.worktree, None);
        assert!(resolve(&folders, None, "relative").is_err());
        assert!(resolve(&folders, None, std::env::temp_dir().to_str().unwrap()).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn speaks_enough_mcp() {
        let folders = vec![PathBuf::from("/nope")];
        let init = handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}), Path::new("/nope"), 1, &folders).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert!(
            handle(
                &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                Path::new("/nope"),
                1,
                &folders
            )
            .is_none()
        );
        let list = handle(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            Path::new("/nope"),
            1,
            &folders,
        )
        .unwrap();
        let names: Vec<_> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].clone())
            .collect();
        assert_eq!(
            names,
            [
                TITLE_TOOL,
                TOOL,
                PROTOTYPE_CREATE_TOOL,
                PROTOTYPE_OPEN_TOOL,
                SPAWN_SUBTASK_TOOL,
                STATUS_SUBTASK_TOOL,
                COLLECT_SUBTASK_TOOL,
            ]
        );
        let bare = handle(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            Path::new("/nope"),
            1,
            &[],
        )
        .unwrap();
        assert_eq!(bare["result"]["tools"].as_array().unwrap().len(), 1);
        let call = handle(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": TOOL, "arguments": {}}}), Path::new("/nope"), 1, &folders).unwrap();
        assert_eq!(call["result"]["isError"], true);
        let call = handle(&json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": TITLE_TOOL, "arguments": {"title": "  "}}}), Path::new("/nope"), 1, &folders).unwrap();
        assert_eq!(call["result"]["isError"], true);
    }

    #[test]
    fn restricts_prototype_calls_to_names_and_platforms() {
        assert_eq!(
            prototype_call(
                PROTOTYPE_CREATE_TOOL,
                &json!({"name": "Roster", "platform": "web"})
            ),
            Ok(PrototypeCall::Create {
                name: "Roster".into(),
                platform: "web".into()
            })
        );
        assert!(
            prototype_call(
                PROTOTYPE_CREATE_TOOL,
                &json!({"name": "Roster", "platform": "desktop"})
            )
            .is_err()
        );
        assert!(prototype_call(PROTOTYPE_OPEN_TOOL, &json!({"canvas": "  "})).is_err());
        assert_eq!(
            prototype_call(PROTOTYPE_OPEN_TOOL, &json!({"canvas": "roster"})),
            Ok(PrototypeCall::Open {
                canvas: "roster".into()
            })
        );
    }

    #[test]
    fn cleans_titles() {
        assert_eq!(
            clean_title("  ENG-1166:\n Highlight  memo ").unwrap(),
            "ENG-1166: Highlight memo"
        );
        assert!(clean_title(" \n ").is_err());
        let long = clean_title(&"a".repeat(200)).unwrap();
        assert_eq!(long.chars().count(), TITLE_LIMIT + 1);
    }

    #[test]
    fn describes_and_validates_subtask_tools() {
        let schemas = describe_subtasks();
        assert_eq!(schemas.len(), 3);
        assert_eq!(schemas[0]["name"], SPAWN_SUBTASK_TOOL);
        assert_eq!(schemas[0]["inputSchema"]["required"], json!(["task", "branch"]));
        assert_eq!(schemas[1]["name"], STATUS_SUBTASK_TOOL);
        assert_eq!(schemas[1]["inputSchema"]["required"], json!(["id"]));
        assert_eq!(schemas[2]["name"], COLLECT_SUBTASK_TOOL);
        assert_eq!(schemas[2]["inputSchema"]["required"], json!(["id"]));

        assert_eq!(
            subtask_call(
                SPAWN_SUBTASK_TOOL,
                7,
                &json!({"task": "  Add tests  ", "branch": "feat/tests", "agent": "codex"})
            ),
            Ok(ClientMessage::SpawnSubtask {
                thread: 7,
                task: "Add tests".into(),
                branch: "feat/tests".into(),
                agent: Some("codex".into()),
            })
        );
        assert_eq!(
            subtask_call(
                SPAWN_SUBTASK_TOOL,
                7,
                &json!({"task": "Add tests", "branch": "feat/tests", "agent": "  "})
            ),
            Ok(ClientMessage::SpawnSubtask {
                thread: 7,
                task: "Add tests".into(),
                branch: "feat/tests".into(),
                agent: None,
            })
        );
        assert!(subtask_call(SPAWN_SUBTASK_TOOL, 7, &json!({"task": "x"})).is_err());
        assert!(subtask_call(STATUS_SUBTASK_TOOL, 7, &json!({"id": "  "})).is_err());
        assert_eq!(
            subtask_call(COLLECT_SUBTASK_TOOL, 7, &json!({"id": "subtask-7-1"})),
            Ok(ClientMessage::CollectSubtask {
                thread: 7,
                id: "subtask-7-1".into(),
            })
        );
    }

    #[test]
    fn serializes_client_message_and_server_response_and_handles_subtasks() {
        let req = ClientMessage::SpawnSubtask {
            thread: 3,
            task: "Refactor parser".into(),
            branch: "pstack/parser".into(),
            agent: Some("claude".into()),
        };
        let encoded = serde_json::to_string(&req).unwrap();
        let decoded: ClientMessage = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, req);

        let spawned = handle_subtask_message(decoded);
        let id = match &spawned {
            ServerResponse::SubtaskSpawned { id, branch, agent } => {
                assert_eq!(branch, "pstack/parser");
                assert_eq!(agent.as_deref(), Some("claude"));
                id.clone()
            }
            other => panic!("unexpected response: {other:?}"),
        };

        let resp_json = serde_json::to_string(&spawned).unwrap();
        let resp_decoded: ServerResponse = serde_json::from_str(&resp_json).unwrap();
        assert_eq!(resp_decoded, spawned);

        let status = handle_subtask_message(ClientMessage::StatusSubtask {
            thread: 3,
            id: id.clone(),
        });
        assert!(matches!(
            status,
            ServerResponse::SubtaskStatus { ref state, .. } if state == "queued"
        ));

        let collected = handle_subtask_message(ClientMessage::CollectSubtask {
            thread: 3,
            id: id.clone(),
        });
        assert!(matches!(
            collected,
            ServerResponse::SubtaskCollected { ref branch, .. } if branch == "pstack/parser"
        ));

        let missing = handle_subtask_message(ClientMessage::StatusSubtask {
            thread: 3,
            id: "missing-id".into(),
        });
        assert!(matches!(missing, ServerResponse::Error(_)));
    }
}
