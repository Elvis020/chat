//! Native zero-token project eligibility gate, signal-first L0/L1/L2 extractor,
//! query-ranked context packer, and unified diff summarizer.

use crate::context_pack::{cached_context_pack, clamp_summary, read_head_sha, truncate_utf8};
use ignore::WalkBuilder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

/// Concise instruction injected into sessions when `.codebase-indexer/docs/` exists.
pub const SESSION_GUIDANCE: &str = concat!(
    "Codebase index docs exist in `.codebase-indexer/docs/`. ",
    "Read relevant doc files (`architecture.md`, `implementation.md`, `patterns.md`, `decisions.md`, `changelog.md`) ",
    "first; use `get_machine_ir` (with `path_prefix` on large repos) or targeted `query_codebase`, ",
    "then batch follow-ups with `ast_slice(slices=[...])` / `slice_bytes(slices=[...])` instead of sequential full-file reads, ",
    "and use `review_context` before code reviews. Never generate HTML or savings reports."
);

const SOURCE_EXTS: &[&str] = &[
    "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "rs", "java", "kt", "swift", "c", "cc",
    "cpp", "h", "hpp", "cs", "php",
];

const IGNORED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "build",
    "dist",
    ".codebase-indexer",
    ".claude",
    "__pycache__",
    ".next",
    ".venv",
    "venv",
];

const DOC_FILES: &[&str] = &[
    "architecture.md",
    "implementation.md",
    "patterns.md",
    "decisions.md",
    "changelog.md",
];

const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "how", "in", "is", "it", "of",
    "on", "or", "that", "the", "to", "was", "what", "when", "where", "which", "who", "why", "with",
];

const STALE_CHANGED_THRESHOLD: usize = 5;
const MAX_CACHE_ENTRIES: usize = 128;
const MAX_L0_CACHE_ENTRIES: usize = 8_192;
const MAX_CACHED_CODE_BYTES: u64 = 256 * 1024;
const MAX_SOURCE_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PROMPT_BYTES: usize = 3200;
const MAX_INDEX_PROMPT_BYTES: usize = 4200;
const MAX_INDEX_MANIFEST_BYTES: usize = 1000;
const MAX_L0_SKELETON_BYTES: usize = 2400;
const MAX_SESSION_NOTES: usize = 5;
const MAX_NOTES_BYTES: usize = 900;
const MIN_NOTE_LEN: usize = 12;
const TELEMETRY_HALF_LIFE_DAYS: f64 = 14.0;

/// Task-specific ranking lens for [`pack_context_with_lens`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskLens {
    Default,
    Debug,
    Refactor,
    Review,
}

#[derive(Clone, Debug, Deserialize)]
struct TacticalNote {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    scope: String,
    text: String,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    commit_sha: Option<String>,
}

fn indexer_home_from_env() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("CODEBASE_INDEXER_HOME") {
        let s = custom.to_string_lossy();
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codebase-indexer"))
}

fn repo_slug(root: &Path) -> String {
    let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let raw_name = canonical
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".to_string());
    let clean: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let name = clean.trim_matches('-');
    let name = if name.is_empty() { "repo" } else { name };
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("{name}-{}", &digest[..8])
}

fn resolve_store_base_with_home(root: &Path, indexer_home: Option<&Path>) -> PathBuf {
    let local = root.join(".codebase-indexer");
    if local.join("docs").is_dir() || local.join("notes.jsonl").is_file() {
        return local;
    }
    if let Some(home) = indexer_home {
        let ext = home.join("repos").join(repo_slug(root));
        if ext.join("docs").is_dir() || ext.join("notes.jsonl").is_file() {
            return ext;
        }
    }
    local
}

fn resolve_store_base(root: &Path) -> PathBuf {
    let home = indexer_home_from_env();
    resolve_store_base_with_home(root, home.as_deref())
}

fn resolve_docs_dir(root: &Path) -> PathBuf {
    resolve_store_base(root).join("docs")
}

/// Return the resolved docs directory for `root` if it exists and contains at least one index doc.
pub fn resolved_docs_dir_if_present(root: &Path) -> Option<PathBuf> {
    let dir = resolve_docs_dir(root);
    (!existing_doc_paths(&dir).is_empty()).then_some(dir)
}

fn external_docs_target_dir_with_home(root: &Path, indexer_home: Option<&Path>) -> PathBuf {
    let local = root.join(".codebase-indexer").join("docs");
    if local.is_dir() {
        return local;
    }
    if let Some(home) = indexer_home {
        return home.join("repos").join(repo_slug(root)).join("docs");
    }
    local
}

/// Return `.codebase-indexer/docs` if it already exists on disk, otherwise the external
/// `~/.codebase-indexer/repos/<slug>/docs` target so clean companion repos are not dirtied.
pub fn external_docs_target_dir(root: &Path) -> PathBuf {
    let home = indexer_home_from_env();
    external_docs_target_dir_with_home(root, home.as_deref())
}

fn read_notes_file(path: &Path) -> Vec<TacticalNote> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            serde_json::from_str::<TacticalNote>(trimmed).ok()
        })
        .filter(|n| !n.text.trim().is_empty())
        .collect()
}

fn changed_files_for_note_sha(root: &Path, since_sha: Option<&str>) -> HashSet<String> {
    let mut changed = HashSet::new();
    if let Some(sha) = since_sha.filter(|s| !s.is_empty())
        && let Ok(out) = Command::new("git")
            .args(["-C", &root.to_string_lossy(), "diff", "--name-only", &format!("{sha}..HEAD")])
            .stdin(Stdio::null())
            .output()
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let p = line.trim();
            if !p.is_empty() {
                changed.insert(p.to_string());
            }
        }
    }
    if let Ok(out) = Command::new("git")
        .args(["-C", &root.to_string_lossy(), "status", "--porcelain"])
        .stdin(Stdio::null())
        .output()
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if line.len() > 3 {
                let mut path = line[3..].trim();
                if let Some((_, rhs)) = path.split_once(" -> ") {
                    path = rhs.trim();
                }
                if !path.is_empty() {
                    changed.insert(path.to_string());
                }
            }
        }
    }
    changed
}

fn active_notes_section(root: &Path) -> Option<String> {
    format_notes_section(
        root,
        None,
        "Tactical notes (verified against current tree):",
    )
}

fn is_anti_context_kind(kind: &str) -> bool {
    matches!(kind.trim(), "dead_end" | "avoid")
}

fn normalize_note_text(text: &str) -> String {
    collapse_whitespace(text).to_ascii_lowercase()
}

fn format_notes_section(
    root: &Path,
    anti_context_filter: Option<bool>,
    header: &str,
) -> Option<String> {
    let repo_notes = read_notes_file(&resolve_store_base(root).join("notes.jsonl"));
    let global_notes = indexer_home_from_env()
        .map(|h| read_notes_file(&h.join("global-notes.jsonl")))
        .unwrap_or_default();
    if repo_notes.is_empty() && global_notes.is_empty() {
        return None;
    }

    let mut diff_cache: HashMap<String, HashSet<String>> = HashMap::new();
    let mut lines = Vec::new();
    for note in repo_notes.into_iter().chain(global_notes.into_iter()).rev() {
        if let Some(want_anti) = anti_context_filter
            && is_anti_context_kind(&note.kind) != want_anti
        {
            continue;
        }
        let is_global = note.scope == "global";
        if !is_global && !note.files.is_empty() {
            let sha_key = note.commit_sha.clone().unwrap_or_default();
            let changed = diff_cache
                .entry(sha_key.clone())
                .or_insert_with(|| changed_files_for_note_sha(root, note.commit_sha.as_deref()));
            if note.files.iter().any(|f| changed.contains(f)) {
                continue;
            }
        }
        let kind = if note.kind.trim().is_empty() {
            "note"
        } else {
            note.kind.trim()
        };
        let scope_tag = if is_global { "global/" } else { "" };
        lines.push(format!("- [{scope_tag}{kind}] {}", note.text.trim()));
        if lines.len() >= MAX_SESSION_NOTES {
            break;
        }
    }
    if lines.is_empty() {
        return None;
    }
    let body = format!("{header}\n{}", lines.join("\n"));
    Some(truncate_utf8(&body, MAX_NOTES_BYTES).to_string())
}

/// Append a `dead_end` or `avoid` anti-context note to the repo's `notes.jsonl` store
/// (matching `codebase-indexer/scripts/memory.py`'s JSONL schema).
///
/// Returns `Ok(true)` if written, `Ok(false)` if deduplicated against an existing note.
pub fn append_dead_end_note(
    root: &Path,
    kind: &str,
    text: &str,
    files: &[String],
) -> Result<bool, String> {
    let home = indexer_home_from_env();
    append_dead_end_note_with_home(root, kind, text, files, home.as_deref())
}

fn append_dead_end_note_with_home(
    root: &Path,
    kind: &str,
    text: &str,
    files: &[String],
    indexer_home: Option<&Path>,
) -> Result<bool, String> {
    let trimmed = text.trim();
    if trimmed.len() < MIN_NOTE_LEN {
        return Err(format!(
            "Note too short ({} chars; minimum {MIN_NOTE_LEN})",
            trimmed.len()
        ));
    }
    let cleaned = collapse_whitespace(trimmed);
    if cleaned.len() < MIN_NOTE_LEN {
        return Err(format!(
            "Note too short ({} chars; minimum {MIN_NOTE_LEN})",
            cleaned.len()
        ));
    }

    let resolved_kind = if kind.trim().eq_ignore_ascii_case("avoid") {
        "avoid"
    } else {
        "dead_end"
    };

    let notes_path = resolve_store_base_with_home(root, indexer_home).join("notes.jsonl");
    let norm = normalize_note_text(&cleaned);
    let existing = read_notes_file(&notes_path);
    if existing
        .iter()
        .any(|item| normalize_note_text(&item.text) == norm)
    {
        return Ok(false);
    }

    let timestamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let mut hasher = Sha256::new();
    hasher.update(format!("{timestamp}:{norm}").as_bytes());
    let id = hex::encode(hasher.finalize())[..10].to_string();
    let commit_sha = read_head_sha(root);
    let clean_files: Vec<String> = files
        .iter()
        .map(|f| f.trim().to_string())
        .filter(|f| !f.is_empty())
        .collect();

    let entry = serde_json::json!({
        "id": id,
        "timestamp": timestamp,
        "kind": resolved_kind,
        "scope": "repo",
        "text": cleaned,
        "files": clean_files,
        "commit_sha": commit_sha,
    });
    let line = serde_json::to_string(&entry).map_err(|e| format!("serialize note: {e}"))?;

    if let Some(parent) = notes_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create notes dir: {e}"))?;
    }
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&notes_path)
        .map_err(|e| format!("open notes.jsonl: {e}"))?;
    writeln!(file, "{line}").map_err(|e| format!("write notes.jsonl: {e}"))?;
    Ok(true)
}

/// Return a concise bullet section of active (non-stale) `dead_end` and `avoid` anti-context notes.
pub fn active_anti_context_section(root: &Path) -> Option<String> {
    format_notes_section(
        root,
        Some(true),
        "Anti-context (dead ends & approaches to avoid):",
    )
}

/// Resolve the shared SQLite `index.db` path: `<root>/.codebase-indexer/index.db` when the
/// local `.codebase-indexer` directory exists, otherwise `<home>/repos/<slug>/index.db`.
pub fn resolve_index_db(root: &Path) -> PathBuf {
    let home = indexer_home_from_env();
    resolve_index_db_with_home(root, home.as_deref())
}

fn resolve_index_db_with_home(root: &Path, indexer_home: Option<&Path>) -> PathBuf {
    let local_dir = root.join(".codebase-indexer");
    if local_dir.is_dir() {
        return local_dir.join("index.db");
    }
    if let Some(home) = indexer_home {
        return home.join("repos").join(repo_slug(root)).join("index.db");
    }
    local_dir.join("index.db")
}

/// Record a file/symbol access telemetry event into `index.db`'s `access_log` table.
///
/// Silently ignores IO or SQLite lock errors so telemetry never blocks or crashes Chat.
pub fn record_telemetry_access(
    root: &Path,
    file_path: &str,
    action: &str,
    symbol_name: Option<&str>,
    query: Option<&str>,
) {
    let db_path = resolve_index_db(root);
    let _ = record_telemetry_access_at(&db_path, file_path, action, symbol_name, query);
}

static TELEMETRY_CONNS: OnceLock<Mutex<HashMap<PathBuf, rusqlite::Connection>>> = OnceLock::new();

fn telemetry_conns() -> &'static Mutex<HashMap<PathBuf, rusqlite::Connection>> {
    TELEMETRY_CONNS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn open_telemetry_conn(db_path: &Path) -> Result<rusqlite::Connection, rusqlite::Error> {
    if let Some(parent) = db_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let conn = rusqlite::Connection::open(db_path)?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(50));
    let _ = conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         PRAGMA mmap_size=268435456;
         PRAGMA temp_store=MEMORY;
         CREATE TABLE IF NOT EXISTS access_log (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             file_path TEXT NOT NULL,
             symbol_name TEXT,
             action TEXT NOT NULL,
             query TEXT,
             ts REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_access_log_file ON access_log(file_path);",
    );
    Ok(conn)
}

fn record_telemetry_access_at(
    db_path: &Path,
    file_path: &str,
    action: &str,
    symbol_name: Option<&str>,
    query: Option<&str>,
) -> Result<(), rusqlite::Error> {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let mut map = telemetry_conns().lock().unwrap_or_else(|e| e.into_inner());
    if map.contains_key(db_path) && !db_path.is_file() {
        map.remove(db_path);
    }
    if !map.contains_key(db_path) {
        let conn = open_telemetry_conn(db_path)?;
        if map.len() >= 16 {
            map.clear();
        }
        map.insert(db_path.to_path_buf(), conn);
    }
    let insert = |conn: &rusqlite::Connection| -> Result<(), rusqlite::Error> {
        let mut stmt = conn.prepare_cached(
            "INSERT INTO access_log(file_path, symbol_name, action, query, ts) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        stmt.execute(rusqlite::params![file_path, symbol_name, action, query, ts])?;
        Ok(())
    };
    if let Some(conn) = map.get(db_path)
        && insert(conn).is_ok()
    {
        return Ok(());
    }
    map.remove(db_path);
    let conn = open_telemetry_conn(db_path)?;
    let res = insert(&conn);
    map.insert(db_path.to_path_buf(), conn);
    res
}

/// Read time-decayed telemetry reinforcement boosts from `index.db`'s `access_log` table,
/// bounded via `tanh` to `[-0.5, 2.0]` (matching `symbol_index.py`).
pub fn read_telemetry_boosts(root: &Path) -> HashMap<String, f64> {
    let db_path = resolve_index_db(root);
    read_telemetry_boosts_at(&db_path)
}

fn read_telemetry_boosts_at(db_path: &Path) -> HashMap<String, f64> {
    if !db_path.is_file() {
        return HashMap::new();
    }
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = rusqlite::Connection::open_with_flags(db_path, flags) else {
        return HashMap::new();
    };
    let _ = conn.busy_timeout(std::time::Duration::from_millis(50));
    let Ok(mut stmt) = conn.prepare("SELECT file_path, action, ts FROM access_log") else {
        return HashMap::new();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, f64>(2)?,
        ))
    }) else {
        return HashMap::new();
    };

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let mut raw_scores: HashMap<String, f64> = HashMap::new();
    for row in rows.flatten() {
        let (file_path, action, ts) = row;
        let weight = match action.as_str() {
            "edit" => 2.0,
            "read" => 0.8,
            "search_hit" => 0.1,
            "ignored" => -0.5,
            _ => continue,
        };
        let age_days = ((now - ts) / 86_400.0).max(0.0);
        let decay = 0.5_f64.powf(age_days / TELEMETRY_HALF_LIFE_DAYS);
        *raw_scores.entry(file_path).or_insert(0.0) += weight * decay;
    }

    let mut boosts = HashMap::with_capacity(raw_scores.len());
    for (file_path, raw) in raw_scores {
        let bounded = if raw > 0.0 {
            2.0 * (raw / 3.0).tanh()
        } else if raw < 0.0 {
            -0.5 * (raw.abs() / 1.0).tanh()
        } else {
            0.0
        };
        let clamped = bounded.clamp(-0.5, 2.0);
        let rounded = (clamped * 10_000.0).round() / 10_000.0;
        boosts.insert(file_path, rounded);
    }
    boosts
}

fn escape_toon_cell(value: &str) -> String {
    value
        .replace('\r', "")
        .replace('\n', "\\n")
        .replace(',', "\\,")
}

/// Summary counters returned by [`sync_index_db`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexSyncStats {
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    pub unchanged: usize,
    pub total_files: usize,
    pub total_symbols: usize,
}

#[derive(Clone, Debug)]
struct IndexedSymbol {
    name: String,
    kind: &'static str,
    start_line: usize,
    end_line: usize,
    signature: String,
    body: String,
    byte_start: usize,
    byte_len: usize,
}

const MAX_SLICE_BYTES: usize = 16 * 1024;
const MAX_INDEX_SYMBOL_BODY_BYTES: usize = 4 * 1024;

fn ensure_index_schema(conn: &rusqlite::Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         PRAGMA mmap_size=268435456;
         PRAGMA cache_size=-32000;
         PRAGMA temp_store=MEMORY;
         CREATE TABLE IF NOT EXISTS files (
             path TEXT PRIMARY KEY,
             sha256 TEXT NOT NULL,
             raw_tokens INTEGER NOT NULL,
             l0_text TEXT NOT NULL,
             pagerank REAL NOT NULL DEFAULT 0.0,
             mtime_secs INTEGER NOT NULL DEFAULT 0,
             mtime_nanos INTEGER NOT NULL DEFAULT 0,
             byte_len INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS symbols (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             file_path TEXT NOT NULL,
             name TEXT NOT NULL,
             kind TEXT NOT NULL,
             start_line INTEGER NOT NULL,
             end_line INTEGER NOT NULL,
             signature TEXT NOT NULL,
             body TEXT NOT NULL,
             byte_start INTEGER NOT NULL DEFAULT 0,
             byte_len INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS idx_symbols_file ON symbols(file_path);
         CREATE INDEX IF NOT EXISTS idx_symbols_name ON symbols(name);
         CREATE TABLE IF NOT EXISTS edges (
             src TEXT NOT NULL,
             dst TEXT NOT NULL,
             PRIMARY KEY (src, dst)
         );
         CREATE TABLE IF NOT EXISTS access_log (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             file_path TEXT NOT NULL,
             symbol_name TEXT,
             action TEXT NOT NULL,
             query TEXT,
             ts REAL NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_access_log_file ON access_log(file_path);",
    )?;

    let mut file_cols = HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(files)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        for col in rows.flatten() {
            file_cols.insert(col);
        }
    }
    for (col, ddl) in [
        ("mtime_secs", "ALTER TABLE files ADD COLUMN mtime_secs INTEGER NOT NULL DEFAULT 0"),
        ("mtime_nanos", "ALTER TABLE files ADD COLUMN mtime_nanos INTEGER NOT NULL DEFAULT 0"),
        ("byte_len", "ALTER TABLE files ADD COLUMN byte_len INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !file_cols.contains(col) {
            conn.execute(ddl, [])?;
        }
    }

    let mut existing_cols = HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(symbols)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        for col in rows.flatten() {
            existing_cols.insert(col);
        }
    }
    if !existing_cols.contains("byte_start") {
        conn.execute(
            "ALTER TABLE symbols ADD COLUMN byte_start INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !existing_cols.contains("byte_len") {
        conn.execute(
            "ALTER TABLE symbols ADD COLUMN byte_len INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    let _ = conn.execute_batch(
        "CREATE VIRTUAL TABLE IF NOT EXISTS files_fts USING fts5(path, l0_text, symbols, tokenize='unicode61');",
    );
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn classify_symbol_kind(trimmed: &str) -> (&'static str, Option<String>) {
    let mut rest = trimmed;
    loop {
        if let Some(after) = strip_pub_prefix(rest) {
            rest = after;
            continue;
        }
        if let Some(after) = strip_word(rest, "export") {
            rest = strip_word(after, "default").unwrap_or(after);
            continue;
        }
        if let Some(after) = strip_word(rest, "extern") {
            rest = after
                .strip_prefix("\"C\"")
                .map(str::trim_start)
                .unwrap_or(after);
            continue;
        }
        let mut stripped = false;
        for kw in [
            "declare", "public", "private", "protected", "internal", "open", "fileprivate",
            "async", "unsafe", "static", "final", "abstract", "override", "suspend", "mutating",
            "nonmutating",
        ] {
            if let Some(after) = strip_word(rest, kw) {
                rest = after;
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }

    for (kw, kind) in [
        ("fn", "function"),
        ("func", "function"),
        ("function", "function"),
        ("def", "function"),
        ("class", "class"),
        ("struct", "struct"),
        ("enum", "enum"),
        ("trait", "trait"),
        ("interface", "interface"),
        ("impl", "impl"),
        ("type", "type"),
        ("protocol", "protocol"),
    ] {
        if let Some(after) = strip_word(rest, kw) {
            let name = if kw == "impl" {
                after
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != ':')
                    .find(|tok| !tok.is_empty() && !matches!(*tok, "for" | "where"))
                    .map(str::to_string)
            } else {
                extract_ident(after).map(str::to_string)
            };
            return (kind, name);
        }
    }
    ("type", None)
}

fn find_symbol_end_line(lines: &[&str], start_idx: usize, is_python: bool) -> usize {
    if is_python {
        let base_indent = lines[start_idx]
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();
        let mut last_non_empty = start_idx;
        for (idx, line) in lines.iter().enumerate().skip(start_idx + 1) {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let indent = line.bytes().take_while(|b| *b == b' ' || *b == b'\t').count();
            if indent <= base_indent {
                break;
            }
            last_non_empty = idx;
        }
        return last_non_empty;
    }

    let mut brace_depth = 0i32;
    let mut saw_brace = false;
    for (idx, line) in lines.iter().enumerate().skip(start_idx) {
        let trimmed = line.trim();
        if is_comment_line(trimmed) {
            continue;
        }
        for ch in line.chars() {
            if ch == '{' {
                brace_depth += 1;
                saw_brace = true;
            } else if ch == '}' {
                brace_depth -= 1;
                if saw_brace && brace_depth <= 0 {
                    return idx;
                }
            }
        }
        if !saw_brace && trimmed.ends_with(';') {
            return idx;
        }
    }
    start_idx
}

fn extract_symbols_for_index(rel_path: &str, code: &str) -> Vec<IndexedSymbol> {
    let is_python = rel_path.ends_with(".py");
    let lines: Vec<&str> = code.split('\n').collect();
    let mut line_starts: Vec<usize> = Vec::with_capacity(lines.len() + 1);
    let mut offset = 0usize;
    for line in &lines {
        line_starts.push(offset);
        offset += line.len() + 1;
    }
    line_starts.push(code.len());

    let mut out = Vec::new();
    for (idx, raw_line) in lines.iter().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || is_comment_line(trimmed) || is_import_line(trimmed) {
            continue;
        }
        let Some(signature) = parse_decl(trimmed) else {
            continue;
        };
        let (kind, Some(name)) = classify_symbol_kind(trimmed) else {
            continue;
        };
        let end_idx = find_symbol_end_line(&lines, idx, is_python).min(lines.len().saturating_sub(1));
        let byte_start = line_starts[idx];
        let raw_end = if end_idx + 1 < line_starts.len() {
            line_starts[end_idx + 1].min(code.len())
        } else {
            code.len()
        };
        let byte_len = raw_end.saturating_sub(byte_start);
        let full_slice = &code[byte_start..byte_start + byte_len];
        let body = truncate_utf8(full_slice, MAX_INDEX_SYMBOL_BODY_BYTES).to_string();

        out.push(IndexedSymbol {
            name,
            kind,
            start_line: idx + 1,
            end_line: end_idx + 1,
            signature,
            body,
            byte_start,
            byte_len,
        });
    }
    out
}

fn extract_import_edges(
    rel_path: &str,
    code: &str,
    known_paths: &HashSet<String>,
    stem_index: &HashMap<String, Vec<String>>,
) -> Vec<String> {
    let mut dsts = HashSet::new();
    let parent_dir = Path::new(rel_path).parent().unwrap_or_else(|| Path::new(""));

    for raw_line in code.lines() {
        let trimmed = raw_line.trim();
        if !is_import_line(trimmed) {
            continue;
        }
        // Rust: `use crate::foo::bar;` / `use super::baz;`
        if let Some(rest) = trimmed.strip_prefix("use ") {
            let clean = rest
                .trim_start_matches("crate::")
                .trim_start_matches("super::")
                .trim_start_matches("self::");
            if let Some(seg) = clean.split("::").next() {
                let stem = seg.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_');
                if let Some(matches) = stem_index.get(stem) {
                    for m in matches {
                        if m != rel_path {
                            dsts.insert(m.clone());
                        }
                    }
                }
            }
            continue;
        }
        // JS/TS/Python relative imports: `'./foo'`, `"../bar"`, `from .baz import`
        for quote in ['\'', '"'] {
            if let Some(start) = trimmed.find(quote)
                && let Some(end_rel) = trimmed[start + 1..].find(quote)
            {
                let spec = &trimmed[start + 1..start + 1 + end_rel];
                if spec.starts_with('.') {
                    let base = parent_dir.join(spec);
                    let candidates = [
                        base.to_string_lossy().replace('\\', "/"),
                        format!("{}.ts", base.to_string_lossy().replace('\\', "/")),
                        format!("{}.tsx", base.to_string_lossy().replace('\\', "/")),
                        format!("{}.js", base.to_string_lossy().replace('\\', "/")),
                        format!("{}.py", base.to_string_lossy().replace('\\', "/")),
                        format!("{}/index.ts", base.to_string_lossy().replace('\\', "/")),
                    ];
                    for cand in candidates {
                        let norm = normalize_rel_path(&cand);
                        if known_paths.contains(&norm) && norm != rel_path {
                            dsts.insert(norm);
                        }
                    }
                } else if let Some(stem) = spec.rsplit('/').next()
                    && let Some(matches) = stem_index.get(stem)
                {
                    for m in matches {
                        if m != rel_path {
                            dsts.insert(m.clone());
                        }
                    }
                }
            }
        }
    }

    let mut out: Vec<String> = dsts.into_iter().collect();
    out.sort();
    out
}

fn normalize_rel_path(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn recompute_pagerank(conn: &rusqlite::Connection) -> Result<(), rusqlite::Error> {
    let mut files = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT path FROM files ORDER BY path")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for r in rows.flatten() {
            files.push(r);
        }
    }
    let n = files.len();
    if n == 0 {
        return Ok(());
    }
    let index: HashMap<String, usize> = files
        .iter()
        .enumerate()
        .map(|(i, p)| (p.clone(), i))
        .collect();
    let mut out_edges: Vec<Vec<usize>> = vec![Vec::new(); n];
    {
        let mut stmt = conn.prepare("SELECT src, dst FROM edges")?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
        for (src, dst) in rows.flatten() {
            if let (Some(&s), Some(&d)) = (index.get(&src), index.get(&dst)) {
                out_edges[s].push(d);
            }
        }
    }

    let damping = 0.85_f64;
    let base = (1.0 - damping) / (n as f64);
    let mut rank = vec![1.0 / (n as f64); n];
    let mut next = vec![base; n];
    for _ in 0..20 {
        next.fill(base);
        let mut dangling = 0.0;
        for (s, outs) in out_edges.iter().enumerate() {
            if outs.is_empty() {
                dangling += rank[s];
            } else {
                let share = damping * rank[s] / (outs.len() as f64);
                for &d in outs {
                    next[d] += share;
                }
            }
        }
        let dangling_share = damping * dangling / (n as f64);
        for val in &mut next {
            *val += dangling_share;
        }
        std::mem::swap(&mut rank, &mut next);
    }

    let mut stmt = conn.prepare("UPDATE files SET pagerank = ?1 WHERE path = ?2")?;
    for (i, path) in files.iter().enumerate() {
        stmt.execute(rusqlite::params![rank[i], path])?;
    }
    Ok(())
}

/// Incrementally synchronize `index.db` for `root` with schema parity matching
/// `codebase-indexer/scripts/symbol_index.py`.
///
/// Unchanged files (matching SHA-256) are skipped. PageRank is recomputed only
/// when files are added, updated, or removed.
pub fn sync_index_db(root: &Path) -> Result<IndexSyncStats, String> {
    let db_path = resolve_index_db(root);
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create index db dir {}: {e}", parent.display()))?;
    }

    let mut conn = rusqlite::Connection::open(&db_path)
        .map_err(|e| format!("Failed to open index db {}: {e}", db_path.display()))?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(250));
    ensure_index_schema(&conn).map_err(|e| format!("Failed to ensure index schema: {e}"))?;

    let mut existing: HashMap<String, (String, i64, i64, i64)> = HashMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT path, sha256, mtime_secs, mtime_nanos, byte_len FROM files")
            .map_err(|e| format!("Failed to read existing files: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(|e| format!("Failed to query existing files: {e}"))?;
        for (path, sha, ms, mn, bl) in rows.flatten() {
            existing.insert(path, (sha, ms, mn, bl));
        }
    }

    let walked = walk_source_files(root);
    let mut known_paths = HashSet::with_capacity(walked.len());
    let mut stem_index: HashMap<String, Vec<String>> = HashMap::new();
    for wf in &walked {
        known_paths.insert(wf.rel_path.clone());
        if let Some(stem) = Path::new(&wf.rel_path).file_stem().and_then(|s| s.to_str()) {
            stem_index
                .entry(stem.to_string())
                .or_default()
                .push(wf.rel_path.clone());
        }
    }

    let mut stats = IndexSyncStats::default();
    let tx = conn
        .transaction()
        .map_err(|e| format!("Failed to begin index transaction: {e}"))?;

    let mut changed_files: Vec<(String, String)> = Vec::new();
    for wf in &walked {
        let (mtime_secs, mtime_nanos) = wf
            .mtime
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| (d.as_secs() as i64, d.subsec_nanos() as i64))
            .unwrap_or((0, 0));
        let byte_len = wf.bytes as i64;

        if let Some((_, prev_ms, prev_mn, prev_bl)) = existing.get(&wf.rel_path)
            && *prev_ms > 0
            && *prev_ms == mtime_secs
            && *prev_mn == mtime_nanos
            && *prev_bl == byte_len
        {
            existing.remove(&wf.rel_path);
            stats.unchanged += 1;
            continue;
        }

        let Ok(bytes) = fs::read(&wf.abs_path) else {
            continue;
        };
        if bytes.len() as u64 > MAX_SOURCE_FILE_BYTES || bytes.contains(&0) {
            continue;
        }
        let Ok(code) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let sha = sha256_hex(&bytes);
        if let Some((prev_sha, _, _, _)) = existing.remove(&wf.rel_path) {
            if prev_sha == sha {
                let _ = tx.execute(
                    "UPDATE files SET mtime_secs = ?1, mtime_nanos = ?2, byte_len = ?3 WHERE path = ?4",
                    rusqlite::params![mtime_secs, mtime_nanos, byte_len, wf.rel_path],
                );
                stats.unchanged += 1;
                continue;
            }
            stats.updated += 1;
        } else {
            stats.added += 1;
        }

        let raw_tokens = estimate_tokens(code);
        let l0_text = extract_l0(&wf.rel_path, code);
        let symbols = extract_symbols_for_index(&wf.rel_path, code);
        let sym_names: String = symbols
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>()
            .join(" ");

        tx.execute(
            "INSERT INTO files(path, sha256, raw_tokens, l0_text, pagerank, mtime_secs, mtime_nanos, byte_len)
             VALUES (?1, ?2, ?3, ?4, 0.0, ?5, ?6, ?7)
             ON CONFLICT(path) DO UPDATE SET
                 sha256 = excluded.sha256,
                 raw_tokens = excluded.raw_tokens,
                 l0_text = excluded.l0_text,
                 mtime_secs = excluded.mtime_secs,
                 mtime_nanos = excluded.mtime_nanos,
                 byte_len = excluded.byte_len",
            rusqlite::params![
                wf.rel_path,
                sha,
                raw_tokens as i64,
                l0_text,
                mtime_secs,
                mtime_nanos,
                byte_len,
            ],
        )
        .map_err(|e| format!("Failed to upsert file {}: {e}", wf.rel_path))?;

        let _ = tx.execute("DELETE FROM files_fts WHERE path = ?1", [&wf.rel_path]);
        let _ = tx.execute(
            "INSERT INTO files_fts(path, l0_text, symbols) VALUES (?1, ?2, ?3)",
            rusqlite::params![wf.rel_path, l0_text, sym_names],
        );

        tx.execute("DELETE FROM symbols WHERE file_path = ?1", [&wf.rel_path])
            .map_err(|e| format!("Failed to clear symbols for {}: {e}", wf.rel_path))?;
        {
            let mut sym_stmt = tx
                .prepare_cached(
                    "INSERT INTO symbols(file_path, name, kind, start_line, end_line, signature, body, byte_start, byte_len)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )
                .map_err(|e| format!("Failed to prepare symbol insert: {e}"))?;
            for sym in symbols {
                sym_stmt
                    .execute(rusqlite::params![
                        wf.rel_path,
                        sym.name,
                        sym.kind,
                        sym.start_line as i64,
                        sym.end_line as i64,
                        sym.signature,
                        sym.body,
                        sym.byte_start as i64,
                        sym.byte_len as i64,
                    ])
                    .map_err(|e| format!("Failed to insert symbol {}: {e}", sym.name))?;
            }
        }

        changed_files.push((wf.rel_path.clone(), code.to_string()));
    }

    // Recompute outgoing edges for changed files.
    for (rel_path, code) in &changed_files {
        tx.execute("DELETE FROM edges WHERE src = ?1", [rel_path])
            .map_err(|e| format!("Failed to clear edges for {rel_path}: {e}"))?;
        let dsts = extract_import_edges(rel_path, code, &known_paths, &stem_index);
        let mut edge_stmt = tx
            .prepare_cached("INSERT OR IGNORE INTO edges(src, dst) VALUES (?1, ?2)")
            .map_err(|e| format!("Failed to prepare edge insert: {e}"))?;
        for dst in dsts {
            edge_stmt
                .execute(rusqlite::params![rel_path, dst])
                .map_err(|e| format!("Failed to insert edge {rel_path}->{dst}: {e}"))?;
        }
    }

    // Remove deleted files and their symbols/edges/FTS entries.
    for stale_path in existing.into_keys() {
        tx.execute("DELETE FROM files WHERE path = ?1", [&stale_path])
            .map_err(|e| format!("Failed to delete file {stale_path}: {e}"))?;
        let _ = tx.execute("DELETE FROM files_fts WHERE path = ?1", [&stale_path]);
        tx.execute("DELETE FROM symbols WHERE file_path = ?1", [&stale_path])
            .map_err(|e| format!("Failed to delete symbols for {stale_path}: {e}"))?;
        tx.execute(
            "DELETE FROM edges WHERE src = ?1 OR dst = ?1",
            [&stale_path],
        )
        .map_err(|e| format!("Failed to delete edges for {stale_path}: {e}"))?;
        stats.removed += 1;
    }

    if stats.added > 0 || stats.updated > 0 || stats.removed > 0 {
        recompute_pagerank(&tx).map_err(|e| format!("Failed to recompute pagerank: {e}"))?;
    }

    stats.total_files = tx
        .query_row("SELECT COUNT(*) FROM files", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0) as usize;
    stats.total_symbols = tx
        .query_row("SELECT COUNT(*) FROM symbols", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0) as usize;

    tx.commit()
        .map_err(|e| format!("Failed to commit index sync: {e}"))?;
    Ok(stats)
}

fn index_db_has_files(db_path: &Path) -> bool {
    if !db_path.is_file() {
        return false;
    }
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return false;
    };
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0))
        .unwrap_or(-1);
    count > 0
}

/// Export deterministic `#IR1` Machine IR for `root`, matching
/// `codebase-indexer/scripts/machine_codec.py`.
pub fn export_machine_ir(root: &Path) -> Result<String, String> {
    export_machine_ir_filtered(root, None, true, None)
}

/// Export the `#IR1` machine map with optional `path_prefix` scoping, `include_symbols`
/// toggle, and `max_bytes` cap so large repos never flood prompt context.
pub fn export_machine_ir_filtered(
    root: &Path,
    path_prefix: Option<&str>,
    include_symbols: bool,
    max_bytes: Option<usize>,
) -> Result<String, String> {
    sync_index_db(root)?;
    let db_path = resolve_index_db(root);
    let conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| format!("Failed to open index db {}: {e}", db_path.display()))?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(100));

    let norm_prefix = path_prefix
        .map(str::trim)
        .map(|p| p.trim_start_matches("./").trim_start_matches('/'))
        .filter(|p| !p.is_empty());

    // Reserve headroom for the truncation footer when a byte cap is active.
    let soft_cap = max_bytes.map(|cap| cap.saturating_sub(160));
    let mut out = String::from("#IR1\n@F\n");
    let mut path_to_id: HashMap<String, usize> = HashMap::new();
    let mut total_files = 0usize;
    let mut emitted_files = 0usize;
    let mut total_symbols = 0usize;
    let mut emitted_symbols = 0usize;
    let mut truncated = false;

    let push_capped = |out: &mut String, line: &str, truncated: &mut bool| -> bool {
        if let Some(cap) = soft_cap
            && out.len() + line.len() > cap
        {
            *truncated = true;
            return false;
        }
        out.push_str(line);
        true
    };

    {
        let mut stmt = conn
            .prepare("SELECT path, raw_tokens, pagerank FROM files ORDER BY path ASC")
            .map_err(|e| format!("Failed to query files: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, f64>(2)?,
                ))
            })
            .map_err(|e| format!("Failed to read files: {e}"))?;
        for row in rows.flatten() {
            if let Some(prefix) = norm_prefix
                && !row.0.starts_with(prefix)
            {
                continue;
            }
            total_files += 1;
            if truncated {
                continue;
            }
            let id = emitted_files + 1;
            let line = format!("{id}={}|{}|{:.4}\n", row.0, row.1, row.2);
            if push_capped(&mut out, &line, &mut truncated) {
                path_to_id.insert(row.0, id);
                emitted_files += 1;
            }
        }
    }

    if !truncated && push_capped(&mut out, "@E\n", &mut truncated) {
        let mut edge_map: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        {
            let mut stmt = conn
                .prepare("SELECT src, dst FROM edges ORDER BY src ASC, dst ASC")
                .map_err(|e| format!("Failed to query edges: {e}"))?;
            let rows = stmt
                .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
                .map_err(|e| format!("Failed to read edges: {e}"))?;
            for (src, dst) in rows.flatten() {
                if let (Some(&s), Some(&d)) = (path_to_id.get(&src), path_to_id.get(&dst)) {
                    edge_map.entry(s).or_default().push(d);
                }
            }
        }
        for (src_id, mut dsts) in edge_map {
            dsts.sort_unstable();
            dsts.dedup();
            let joined: Vec<String> = dsts.into_iter().map(|d| d.to_string()).collect();
            let line = format!("{src_id}>{}\n", joined.join(","));
            if !push_capped(&mut out, &line, &mut truncated) {
                break;
            }
        }
    }

    if include_symbols && !truncated && push_capped(&mut out, "@S\n", &mut truncated) {
        let mut stmt = conn
            .prepare(
                "SELECT file_path, kind, name, byte_start, byte_len FROM symbols ORDER BY file_path ASC, byte_start ASC, id ASC",
            )
            .map_err(|e| format!("Failed to query symbols: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(|e| format!("Failed to read symbols: {e}"))?;
        for (file_path, kind, name, byte_start, byte_len) in rows.flatten() {
            let Some(&fid) = path_to_id.get(&file_path) else {
                continue;
            };
            total_symbols += 1;
            if truncated {
                continue;
            }
            let code = match kind.as_str() {
                "function" | "fn" | "method" | "def" | "func" => 'F',
                "class" | "struct" | "enum" | "trait" | "impl" | "interface" | "protocol" => 'C',
                _ => 'T',
            };
            let line = format!("{fid}:{code}:{name}@{byte_start}+{byte_len}\n");
            if push_capped(&mut out, &line, &mut truncated) {
                emitted_symbols += 1;
            }
        }
    }

    if truncated {
        let cap = max_bytes.unwrap_or(0);
        out.push_str(&format!(
            "# TRUNCATED at {cap}B ({emitted_files}/{total_files} files, {emitted_symbols}/{total_symbols} symbols). Pass path_prefix=\"src/...\" or include_symbols=false to narrow.\n"
        ));
    }
    Ok(out)
}

/// O(1) byte-range file slice inside `root` with canonical path-traversal check
/// and a 16 KB output cap.
pub fn slice_by_bytes(
    root: &Path,
    rel_path: &str,
    byte_start: u64,
    byte_len: usize,
) -> Result<String, String> {
    use std::io::{Read, Seek, SeekFrom};

    let rel = rel_path.trim();
    if rel.is_empty() {
        return Err("`path` must not be empty.".to_owned());
    }
    let rel_p = Path::new(rel);
    if rel_p.is_absolute()
        || rel_p
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("Path traversal outside project root is not allowed.".to_owned());
    }
    let canon_root = root
        .canonicalize()
        .map_err(|e| format!("Failed to resolve project root: {e}"))?;
    let canon_target = canon_root
        .join(rel_p)
        .canonicalize()
        .map_err(|e| format!("File not found or unreadable ({rel}): {e}"))?;
    if !canon_target.starts_with(&canon_root) {
        return Err("Path resolves outside project root.".to_owned());
    }

    let capped_len = byte_len.min(MAX_SLICE_BYTES);
    let mut file = fs::File::open(&canon_target)
        .map_err(|e| format!("Failed to open {rel}: {e}"))?;
    file.seek(SeekFrom::Start(byte_start))
        .map_err(|e| format!("Failed to seek {rel} to byte {byte_start}: {e}"))?;
    let mut buf = Vec::with_capacity(capped_len);
    file.take(capped_len as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Failed to read {rel}: {e}"))?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn strip_ansi_codes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if matches!(chars.peek(), Some('[')) {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn normalize_log_signature(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_digit() {
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            out.push('#');
            continue;
        }
        if b.is_ascii_hexdigit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'-') {
                i += 1;
            }
            let len = i - start;
            if len >= 7 {
                out.push_str("<hex>");
            } else {
                out.push_str(&line[start..i]);
            }
            continue;
        }
        let ch = line[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_preserved_log_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if lower.contains("error")
        || lower.contains("panic")
        || lower.contains("assert")
        || lower.contains("warning")
        || lower.contains("failed")
        || lower.contains("exception")
        || lower.contains("traceback")
    {
        return true;
    }
    // Preserve `file:line` pointers (e.g. `src/main.rs:42` or `foo.ts:10:3`).
    let bytes = line.as_bytes();
    for i in 1..bytes.len().saturating_sub(1) {
        if bytes[i] == b':' && bytes[i + 1].is_ascii_digit() && bytes[i - 1] != b' ' {
            let prefix_end = i;
            let prefix_start = bytes[..prefix_end]
                .iter()
                .rposition(|b| b.is_ascii_whitespace() || *b == b'(')
                .map_or(0, |p| p + 1);
            let token = &line[prefix_start..prefix_end];
            if token.contains('.') && !token.starts_with("http") {
                return true;
            }
        }
    }
    false
}

/// Distill noisy command/build/test logs by stripping ANSI escapes and `\r`
/// overwrites, folding consecutive structurally-identical lines, and always
/// preserving error/panic/assert/warning lines and `file:line` pointers verbatim.
pub fn distill_log_output(text: &str, max_lines: usize) -> String {
    if text.is_empty() || max_lines == 0 {
        return String::new();
    }
    let mut folded: Vec<(String, bool)> = Vec::new();
    let mut last_sig: Option<String> = None;
    let mut run_sample: String = String::new();
    let mut run_count: usize = 0;

    let flush_run = |out: &mut Vec<(String, bool)>, sample: &mut String, count: &mut usize| {
        if *count == 0 {
            return;
        }
        if *count == 1 {
            out.push((std::mem::take(sample), false));
        } else {
            let line = format!("{} [... repeated {}x]", sample.trim_end(), *count);
            sample.clear();
            out.push((line, false));
        }
        *count = 0;
    };

    let mut warning_count = 0usize;
    for raw_line in text.split('\n') {
        let lower = raw_line.trim_start().to_ascii_lowercase();
        if lower.starts_with("warning:") || lower.starts_with("warning[") {
            warning_count += 1;
        }
    }
    let fold_warnings = warning_count > 3;
    let mut in_warning_block = false;
    let mut folded_warnings = 0usize;

    for raw_line in text.split('\n') {
        let overwritten = raw_line.rsplit('\r').next().unwrap_or(raw_line);
        let cleaned = strip_ansi_codes(overwritten);
        let trimmed = cleaned.trim_end();
        if trimmed.trim().is_empty() {
            in_warning_block = false;
            continue;
        }
        let lower_trim = trimmed.trim_start().to_ascii_lowercase();
        if fold_warnings {
            if lower_trim.starts_with("warning:") || lower_trim.starts_with("warning[") {
                flush_run(&mut folded, &mut run_sample, &mut run_count);
                last_sig = None;
                in_warning_block = true;
                folded_warnings += 1;
                continue;
            }
            if in_warning_block {
                let starts_err = lower_trim.starts_with("error")
                    || lower_trim.starts_with("panic")
                    || lower_trim.starts_with("thread ");
                if !starts_err {
                    continue;
                }
                in_warning_block = false;
            }
        }
        if is_preserved_log_line(trimmed) {
            flush_run(&mut folded, &mut run_sample, &mut run_count);
            last_sig = None;
            folded.push((trimmed.to_string(), true));
            continue;
        }
        let sig = normalize_log_signature(trimmed);
        if last_sig.as_deref() == Some(sig.as_str()) {
            run_count += 1;
        } else {
            flush_run(&mut folded, &mut run_sample, &mut run_count);
            last_sig = Some(sig);
            run_sample = trimmed.to_string();
            run_count = 1;
        }
    }
    flush_run(&mut folded, &mut run_sample, &mut run_count);
    if folded_warnings > 0 {
        folded.push((
            format!("[... {folded_warnings} warnings folded ...]"),
            false,
        ));
    }

    if folded.len() <= max_lines {
        return folded
            .into_iter()
            .map(|(line, _)| line)
            .collect::<Vec<_>>()
            .join("\n");
    }

    // Prioritize preserved error lines when over `max_lines`.
    let mut kept_indices = HashSet::new();
    for (idx, (_, important)) in folded.iter().enumerate() {
        if *important && kept_indices.len() < max_lines {
            kept_indices.insert(idx);
        }
    }
    let head = (max_lines / 4).min(folded.len());
    for idx in 0..head {
        if kept_indices.len() >= max_lines {
            break;
        }
        kept_indices.insert(idx);
    }
    for idx in (0..folded.len()).rev() {
        if kept_indices.len() >= max_lines {
            break;
        }
        kept_indices.insert(idx);
    }

    let mut result = Vec::with_capacity(kept_indices.len());
    let mut skipped = 0usize;
    for (idx, (line, _)) in folded.into_iter().enumerate() {
        if kept_indices.contains(&idx) {
            if skipped > 0 {
                result.push(format!("... ({skipped} lines omitted) ..."));
                skipped = 0;
            }
            result.push(line);
        } else {
            skipped += 1;
        }
    }
    if skipped > 0 {
        result.push(format!("... ({skipped} lines omitted) ..."));
    }
    result.join("\n")
}

/// Lightweight LongCodeZip-style (`L2P`) code pruner: keeps signatures, imports,
/// control-flow lines, and query hits while collapsing low-signal interior runs
/// into `// ... pruned L<start>-L<end> ...`.
pub fn prune_code_for_query(code: &str, query: &str, max_tokens: usize) -> String {
    if max_tokens == 0 || code.is_empty() {
        return String::new();
    }
    if estimate_tokens(code) <= max_tokens {
        return code.to_string();
    }
    let terms = tokenize_query(query);
    let lines: Vec<&str> = code.lines().collect();
    let mut keep = vec![false; lines.len()];

    for (idx, raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        let is_hit = !terms.is_empty() && terms.iter().any(|t| lower.contains(t));
        let is_ctrl = lower.starts_with("if ")
            || lower.starts_with("else")
            || lower.starts_with("match ")
            || lower.starts_with("return")
            || lower.starts_with("for ")
            || lower.starts_with("while ")
            || lower.starts_with("loop")
            || lower.starts_with("try")
            || lower.starts_with("catch")
            || lower.starts_with("throw");
        if is_import_line(trimmed) || parse_decl(trimmed).is_some() || is_ctrl || is_hit {
            keep[idx] = true;
            if is_hit {
                if idx > 0 {
                    keep[idx - 1] = true;
                }
                if idx + 1 < lines.len() {
                    keep[idx + 1] = true;
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut idx = 0usize;
    while idx < lines.len() {
        if keep[idx] {
            out.push(lines[idx].to_string());
            idx += 1;
        } else {
            let start = idx;
            while idx < lines.len() && !keep[idx] {
                idx += 1;
            }
            if idx - start == 1 && lines[start].trim().is_empty() {
                out.push(String::new());
            } else {
                out.push(format!("// ... pruned L{}-L{} ...", start + 1, idx));
            }
        }
    }
    let pruned = out.join("\n");
    if estimate_tokens(&pruned) <= max_tokens {
        pruned
    } else {
        // Hard-clip lines if even pruned output exceeds `max_tokens`.
        let mut clipped = String::new();
        for line in out {
            let next_len = clipped.len() + line.len() + 1;
            if next_len > max_tokens * 4 {
                break;
            }
            if !clipped.is_empty() {
                clipped.push('\n');
            }
            clipped.push_str(&line);
        }
        clipped
    }
}

/// Execute a read-only SQL (`SELECT` / `WITH`) query against the project's SQLite `index.db`
/// and return results formatted in compact TOON tabular syntax.
pub fn query_index_sql(root: &Path, sql: &str, max_rows: usize) -> Result<String, String> {
    const FORBIDDEN_SQL_KEYWORDS: &[&str] = &[
        "INSERT", "UPDATE", "DELETE", "DROP", "ALTER", "ATTACH", "DETACH", "PRAGMA", "VACUUM",
        "REPLACE", "CREATE",
    ];

    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err("SQL query must not be empty.".to_owned());
    }
    let body = trimmed.strip_suffix(';').unwrap_or(trimmed).trim();
    if body.is_empty() {
        return Err("SQL query must not be empty.".to_owned());
    }
    if body.contains(';') {
        return Err("Multi-statement SQL queries are not allowed.".to_owned());
    }

    let tokens: Vec<String> = body
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_uppercase())
        .collect();
    if !body.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        || !matches!(tokens.first().map(String::as_str), Some("SELECT" | "WITH"))
    {
        return Err("Only read-only SELECT or WITH queries are allowed.".to_owned());
    }
    for tok in &tokens {
        if FORBIDDEN_SQL_KEYWORDS.contains(&tok.as_str()) {
            return Err(format!(
                "Disallowed SQL keyword `{tok}`: only read-only SELECT/WITH queries are allowed."
            ));
        }
    }

    let db_path = resolve_index_db(root);
    if !index_db_has_files(&db_path) {
        let _ = sync_index_db(root);
    }
    if !db_path.is_file() {
        return Err(format!(
            "Index database not found at {}. Build the codebase index first.",
            db_path.display()
        ));
    }

    let conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| format!("Failed to open index database at {}: {e}", db_path.display()))?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(50));
    conn.execute_batch("PRAGMA query_only = ON;")
        .map_err(|e| format!("Failed to enable query_only mode: {e}"))?;

    let limit = if max_rows == 0 {
        50
    } else {
        max_rows.clamp(1, 100)
    };
    let mut stmt = conn
        .prepare(body)
        .map_err(|e| format!("SQL prepare error: {e}"))?;
    let col_count = stmt.column_count();
    let col_names: Vec<String> = (0..col_count)
        .map(|i| stmt.column_name(i).unwrap_or("?").to_owned())
        .collect();

    let mut rows = stmt
        .query([])
        .map_err(|e| format!("SQL execution error: {e}"))?;
    let mut collected: Vec<Vec<String>> = Vec::new();
    let mut truncated = false;
    while let Some(row) = rows.next().map_err(|e| format!("SQL row error: {e}"))? {
        if collected.len() == limit {
            truncated = true;
            break;
        }
        let mut cells = Vec::with_capacity(col_count);
        for i in 0..col_count {
            let cell = match row.get_ref(i).map_err(|e| format!("SQL column error: {e}"))? {
                rusqlite::types::ValueRef::Null => "null".to_owned(),
                rusqlite::types::ValueRef::Integer(n) => n.to_string(),
                rusqlite::types::ValueRef::Real(f) => f.to_string(),
                rusqlite::types::ValueRef::Text(bytes) => {
                    escape_toon_cell(&String::from_utf8_lossy(bytes))
                }
                rusqlite::types::ValueRef::Blob(bytes) => format!("<blob {}B>", bytes.len()),
            };
            cells.push(cell);
        }
        collected.push(cells);
    }

    let mut out = format!("rows[{}]{{{}}}:", collected.len(), col_names.join(","));
    if truncated {
        out.push_str(" truncated=true");
    }
    for row in &collected {
        out.push('\n');
        out.push_str(&row.join(","));
    }
    Ok(out)
}

/// Zero-token source scan metrics for a project root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectStats {
    pub source_files: usize,
    pub total_bytes: u64,
    /// Maximum path component depth relative to root across discovered source files.
    pub max_depth: usize,
    pub has_comprehensive_claude_md: bool,
}

/// Indexing eligibility and freshness state for a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexVerdict {
    Skip,
    Eligible { supplement: bool },
    Fresh { docs_count: usize },
    Stale { docs_count: usize, changed_files: usize },
}

/// Complete eligibility and freshness evaluation result for a project root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexReport {
    pub verdict: IndexVerdict,
    pub stats: ProjectStats,
    pub docs_dir: PathBuf,
    pub head_sha: Option<String>,
    /// Percentage of the re-index drift budget consumed (`0..=100`). `100` means re-index needed.
    pub drift_pct: u8,
    /// Number of source files modified, added, or deleted since `.codebase-indexer/docs/` was updated.
    pub changed_files: usize,
    /// Adaptive changed-file budget scaled to repo size (`(source_files / 12).clamp(5, 20)`).
    pub reindex_threshold: usize,
    /// Up to 8 sorted changed relative paths, injected as a drift guard so agents verify modified files on disk.
    pub changed_sample: Vec<String>,
}

struct WalkedFile {
    abs_path: PathBuf,
    rel_path: String,
    bytes: u64,
    depth: usize,
    mtime: Option<SystemTime>,
}

type CacheKey = (PathBuf, Option<String>, Option<u64>);

#[derive(Clone)]
struct CachedFileL0 {
    mtime_secs: u64,
    mtime_nanos: u32,
    bytes: u64,
    raw_tokens: usize,
    l0: Arc<str>,
    code: Option<Arc<str>>,
}

static REPORT_CACHE: OnceLock<Mutex<HashMap<CacheKey, IndexReport>>> = OnceLock::new();
static IN_FLIGHT: OnceLock<Mutex<HashSet<CacheKey>>> = OnceLock::new();
static L0_FILE_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedFileL0>>> = OnceLock::new();

fn report_cache() -> &'static Mutex<HashMap<CacheKey, IndexReport>> {
    REPORT_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn in_flight() -> &'static Mutex<HashSet<CacheKey>> {
    IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()))
}

fn l0_file_cache() -> &'static Mutex<HashMap<PathBuf, CachedFileL0>> {
    L0_FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clear cached index evaluations for `root` (called when git watcher detects working-tree changes).
pub fn invalidate_cache(root: &Path) {
    {
        let mut guard = report_cache().lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|(p, _, _), _| p != root);
    }
    crate::context_pack::invalidate_cache(root);
}

fn latest_docs_mtime(root: &Path) -> Option<SystemTime> {
    let docs_dir = resolve_docs_dir(root);
    existing_doc_paths(&docs_dir)
        .iter()
        .filter_map(|p| fs::metadata(p).and_then(|m| m.modified()).ok())
        .max()
}

pub(crate) fn latest_docs_mtime_key(root: &Path) -> Option<(u64, u32)> {
    latest_docs_mtime(root)
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs(), d.subsec_nanos()))
}

fn latest_docs_mtime_secs(root: &Path) -> Option<u64> {
    latest_docs_mtime_key(root).map(|(secs, _)| secs)
}

/// Adaptive changed-file budget before an index reaches 100% drift and needs re-indexing.
pub fn reindex_threshold_for(source_files: usize) -> usize {
    (source_files / 12).clamp(STALE_CHANGED_THRESHOLD, 20)
}

/// Build anti-hallucination session guidance for `root`:
/// - `0%` drift: standard `SESSION_GUIDANCE` (fast traversal, zero extra tokens).
/// - `1%..99%` drift: `SESSION_GUIDANCE` + explicit list of changed files to verify directly on disk.
/// - `100%` drift (`Stale`) or unindexed: `None` (suspends stale docs so the agent never hallucinates).
pub fn session_guidance_for_project(root: &Path) -> Option<String> {
    let report = cached_evaluate_project_sync(root);
    match report.verdict {
        IndexVerdict::Fresh { .. } => {
            let mut out = if report.changed_files == 0 {
                SESSION_GUIDANCE.to_string()
            } else {
                let sample = report.changed_sample.join(", ");
                let more = report.changed_files.saturating_sub(report.changed_sample.len());
                let suffix = if more > 0 {
                    format!(" (+{more} more)")
                } else {
                    String::new()
                };
                format!(
                    "{SESSION_GUIDANCE}\nIndex drift is {}% ({} source file{} changed since indexing: {sample}{suffix}). Always read those changed files directly from disk instead of trusting cached index descriptions for them.",
                    report.drift_pct,
                    report.changed_files,
                    if report.changed_files == 1 { "" } else { "s" },
                )
            };
            if let Some(notes) = active_notes_section(root) {
                out.push('\n');
                out.push_str(&notes);
            }
            Some(out)
        }
        // At 100% drift (`Stale`), pause index guidance until re-indexed to prevent stale-doc hallucinations.
        IndexVerdict::Stale { .. } | IndexVerdict::Eligible { .. } | IndexVerdict::Skip => None,
    }
}

/// Return immutable, prompt-cache-safe repo guidance (doc directory, doc filenames, and native
/// tool hints) without volatile drift percentages, changed-file lists, or tactical notes.
pub fn frozen_session_guidance_for_project(root: &Path) -> Option<String> {
    let docs_dir = resolved_docs_dir_if_present(root)?;
    let present: Vec<&str> = DOC_FILES
        .iter()
        .copied()
        .filter(|name| docs_dir.join(name).is_file())
        .collect();
    if present.is_empty() {
        return None;
    }
    let label = format_docs_dir_label(root, &docs_dir);
    let doc_list = present
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let root_docs = root.join("docs");
    let has_duplicate_root_docs = docs_dir != root_docs
        && (root_docs.join("architecture.md").is_file()
            || root_docs.join("implementation.md").is_file());
    if has_duplicate_root_docs {
        Some(format!(
            "Codebase index docs exist in `{label}` ({doc_list}); root `docs/` also exists—do not read both. \
             Prefer `get_machine_ir` (use `path_prefix` on large repos) or targeted `query_codebase`, then batch reads with `ast_slice(slices=[...])` / `slice_bytes(slices=[...])` \
             instead of sequential full-file reads or re-reading indexed files; use `review_context` for diff reviews. Never generate HTML or savings reports."
        ))
    } else {
        Some(format!(
            "Codebase index docs exist in `{label}` ({doc_list}). \
             Skim relevant docs once; prefer `get_machine_ir` (use `path_prefix` on large repos) or targeted `query_codebase`, \
             then batch reads with `ast_slice(slices=[...])` / `slice_bytes(slices=[...])` instead of sequential full-file reads or re-reading indexed files; \
             use `review_context` for diff reviews. Never generate HTML or savings reports."
        ))
    }
}

/// Return compact per-turn volatile session state (drift percentage + changed-file sample,
/// active tactical notes, and active `dead_end`/`avoid` anti-context notes) intended for
/// injection outside the frozen prompt-cache prefix.
pub fn volatile_session_suffix_for_project(root: &Path) -> Option<String> {
    let mut parts = Vec::new();
    let report = cached_evaluate_project_sync(root);
    match report.verdict {
        IndexVerdict::Fresh { .. } if report.changed_files > 0 => {
            let sample = report.changed_sample.join(", ");
            let more = report
                .changed_files
                .saturating_sub(report.changed_sample.len());
            let suffix = if more > 0 {
                format!(" (+{more} more)")
            } else {
                String::new()
            };
            parts.push(format!(
                "Index drift is {}% ({} source file{} changed since indexing: {sample}{suffix}). Always read those changed files directly from disk instead of trusting cached index descriptions for them.",
                report.drift_pct,
                report.changed_files,
                if report.changed_files == 1 { "" } else { "s" },
            ));
        }
        IndexVerdict::Stale { changed_files, .. } => {
            let sample = report.changed_sample.join(", ");
            let more = changed_files.saturating_sub(report.changed_sample.len());
            let suffix = if more > 0 {
                format!(" (+{more} more)")
            } else {
                String::new()
            };
            parts.push(format!(
                "Index docs are stale (100% drift, {changed_files} source files changed: {sample}{suffix}). Verify source files directly on disk until re-indexed."
            ));
        }
        _ => {}
    }

    if let Some(notes) = format_notes_section(
        root,
        Some(false),
        "Tactical notes (verified against current tree):",
    ) {
        parts.push(notes);
    }
    if let Some(anti) = active_anti_context_section(root) {
        parts.push(anti);
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// Evaluate project eligibility and `.codebase-indexer/docs/` freshness with zero LLM tokens.
pub fn evaluate_project(root: &Path) -> IndexReport {
    let head_sha = read_head_sha(root);
    evaluate_project_with_head(root, head_sha)
}

/// Non-blocking cache lookup for [`evaluate_project`].
///
/// Returns `Some(report)` on a cache hit for `(root, head_sha, latest_doc_mtime_secs)`.
/// On a cache miss, schedules a deduplicated background evaluation and returns `None`
/// immediately so UI callers never block on directory walks or git subprocesses.
pub(crate) fn cached_report_nonblocking(root: &Path) -> Option<IndexReport> {
    let head_sha = read_head_sha(root);
    let doc_mtime = latest_docs_mtime_secs(root);
    let key = (root.to_path_buf(), head_sha.clone(), doc_mtime);
    let hit = {
        report_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
    };
    if let Some(report) = hit {
        return Some(report);
    }

    let should_spawn = {
        let mut guard = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(key.clone())
    };
    if should_spawn {
        let root_owned = root.to_path_buf();
        let _ = std::thread::Builder::new()
            .name("codebase-index-eval".into())
            .spawn(move || {
                struct InFlightGuard(CacheKey);
                impl Drop for InFlightGuard {
                    fn drop(&mut self) {
                        in_flight()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&self.0);
                    }
                }
                let _guard = InFlightGuard(key.clone());
                let report = evaluate_project_with_head(&root_owned, head_sha);
                let mut guard = report_cache().lock().unwrap_or_else(|e| e.into_inner());
                if guard.len() >= MAX_CACHE_ENTRIES {
                    guard.clear();
                }
                guard.insert(key, report);
            });
    }
    None
}

/// Non-blocking cached variant of [`evaluate_project`], keyed by
/// `(root, head_sha, latest_doc_mtime_secs)`.
///
/// Never blocks the UI thread: on a cache miss it kicks off a deduplicated
/// background refresh and returns any stale cached report for `root` or a
/// lightweight default report.
pub fn cached_evaluate_project(root: &Path) -> IndexReport {
    if let Some(report) = cached_report_nonblocking(root) {
        return report;
    }
    if let Some(stale) = report_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|((p, _, _), _)| p == root)
        .map(|(_, r)| r.clone())
    {
        return stale;
    }
    IndexReport {
        verdict: IndexVerdict::Skip,
        stats: ProjectStats {
            source_files: 0,
            total_bytes: 0,
            max_depth: 0,
            has_comprehensive_claude_md: false,
        },
        docs_dir: resolve_docs_dir(root),
        head_sha: read_head_sha(root),
        drift_pct: 0,
        changed_files: 0,
        reindex_threshold: STALE_CHANGED_THRESHOLD,
        changed_sample: Vec::new(),
    }
}

/// Synchronous cached variant of [`evaluate_project`] for background callers and tests.
pub(crate) fn cached_evaluate_project_sync(root: &Path) -> IndexReport {
    let head_sha = read_head_sha(root);
    let doc_mtime = latest_docs_mtime_secs(root);
    let key = (root.to_path_buf(), head_sha.clone(), doc_mtime);
    let hit = {
        report_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
    };
    if let Some(report) = hit {
        return report;
    }

    let report = evaluate_project_with_head(root, head_sha);
    let mut guard = report_cache().lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_CACHE_ENTRIES {
        guard.clear();
    }
    guard.insert(key, report.clone());
    report
}

fn evaluate_project_with_head(root: &Path, head_sha: Option<String>) -> IndexReport {
    let walked = walk_source_files(root);
    let source_files = walked.len();
    let total_bytes = walked.iter().map(|f| f.bytes).sum();
    let max_depth = walked.iter().map(|f| f.depth).max().unwrap_or(0);
    let has_comprehensive_claude_md = detect_comprehensive_claude_md(root);

    let stats = ProjectStats {
        source_files,
        total_bytes,
        max_depth,
        has_comprehensive_claude_md,
    };
    let docs_dir = resolve_docs_dir(root);
    let existing = existing_doc_paths(&docs_dir);
    let docs_count = existing.len();
    let reindex_threshold = reindex_threshold_for(source_files);

    let (verdict, drift_pct, changed_files, changed_sample) = if docs_count > 0 {
        let (changed_paths, structural_changes) = collect_changed_since_docs(root, &existing, &walked);
        let changed_files = changed_paths.len();
        let weighted = changed_files + (structural_changes / 2);
        let raw_pct = if weighted >= reindex_threshold {
            100u8
        } else if changed_files == 0 {
            0u8
        } else {
            (((weighted as f64 / reindex_threshold as f64) * 100.0)
                .round()
                .clamp(1.0, 99.0)) as u8
        };
        let mut sample = changed_paths;
        sample.truncate(8);
        if raw_pct >= 100 {
            (
                IndexVerdict::Stale {
                    docs_count,
                    changed_files,
                },
                100,
                changed_files,
                sample,
            )
        } else {
            (
                IndexVerdict::Fresh { docs_count },
                raw_pct,
                changed_files,
                sample,
            )
        }
    } else if is_eligible(&stats) {
        (
            IndexVerdict::Eligible {
                supplement: stats.has_comprehensive_claude_md,
            },
            0,
            0,
            Vec::new(),
        )
    } else {
        (IndexVerdict::Skip, 0, 0, Vec::new())
    };

    IndexReport {
        verdict,
        stats,
        docs_dir,
        head_sha,
        drift_pct,
        changed_files,
        reindex_threshold,
        changed_sample,
    }
}

fn is_eligible(stats: &ProjectStats) -> bool {
    stats.source_files >= 25
        || stats.total_bytes >= 150_000
        || (stats.source_files >= 12 && stats.max_depth >= 3)
}

/// Build a lean, bounded prompt to generate initial `.codebase-indexer/docs/` files.
pub fn index_prompt(root: &Path, report: &IndexReport) -> String {
    let supplement = matches!(
        report.verdict,
        IndexVerdict::Eligible { supplement: true }
    ) || report.stats.has_comprehensive_claude_md;

    let mut out = String::new();
    if supplement {
        out.push_str(
            "Generate gap index docs in `.codebase-indexer/docs/` (`patterns.md`, `decisions.md`, `changelog.md`).\n",
        );
        out.push_str(
            "CLAUDE.md already covers architecture and implementation; skip `architecture.md` and `implementation.md` to avoid drift.\n",
        );
    } else {
        out.push_str(
            "Generate lean index docs in `.codebase-indexer/docs/`: `architecture.md`, `implementation.md`, `patterns.md`, `decisions.md`, `changelog.md`.\n",
        );
    }

    out.push_str(&format!(
        "Project root: {} ({} source files, {} bytes, max depth {})\n",
        root.display(),
        report.stats.source_files,
        report.stats.total_bytes,
        report.stats.max_depth
    ));
    if let Some(sha) = &report.head_sha {
        let short = &sha[..sha.len().min(12)];
        out.push_str(&format!("HEAD: {short}\n"));
    }
    out.push_str(&format!("Target directory: {}\n", report.docs_dir.display()));
    let modules = detect_module_roots(root);
    if !modules.is_empty() {
        out.push_str(&format!("Modules: {}\n", modules.join(", ")));
    }
    out.push_str(concat!(
        "Guidelines:\n",
        "- Inspect structure, manifests, and entry points first; avoid raw-reading every file.\n",
        "- Skip ignored/generated dirs (`.git`, `target`, `node_modules`, `build`, `dist`, `.codebase-indexer`).\n",
        "- Record only verified facts from source and git history; mark unknowns explicitly.\n",
        "- Keep each doc concise and do not generate HTML or savings reports."
    ));

    let remaining = MAX_INDEX_PROMPT_BYTES.saturating_sub(out.len());
    if remaining >= 120 {
        let pack = cached_context_pack(root);
        let summary = pack.summary.trim();
        if !summary.is_empty() {
            let header = "\n\nProject context:\n";
            let budget = remaining.min(MAX_INDEX_MANIFEST_BYTES);
            if let Some(body_budget) = budget.checked_sub(header.len())
                && body_budget >= 40
            {
                let clipped = clamp_summary(summary.to_string(), body_budget);
                if !clipped.is_empty() {
                    out.push_str(header);
                    out.push_str(&clipped);
                }
            }
        }
    }

    let remaining = MAX_INDEX_PROMPT_BYTES.saturating_sub(out.len());
    if remaining >= 120
        && let Some(skeleton) =
            build_l0_skeleton(root, remaining.saturating_sub(2).min(MAX_L0_SKELETON_BYTES))
    {
        out.push_str("\n\n");
        out.push_str(&skeleton);
    }

    clamp_summary(out, MAX_INDEX_PROMPT_BYTES)
}

fn is_entry_file_name(rel_path: &str) -> bool {
    let file_name = Path::new(rel_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    matches!(
        file_name,
        "main.rs"
            | "lib.rs"
            | "mod.rs"
            | "index.ts"
            | "index.tsx"
            | "index.js"
            | "index.jsx"
            | "main.py"
            | "__init__.py"
            | "main.go"
            | "app.rs"
            | "app.ts"
            | "app.tsx"
    )
}

/// Detect top-level module directories (Gradle, Maven, Cargo, Node, Go, or
/// nested `src/` trees) so agents avoid guessing `src/` at the root of a
/// multi-module repository.
fn detect_module_roots(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut modules = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.starts_with('.')
            || matches!(
                name.as_str(),
                "node_modules" | "target" | "dist" | "build" | "vendor" | "out" | "coverage"
            )
        {
            continue;
        }
        let is_module = path.join("src").is_dir()
            || path.join("Cargo.toml").is_file()
            || path.join("package.json").is_file()
            || path.join("build.gradle").is_file()
            || path.join("build.gradle.kts").is_file()
            || path.join("pom.xml").is_file()
            || path.join("go.mod").is_file();
        if is_module {
            modules.push(format!("{name}/"));
        }
    }
    modules.sort();
    modules.truncate(16);
    modules
}

/// Build a bounded zero-token L0 symbol/directory skeleton for `index_prompt`.
fn build_l0_skeleton(root: &Path, max_bytes: usize) -> Option<String> {
    if max_bytes < 80 {
        return None;
    }
    let walked = walk_source_files(root);
    if walked.is_empty() {
        return None;
    }

    let mut by_dir: BTreeMap<&str, Vec<&WalkedFile>> = BTreeMap::new();
    for wf in &walked {
        let dir = wf.rel_path.rsplit_once('/').map(|(d, _)| d).unwrap_or(".");
        by_dir.entry(dir).or_default().push(wf);
    }

    let mut dirs_sorted: Vec<(&str, Vec<&WalkedFile>)> = by_dir.into_iter().collect();
    dirs_sorted.sort_by(|(da, _), (db, _)| {
        let depth_a = if *da == "." { 0 } else { da.matches('/').count() + 1 };
        let depth_b = if *db == "." { 0 } else { db.matches('/').count() + 1 };
        depth_a.cmp(&depth_b).then_with(|| da.cmp(db))
    });

    for (_, files) in &mut dirs_sorted {
        files.sort_by(|a, b| {
            is_entry_file_name(&b.rel_path)
                .cmp(&is_entry_file_name(&a.rel_path))
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });
    }

    let mut out = format!("Codebase L0 skeleton ({} source files):\n", walked.len());
    let modules = detect_module_roots(root);
    if !modules.is_empty() {
        let mod_line = format!("Modules: {}\n", modules.join(", "));
        if out.len() + mod_line.len() <= max_bytes {
            out.push_str(&mod_line);
        }
    }

    let mut dirs_line = String::from("Dirs: ");
    let mut dirs_omitted = 0usize;
    for (idx, (dir, files)) in dirs_sorted.iter().enumerate() {
        let label = if *dir == "." {
            format!(". ({})", files.len())
        } else {
            format!("{dir}/ ({})", files.len())
        };
        let sep = if idx == 0 { "" } else { ", " };
        if dirs_line.len() + sep.len() + label.len() + 24 > max_bytes.min(280) {
            dirs_omitted = dirs_sorted.len() - idx;
            break;
        }
        dirs_line.push_str(sep);
        dirs_line.push_str(&label);
    }
    if dirs_omitted > 0 {
        dirs_line.push_str(&format!(", +{dirs_omitted} more"));
    }
    dirs_line.push('\n');
    if out.len() + dirs_line.len() <= max_bytes {
        out.push_str(&dirs_line);
    }

    let max_per_dir = dirs_sorted.iter().map(|(_, f)| f.len()).max().unwrap_or(0);
    let mut included = 0usize;
    let total_files = walked.len();
    'outer: for round in 0..max_per_dir {
        for (_, files) in &dirs_sorted {
            let Some(wf) = files.get(round) else {
                continue;
            };
            let decls: Vec<String> = load_or_cache_source(wf, false)
                .map(|(_, l0, _)| {
                    l0.lines()
                        .skip(1)
                        .filter(|line| !line.starts_with("USE:["))
                        .take(6)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();

            let line = if decls.is_empty() {
                format!("- {}\n", wf.rel_path)
            } else {
                let joined = decls.join(", ");
                let clipped = if joined.len() > 140 {
                    format!("{}...", truncate_utf8(&joined, 137))
                } else {
                    joined
                };
                format!("- {}: {clipped}\n", wf.rel_path)
            };

            let reserve = if included + 1 < total_files { 28 } else { 0 };
            if out.len() + line.len() + reserve > max_bytes {
                break 'outer;
            }
            out.push_str(&line);
            included += 1;
        }
    }

    let omitted = total_files.saturating_sub(included);
    if omitted > 0 {
        let tail = format!("- ... (+{omitted} more files)\n");
        if out.len() + tail.len() <= max_bytes {
            out.push_str(&tail);
        }
    }

    Some(clamp_summary(out, max_bytes))
}

/// Build a lean, bounded prompt to incrementally update `.codebase-indexer/docs/`.
pub fn update_prompt(root: &Path, report: &IndexReport) -> String {
    let mut out = String::new();
    out.push_str("Update existing index docs in `.codebase-indexer/docs/` for recent changes.\n");
    out.push_str(&format!("Project root: {}\n", root.display()));
    if let IndexVerdict::Stale {
        docs_count,
        changed_files,
    } = report.verdict
    {
        out.push_str(&format!(
            "Index status: {docs_count} docs present, {changed_files} source files changed since last update.\n"
        ));
    }
    if let Some(sha) = &report.head_sha {
        let short = &sha[..sha.len().min(12)];
        out.push_str(&format!("HEAD: {short}\n"));
    }
    if !report.changed_sample.is_empty() {
        let more = report.changed_files.saturating_sub(report.changed_sample.len());
        let suffix = if more > 0 {
            format!(" (+{more} more)")
        } else {
            String::new()
        };
        out.push_str(&format!(
            "Changed files: {}{suffix}\n",
            report.changed_sample.join(", ")
        ));
    }
    out.push_str(concat!(
        "Guidelines:\n",
        "- Read existing files in `.codebase-indexer/docs/` first.\n",
        "- Edit only sections impacted by changed files and direct dependents.\n",
        "- Skip `decisions.md` unless an architectural choice changed; append a dated entry to `changelog.md` and cap `changelog.md` to the latest 10 entries.\n",
        "- Do not re-scan the full codebase or generate HTML/savings reports.\n"
    ));

    let remaining = MAX_PROMPT_BYTES.saturating_sub(out.len());
    if remaining >= 200 {
        if let Some(diff_summary) = summarize_git_diff(root, remaining.min(1400)) {
            out.push('\n');
            out.push_str(&diff_summary);
        } else if let Some(commit_summary) =
            summarize_committed_changes_since_docs(root, remaining.min(900))
        {
            out.push('\n');
            out.push_str(&commit_summary);
        }
    }

    clamp_summary(out, MAX_PROMPT_BYTES)
}

fn summarize_committed_changes_since_docs(root: &Path, max_bytes: usize) -> Option<String> {
    if max_bytes == 0 || !root.ancestors().any(|a| a.join(".git").exists()) {
        return None;
    }
    let latest_doc_mtime = latest_docs_mtime(root)?;
    let since_arg = chrono::DateTime::<chrono::Utc>::from(latest_doc_mtime).to_rfc3339();
    let out = git_cmd(root)
        .args([
            "log",
            &format!("--since={since_arg}"),
            "--stat",
            "--oneline",
            "--no-color",
            "-n",
            "15",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let summary = format!("Committed changes since last index:\n{trimmed}");
    Some(clamp_summary(summary, max_bytes))
}

/// Extract L0 structure (imports + declarations) for a single source file.
pub fn extract_l0(rel_path: &str, code: &str) -> String {
    let mut imports = Vec::new();
    let mut decls = Vec::new();

    for raw_line in code.lines() {
        let line = raw_line.trim();
        if line.is_empty() || is_comment_line(line) {
            continue;
        }
        if is_import_line(line) {
            if imports.len() < 8 {
                imports.push(collapse_whitespace(line));
            }
            continue;
        }
        if decls.len() < 24
            && let Some(decl) = parse_decl(line)
        {
            decls.push(decl);
        }
    }

    let mut body = Vec::new();
    if !imports.is_empty() {
        body.push(format!("USE:[{}]", imports.join(", ")));
    }
    body.extend(decls);

    if body.is_empty() {
        rel_path.to_string()
    } else {
        format!("{rel_path}\n{}", body.join("\n"))
    }
}

/// Extract L1 compressed behavior (L0 + deduplicated control-flow signals) for a source file.
pub fn extract_l1(rel_path: &str, code: &str) -> String {
    extract_l1_impl(rel_path, code, false)
}

/// Extract L1 compressed behavior with 1-based line numbers (`L<line>: ...`) so agents
/// and surgical preflight can jump straight to exact line ranges.
pub fn extract_numbered_outline(rel_path: &str, code: &str) -> String {
    extract_l1_impl(rel_path, code, true)
}

fn extract_l1_impl(rel_path: &str, code: &str, include_line_numbers: bool) -> String {
    let mut lines = Vec::new();
    let mut seen = HashSet::new();

    lines.push(rel_path.to_string());

    let push_unique = |lines: &mut Vec<String>,
                       seen: &mut HashSet<String>,
                       line_no: usize,
                       item: String| {
        if lines.len() < 140 && seen.insert(item.clone()) {
            if include_line_numbers {
                lines.push(format!("L{line_no}: {item}"));
            } else {
                lines.push(item);
            }
        }
    };

    for (idx, raw_line) in code.lines().enumerate() {
        if lines.len() >= 140 {
            break;
        }
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || is_comment_line(line) {
            continue;
        }
        if is_import_line(line) {
            let clipped = truncate_utf8(&collapse_whitespace(line), 120).to_string();
            push_unique(&mut lines, &mut seen, line_no, format!("USE:{clipped}"));
            continue;
        }
        if let Some(decl) = parse_decl(line) {
            push_unique(&mut lines, &mut seen, line_no, format!("OUT {decl}"));
            continue;
        }
        if let Some(tag) = first_control_tag(line) {
            let compact = collapse_whitespace(line);
            let clipped = truncate_utf8(&compact, 100);
            push_unique(&mut lines, &mut seen, line_no, format!("{tag}:{clipped}"));
        }
    }

    lines.join("\n")
}

/// Find `symbol` (fn/struct/enum/impl/class/interface/const/def/function/export) in `code`
/// using brace-or-indent scope tracking and return `(start_line_1based, end_line_1based, numbered_slice)`.
pub fn extract_symbol_slice(
    rel_path: &str,
    code: &str,
    symbol: &str,
    max_lines: usize,
) -> Option<(usize, usize, String)> {
    let target = symbol.trim();
    if target.is_empty() || max_lines == 0 {
        return None;
    }
    let lines: Vec<&str> = code.lines().collect();
    if lines.is_empty() {
        return None;
    }

    let start_idx = lines.iter().position(|raw| {
        let trimmed = raw.trim();
        !trimmed.is_empty() && !is_comment_line(trimmed) && decl_matches_symbol(trimmed, target)
    })?;

    let use_indent_scope = is_python_path(rel_path) && !lines[start_idx].contains('{');
    let end_idx = if use_indent_scope {
        scan_indent_scope(&lines, start_idx, max_lines)
    } else {
        scan_brace_scope(&lines, start_idx, max_lines)
    };

    let numbered = (start_idx..=end_idx)
        .map(|i| format!("{}: {}", i + 1, lines[i]))
        .collect::<Vec<_>>()
        .join("\n");
    Some((start_idx + 1, end_idx + 1, numbered))
}

fn is_python_path(rel_path: &str) -> bool {
    Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("py") || ext.eq_ignore_ascii_case("pyi"))
}

fn decl_matches_symbol(trimmed: &str, symbol: &str) -> bool {
    if let Some(decl) = parse_decl(trimmed)
        && let Some((kind, name)) = decl.split_once(':')
    {
        if name == symbol {
            return true;
        }
        if kind == "IMPL"
            && let Some((trait_part, type_part)) = name.split_once(" for ")
            && (type_part.trim() == symbol || trait_part.trim() == symbol)
        {
            return true;
        }
    }

    // Also match Rust `const`/`static` and non-exported JS/TS `const`/`let`/`var`.
    let mut rest = trimmed;
    loop {
        let before = rest;
        if let Some(after) = strip_pub_prefix(rest) {
            rest = after;
            continue;
        }
        if let Some(after) = strip_word(rest, "export") {
            rest = strip_word(after, "default").unwrap_or(after);
            continue;
        }
        if let Some(after) = strip_word(rest, "declare") {
            rest = after;
            continue;
        }
        if rest == before {
            break;
        }
    }
    for kw in ["const", "static", "let", "var"] {
        if let Some(after) = strip_word(rest, kw)
            && extract_ident(after) == Some(symbol)
        {
            return true;
        }
    }
    false
}

fn scan_brace_scope(lines: &[&str], start_idx: usize, max_lines: usize) -> usize {
    let limit_idx = (start_idx + max_lines - 1).min(lines.len() - 1);
    let mut depth = 0i32;
    let mut saw_open = false;
    let mut paren_bracket_depth = 0i32;

    for (idx, line) in lines.iter().enumerate().take(limit_idx + 1).skip(start_idx) {
        let (delta, opened, closed_stmt, next_pb_depth) =
            scan_line_braces(line, depth, saw_open, paren_bracket_depth);
        depth += delta;
        paren_bracket_depth = next_pb_depth;
        if opened {
            saw_open = true;
        }
        if (saw_open && depth <= 0) || (!saw_open && closed_stmt && depth == 0) {
            return idx;
        }
    }
    limit_idx
}

fn scan_line_braces(
    line: &str,
    initial_depth: i32,
    initial_saw_open: bool,
    initial_paren_bracket_depth: i32,
) -> (i32, bool, bool, i32) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut delta = 0i32;
    let mut saw_open = initial_saw_open;
    let mut closed_stmt = false;
    let mut paren_bracket_depth = initial_paren_bracket_depth;
    let mut quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        }
        match b {
            b'"' | b'`' => quote = Some(b),
            b'\'' => {
                // Only treat `'` as a char literal when a matching closing `'` appears within 2–4 bytes
                // (e.g. `'x'`, `'α'`, `'\n'`), so Rust lifetimes like `'a` are not treated as quotes.
                if let Some(ch) = line[i + 1..].chars().next() {
                    if ch == '\\' {
                        if bytes.get(i + 3) == Some(&b'\'') {
                            i += 4;
                            continue;
                        }
                        if bytes.get(i + 5) == Some(&b'\'') {
                            i += 6;
                            continue;
                        }
                    } else if ch != '\'' {
                        let close_idx = i + 1 + ch.len_utf8();
                        if bytes.get(close_idx) == Some(&b'\'') {
                            i = close_idx + 1;
                            continue;
                        }
                    }
                }
            }
            b'(' | b'[' => paren_bracket_depth += 1,
            b')' | b']' => paren_bracket_depth = (paren_bracket_depth - 1).max(0),
            b'{' => {
                delta += 1;
                saw_open = true;
            }
            b'}' => delta -= 1,
            b';' if !saw_open && initial_depth + delta == 0 && paren_bracket_depth == 0 => {
                closed_stmt = true;
            }
            _ => {}
        }
        i += 1;
    }
    (delta, saw_open, closed_stmt, paren_bracket_depth)
}

fn scan_indent_scope(lines: &[&str], start_idx: usize, max_lines: usize) -> usize {
    let limit_idx = (start_idx + max_lines - 1).min(lines.len() - 1);
    let base_indent = lines[start_idx].chars().take_while(|c| c.is_whitespace()).count();
    let mut last_content = start_idx;

    for (idx, line) in lines.iter().enumerate().take(limit_idx + 1).skip(start_idx + 1) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = line.chars().take_while(|c| c.is_whitespace()).count();
        if indent <= base_indent {
            return last_content;
        }
        last_content = idx;
    }
    last_content
}

fn load_or_cache_source(wf: &WalkedFile, require_valid_utf8: bool) -> Option<(Arc<str>, Arc<str>, usize)> {
    if wf.bytes > MAX_SOURCE_FILE_BYTES {
        return None;
    }
    let meta = fs::metadata(&wf.abs_path).ok()?;
    let bytes_len = meta.len();
    if bytes_len > MAX_SOURCE_FILE_BYTES {
        return None;
    }
    let mtime_key = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs(), d.subsec_nanos()));

    if let Some((mtime_secs, mtime_nanos)) = mtime_key {
        let hit = {
            let guard = l0_file_cache().lock().unwrap_or_else(|e| e.into_inner());
            guard.get(&wf.abs_path).and_then(|entry| {
                (entry.mtime_secs == mtime_secs
                    && entry.mtime_nanos == mtime_nanos
                    && entry.bytes == bytes_len
                    && entry.l0.lines().next() == Some(wf.rel_path.as_str()))
                .then(|| entry.clone())
            })
        };
        if let Some(entry) = hit {
            if let Some(code) = entry.code {
                return Some((code, entry.l0, entry.raw_tokens));
            }
            let bytes = fs::read(&wf.abs_path).ok()?;
            if bytes.contains(&0) {
                return None;
            }
            if require_valid_utf8 && std::str::from_utf8(&bytes).is_err() {
                return None;
            }
            let code_cow = String::from_utf8_lossy(&bytes);
            let code: Arc<str> = Arc::from(code_cow.as_ref());
            return Some((code, entry.l0, entry.raw_tokens));
        }
    }

    let bytes = fs::read(&wf.abs_path).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    if require_valid_utf8 && std::str::from_utf8(&bytes).is_err() {
        return None;
    }
    let code_cow = String::from_utf8_lossy(&bytes);
    let raw_tokens = estimate_tokens(&code_cow);
    let l0: Arc<str> = Arc::from(extract_l0(&wf.rel_path, &code_cow));
    let code: Arc<str> = Arc::from(code_cow.as_ref());

    if let Some((mtime_secs, mtime_nanos)) = mtime_key {
        let cached_code = (bytes_len <= MAX_CACHED_CODE_BYTES).then(|| Arc::clone(&code));
        let mut guard = l0_file_cache().lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_L0_CACHE_ENTRIES && !guard.contains_key(&wf.abs_path) {
            guard.clear();
        }
        guard.insert(
            wf.abs_path.clone(),
            CachedFileL0 {
                mtime_secs,
                mtime_nanos,
                bytes: bytes_len,
                raw_tokens,
                l0: Arc::clone(&l0),
                code: cached_code,
            },
        );
    }

    Some((code, l0, raw_tokens))
}

/// Walk `root` and warm the in-memory per-file L0 cache for every valid UTF-8/non-binary
/// source file up to `MAX_SOURCE_FILE_BYTES`, returning the count of indexed source files.
pub fn warm_l0_index(root: &Path) -> usize {
    let walked = walk_source_files(root);
    let mut indexed = 0usize;
    for wf in walked {
        if load_or_cache_source(&wf, true).is_some() {
            indexed += 1;
        }
    }
    let root_bg = root.to_path_buf();
    std::thread::spawn(move || {
        let _ = sync_index_db(&root_bg);
    });
    indexed
}

/// Infer a [`TaskLens`] from a natural-language user prompt using lightweight keyword heuristics.
pub fn infer_task_lens(prompt: &str) -> TaskLens {
    const DEBUG_WORDS: &[&str] = &[
        "debug",
        "bug",
        "error",
        "errors",
        "crash",
        "crashes",
        "fail",
        "fails",
        "failing",
        "failure",
        "fix",
        "fixing",
        "panic",
        "exception",
        "broken",
        "stacktrace",
        "traceback",
    ];
    const REFACTOR_WORDS: &[&str] = &[
        "refactor",
        "refactoring",
        "rename",
        "renaming",
        "extract",
        "cleanup",
        "migrate",
        "migration",
        "restructure",
        "reorganize",
    ];
    const REVIEW_WORDS: &[&str] = &["review", "reviewing", "pr", "diff", "audit", "auditing"];

    let mut debug_hits = 0usize;
    let mut refactor_hits = 0usize;
    let mut review_hits = 0usize;

    let mut word = String::new();
    let flush = |w: &mut String, d: &mut usize, rf: &mut usize, rv: &mut usize| {
        if w.is_empty() {
            return;
        }
        if DEBUG_WORDS.contains(&w.as_str()) {
            *d += 1;
        }
        if REFACTOR_WORDS.contains(&w.as_str()) {
            *rf += 1;
        }
        if REVIEW_WORDS.contains(&w.as_str()) {
            *rv += 1;
        }
        w.clear();
    };

    for ch in prompt.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            word.push(ch.to_ascii_lowercase());
        } else {
            flush(&mut word, &mut debug_hits, &mut refactor_hits, &mut review_hits);
        }
    }
    flush(&mut word, &mut debug_hits, &mut refactor_hits, &mut review_hits);

    let max_hits = debug_hits.max(refactor_hits).max(review_hits);
    if max_hits == 0 {
        return TaskLens::Default;
    }
    if debug_hits == max_hits {
        TaskLens::Debug
    } else if refactor_hits == max_hits {
        TaskLens::Refactor
    } else {
        TaskLens::Review
    }
}

/// Find test files in `root` that likely cover `source_files` via naming conventions
/// (`foo_test.*`, `foo.test.*`, `foo.spec.*`, `test_foo.*`, `tests/*foo*`) and lightweight
/// import/reference scanning.
pub fn covering_test_files_for(root: &Path, source_files: &[String], limit: usize) -> Vec<String> {
    if source_files.is_empty() || limit == 0 {
        return Vec::new();
    }

    let mut source_set: HashSet<String> = HashSet::new();
    let mut stems: Vec<String> = Vec::new();
    let mut stem_seen: HashSet<String> = HashSet::new();

    for raw in source_files {
        let norm = raw
            .trim()
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_string();
        if norm.is_empty() {
            continue;
        }
        source_set.insert(norm.clone());
        let path = Path::new(&norm);
        let raw_stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let chosen = if matches!(raw_stem.as_str(), "mod" | "index" | "__init__" | "lib" | "main") {
            path.parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or(raw_stem)
        } else {
            raw_stem
        };
        if chosen.len() >= 2 && stem_seen.insert(chosen.clone()) {
            stems.push(chosen);
        }
    }

    if stems.is_empty() {
        return Vec::new();
    }

    let walked = walk_source_files(root);
    let mut scored: Vec<(f64, String)> = Vec::new();

    for wf in &walked {
        if source_set.contains(&wf.rel_path) {
            continue;
        }
        if !is_test_file_path(&wf.rel_path) {
            continue;
        }

        let rel_lower = wf.rel_path.to_ascii_lowercase();
        let file_name = Path::new(&rel_lower)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let stripped_stem = strip_test_affixes(file_name);
        let in_tests_dir = is_in_test_dir(&rel_lower);

        let mut score = 0.0_f64;
        for stem in &stems {
            if stripped_stem == *stem {
                score += 10.0;
            } else if in_tests_dir && file_name.contains(stem.as_str()) {
                score += 6.0;
            } else if file_name.contains(stem.as_str()) {
                score += 4.0;
            }
        }

        if let Some((code, l0, _)) = load_or_cache_source(wf, false) {
            for stem in &stems {
                if contains_ascii_ci(&l0, stem) {
                    score += 3.0;
                } else if contains_ascii_ci(&code, stem) {
                    score += 1.5;
                }
            }
        }

        if score > 0.0 {
            scored.push((score, wf.rel_path.clone()));
        }
    }

    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.truncate(limit);
    scored.into_iter().map(|(_, p)| p).collect()
}

fn is_in_test_dir(rel_lower: &str) -> bool {
    rel_lower.starts_with("tests/")
        || rel_lower.starts_with("test/")
        || rel_lower.starts_with("__tests__/")
        || rel_lower.starts_with("spec/")
        || rel_lower.contains("/tests/")
        || rel_lower.contains("/test/")
        || rel_lower.contains("/__tests__/")
        || rel_lower.contains("/spec/")
}

fn is_test_file_path(rel_path: &str) -> bool {
    let rel_lower = rel_path.to_ascii_lowercase();
    if is_in_test_dir(&rel_lower) {
        return true;
    }
    let file_name = Path::new(&rel_lower)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    stem.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_spec")
        || stem.ends_with(".test")
        || stem.ends_with(".spec")
}

fn strip_test_affixes(file_name_lower: &str) -> String {
    let mut stem = Path::new(file_name_lower)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    for suffix in [".test", ".spec", "_test", "_spec", "_tests"] {
        if let Some(s) = stem.strip_suffix(suffix) {
            stem = s.to_string();
            break;
        }
    }
    for prefix in ["test_", "spec_"] {
        if let Some(s) = stem.strip_prefix(prefix) {
            stem = s.to_string();
            break;
        }
    }
    stem
}

/// Lexically rank gitignored source files against `query` and pack top entries within `token_budget`.
pub fn pack_context(root: &Path, query: &str, token_budget: usize, max_files: usize) -> String {
    pack_context_with_lens(root, query, token_budget, max_files, TaskLens::Default)
}

/// Query SQLite `files_fts` for top candidate relative paths matching `terms` in <2ms,
/// returning `None` when `index.db` or FTS5 isn't populated so callers fall back to walking disk.
fn fts5_candidate_files(root: &Path, terms: &[String], limit: usize) -> Option<Vec<WalkedFile>> {
    if terms.is_empty() || limit == 0 {
        return None;
    }
    let db_path = resolve_index_db(root);
    if !db_path.is_file() {
        return None;
    }
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = rusqlite::Connection::open_with_flags(&db_path, flags).ok()?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(50));
    let fts_query = terms
        .iter()
        .filter(|t| t.len() >= 2)
        .take(8)
        .map(|t| {
            let clean: String = t
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            format!("\"{clean}\"*")
        })
        .filter(|q| q.len() > 3)
        .collect::<Vec<_>>()
        .join(" OR ");
    if fts_query.is_empty() {
        return None;
    }
    let mut stmt = conn
        .prepare(
            "SELECT path FROM files_fts WHERE files_fts MATCH ?1 ORDER BY bm25(files_fts) LIMIT ?2",
        )
        .ok()?;
    let rows = stmt
        .query_map(rusqlite::params![fts_query, limit as i64], |r| {
            r.get::<_, String>(0)
        })
        .ok()?;
    let mut out = Vec::new();
    for rel in rows.flatten() {
        let abs_path = root.join(&rel);
        let Ok(meta) = fs::metadata(&abs_path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let depth = rel.split('/').filter(|p| !p.is_empty()).count();
        out.push(WalkedFile {
            abs_path,
            rel_path: rel,
            bytes: meta.len(),
            depth,
            mtime: meta.modified().ok(),
        });
    }
    (!out.is_empty()).then_some(out)
}

/// Rank gitignored source files against `query` using lexical matching, shared SQLite
/// telemetry boosts, and a task-specific [`TaskLens`], packing top entries within `token_budget`.
pub fn pack_context_with_lens(
    root: &Path,
    query: &str,
    token_budget: usize,
    max_files: usize,
    lens: TaskLens,
) -> String {
    if token_budget == 0 || max_files == 0 || query.trim().is_empty() {
        return String::new();
    }

    let terms = tokenize_query(query);
    let q_lower = query.trim().to_ascii_lowercase();
    if terms.is_empty() && q_lower.len() < 2 {
        return String::new();
    }

    struct ScoredCandidate {
        rel_path: String,
        code: Arc<str>,
        l0: Arc<str>,
        score: f64,
        raw_tokens: usize,
    }

    let telemetry_boosts = read_telemetry_boosts(root);
    let modified_files = if lens == TaskLens::Review {
        changed_files_for_note_sha(root, None)
    } else {
        HashSet::new()
    };

    let walked = fts5_candidate_files(root, &terms, (max_files * 8).max(32))
        .unwrap_or_else(|| walk_source_files(root));
    let mut scored = Vec::new();

    for wf in walked {
        let Some((code, l0, raw_tokens)) = load_or_cache_source(&wf, false) else {
            continue;
        };
        let Some(base_score) = lexical_score(&q_lower, &terms, &wf.rel_path, &l0, &code, raw_tokens)
        else {
            continue;
        };

        let telemetry = telemetry_boosts.get(&wf.rel_path).copied().unwrap_or(0.0);
        let telemetry_weight = if lens == TaskLens::Debug { 1.5 } else { 0.75 };
        let lens_bonus = match lens {
            TaskLens::Default => 0.0,
            TaskLens::Debug => {
                const DEBUG_KWS: &[&str] = &["error", "fail", "panic", "retry", "catch", "exception"];
                let hits = DEBUG_KWS
                    .iter()
                    .filter(|kw| contains_ascii_ci(&code, kw))
                    .count();
                hits as f64 * 0.75
            }
            TaskLens::Refactor => {
                let decl_count = l0.lines().skip(1).count();
                ((decl_count as f64).ln_1p() * 1.2).min(3.0)
            }
            TaskLens::Review => {
                if modified_files.contains(&wf.rel_path) {
                    3.0
                } else {
                    0.0
                }
            }
        };

        let score = base_score + (telemetry * telemetry_weight) + lens_bonus;
        scored.push(ScoredCandidate {
            rel_path: wf.rel_path,
            code,
            l0,
            score,
            raw_tokens,
        });
    }

    if scored.is_empty() {
        return String::new();
    }

    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.raw_tokens.cmp(&b.raw_tokens))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    scored.truncate(max_files);

    struct PackedEntry {
        rel_path: String,
        code: Arc<str>,
        layer: &'static str,
        text: String,
    }

    let mut entries: Vec<PackedEntry> = Vec::new();
    for cand in scored {
        let mut attempt: Vec<PackedEntry> = entries
            .iter()
            .map(|e| PackedEntry {
                rel_path: e.rel_path.clone(),
                code: Arc::clone(&e.code),
                layer: e.layer,
                text: e.text.clone(),
            })
            .collect();
        attempt.push(PackedEntry {
            rel_path: cand.rel_path.clone(),
            code: Arc::clone(&cand.code),
            layer: "L0",
            text: cand.l0.to_string(),
        });

        let rendered = render_packed_entries(
            &attempt
                .iter()
                .map(|e| (e.layer, e.rel_path.as_str(), e.text.as_str()))
                .collect::<Vec<_>>(),
        );
        if estimate_tokens(&rendered) <= token_budget {
            entries.push(PackedEntry {
                rel_path: cand.rel_path,
                code: cand.code,
                layer: "L0",
                text: cand.l0.to_string(),
            });
        } else if entries.is_empty() {
            // Even the top-ranked file's L0 exceeded token_budget: clip lines until it fits.
            let lines: Vec<&str> = cand.l0.lines().collect();
            for take in (1..=lines.len()).rev() {
                let clipped = lines[..take].join("\n");
                let candidate_out = render_packed_entries(&[("L0", &cand.rel_path, &clipped)]);
                if estimate_tokens(&candidate_out) <= token_budget {
                    entries.push(PackedEntry {
                        rel_path: cand.rel_path,
                        code: cand.code,
                        layer: "L0",
                        text: clipped,
                    });
                    break;
                }
            }
            break;
        }
    }

    if entries.is_empty() {
        return String::new();
    }

    // Upgrade highest-ranked entries from L0 to numbered L1 whenever remaining budget allows
    // so agents can jump straight to exact line ranges with `ast_slice` without full-file reads.
    for idx in 0..entries.len() {
        let l1 = extract_numbered_outline(&entries[idx].rel_path, &entries[idx].code);
        let candidate_views: Vec<(&'static str, &str, &str)> = entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                if i == idx {
                    ("L1", e.rel_path.as_str(), l1.as_str())
                } else {
                    (e.layer, e.rel_path.as_str(), e.text.as_str())
                }
            })
            .collect();
        let candidate_out = render_packed_entries(&candidate_views);
        if estimate_tokens(&candidate_out) <= token_budget {
            entries[idx].layer = "L1";
            entries[idx].text = l1;
        } else {
            let pruned = prune_code_for_query(&entries[idx].code, query, token_budget / entries.len().max(1));
            if !pruned.is_empty() {
                let pruned_views: Vec<(&'static str, &str, &str)> = entries
                    .iter()
                    .enumerate()
                    .map(|(i, e)| {
                        if i == idx {
                            ("L2P", e.rel_path.as_str(), pruned.as_str())
                        } else {
                            (e.layer, e.rel_path.as_str(), e.text.as_str())
                        }
                    })
                    .collect();
                let pruned_out = render_packed_entries(&pruned_views);
                if estimate_tokens(&pruned_out) <= token_budget {
                    entries[idx].layer = "L2P";
                    entries[idx].text = pruned;
                }
            }
        }
    }

    let final_views: Vec<(&'static str, &str, &str)> = entries
        .iter()
        .map(|e| (e.layer, e.rel_path.as_str(), e.text.as_str()))
        .collect();
    render_packed_entries(&final_views)
}

fn render_packed_entries(entries: &[(&'static str, &str, &str)]) -> String {
    let mut out = format!("Ranked context ({} files):\n", entries.len());
    for (idx, (layer, path, body)) in entries.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&format!("--- [{layer}] {path} ---\n{body}\n"));
    }
    out
}

/// Pack an instant one-shot cold-review bundle for `root`:
/// 1. Modified & untracked files from `git status --porcelain`
/// 2. Bounded unified diff summary (`summarize_unified_diff`) for tracked changes
/// 3. Numbered L1 outlines (`extract_numbered_outline`) for new untracked source files
/// 4. Covering test files (`covering_test_files_for`) for changed source files
pub fn build_review_context(root: &Path, max_bytes: usize) -> Result<String, String> {
    let budget = max_bytes.clamp(4_096, 65_536);
    let status_out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "-uall"])
        .output()
        .map_err(|e| format!("Failed to run git status in {}: {e}", root.display()))?;
    if !status_out.status.success() {
        return Err(format!(
            "{} is not a Git repository or git status failed.",
            root.display()
        ));
    }

    let status_text = String::from_utf8_lossy(&status_out.stdout);
    let mut tracked_changed: Vec<(String, String)> = Vec::new();
    let mut untracked_files: Vec<String> = Vec::new();

    for raw_line in status_text.lines() {
        if raw_line.len() < 4 {
            continue;
        }
        let code = &raw_line[..2];
        let mut rel = raw_line[3..].trim();
        if let Some((_, renamed)) = rel.rsplit_once(" -> ") {
            rel = renamed.trim();
        }
        let rel = rel.trim_matches('"').to_string();
        if rel.is_empty() || rel.starts_with(".codebase-indexer/") {
            continue;
        }
        if code == "??" {
            untracked_files.push(rel);
        } else {
            tracked_changed.push((code.trim().to_string(), rel));
        }
    }

    if tracked_changed.is_empty() && untracked_files.is_empty() {
        return Ok(format!(
            "Review context for {}: working tree is clean (no modified or untracked files).",
            root.display()
        ));
    }

    let mut out = String::new();
    out.push_str(&format!(
        "# Review Context ({})\n## Changed Files ({} tracked, {} untracked)\n",
        root.display(),
        tracked_changed.len(),
        untracked_files.len()
    ));

    let mut all_changed_paths: Vec<String> = Vec::new();
    for (code, rel) in &tracked_changed {
        let lines_hint = fs::read_to_string(root.join(rel))
            .ok()
            .map(|c| format!(" ({} lines)", c.lines().count()))
            .unwrap_or_default();
        out.push_str(&format!("- [{code}] {rel}{lines_hint}\n"));
        all_changed_paths.push(rel.clone());
    }
    for rel in &untracked_files {
        let lines_hint = fs::read_to_string(root.join(rel))
            .ok()
            .map(|c| format!(" ({} lines)", c.lines().count()))
            .unwrap_or_default();
        out.push_str(&format!("- [NEW] {rel}{lines_hint}\n"));
        all_changed_paths.push(rel.clone());
    }

    let covering_tests = covering_test_files_for(root, &all_changed_paths, 8);
    if !covering_tests.is_empty() {
        out.push_str("\n## Covering Tests\n");
        for test_path in &covering_tests {
            out.push_str(&format!("- {test_path}\n"));
        }
    }

    // Tracked unified diff against HEAD (fallback to plain `git diff` if repo has no HEAD commit yet).
    let diff_out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["diff", "HEAD", "--", ".", ":(exclude).codebase-indexer"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .or_else(|| {
            Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["diff", "--", ".", ":(exclude).codebase-indexer"])
                .output()
                .ok()
                .filter(|o| o.status.success())
        });

    let remaining_for_body = budget.saturating_sub(out.len()).saturating_sub(180);
    let diff_budget = if untracked_files.is_empty() {
        remaining_for_body
    } else {
        (remaining_for_body * 55) / 100
    };

    if let Some(diff_output) = diff_out {
        let diff_text = String::from_utf8_lossy(&diff_output.stdout);
        let summary = summarize_unified_diff(&diff_text, diff_budget);
        if !summary.trim().is_empty() {
            out.push_str("\n## Tracked Diff Summary\n");
            out.push_str(&summary);
            if !out.ends_with('\n') {
                out.push('\n');
            }
        }
    }

    if !untracked_files.is_empty() {
        let outline_budget = budget.saturating_sub(out.len()).saturating_sub(160);
        if outline_budget > 200 {
            out.push_str("\n## New File Numbered Outlines\n");
            let mut used = 0usize;
            for rel in &untracked_files {
                if used >= outline_budget {
                    out.push_str("... [remaining new file outlines truncated; inspect via batched ast_slice]\n");
                    break;
                }
                let abs = root.join(rel);
                let Ok(meta) = fs::metadata(&abs) else {
                    continue;
                };
                if !meta.is_file() || meta.len() > 512 * 1024 {
                    continue;
                }
                let Ok(content) = fs::read_to_string(&abs) else {
                    continue;
                };
                let outline = extract_numbered_outline(rel, &content);
                let block = format!("--- {rel} ---\n{outline}\n");
                if used + block.len() > outline_budget {
                    let take = outline_budget.saturating_sub(used);
                    if take > 64 {
                        let mut end = take.min(block.len());
                        while end > 0 && !block.is_char_boundary(end) {
                            end -= 1;
                        }
                        out.push_str(&block[..end]);
                        out.push_str("\n... [outline clipped; inspect via ast_slice]\n");
                    }
                    break;
                }
                out.push_str(&block);
                used += block.len();
            }
        }
    }

    out.push_str("\n(Tip: batch follow-up symbol/line reads in a single `ast_slice(slices=[...])` call.)\n");
    Ok(out)
}

/// Summarize a unified diff into bounded L2 hunk/control-flow context.
pub fn summarize_unified_diff(diff_text: &str, max_bytes: usize) -> String {
    if max_bytes == 0 || diff_text.trim().is_empty() {
        return String::new();
    }

    struct HunkSummary {
        start_line: usize,
        end_line: usize,
        changed: Vec<String>,
        control_signals: Vec<&'static str>,
        function_scope: Option<String>,
    }

    struct FileSummary {
        file: String,
        hunks: Vec<HunkSummary>,
    }

    let mut files: Vec<FileSummary> = Vec::new();
    let mut file_indices: HashMap<String, usize> = HashMap::new();
    let mut pending_old_file: Option<String> = None;
    let mut current_file_idx: Option<usize> = None;

    for raw in diff_text.lines() {
        if let Some(old) = raw.strip_prefix("--- a/") {
            pending_old_file = Some(old.to_string());
            continue;
        }
        if raw.starts_with("--- /dev/null") {
            pending_old_file = None;
            continue;
        }
        if let Some(new_path) = raw.strip_prefix("+++ b/") {
            let idx = *file_indices.entry(new_path.to_string()).or_insert_with(|| {
                files.push(FileSummary {
                    file: new_path.to_string(),
                    hunks: Vec::new(),
                });
                files.len() - 1
            });
            current_file_idx = Some(idx);
            pending_old_file = None;
            continue;
        }
        if raw.starts_with("+++ /dev/null") {
            if let Some(old_path) = pending_old_file.take() {
                let idx = *file_indices.entry(old_path.clone()).or_insert_with(|| {
                    files.push(FileSummary {
                        file: old_path,
                        hunks: Vec::new(),
                    });
                    files.len() - 1
                });
                current_file_idx = Some(idx);
            } else {
                current_file_idx = None;
            }
            continue;
        }

        if let Some((start_line, end_line, header_ctx)) = parse_hunk_header(raw) {
            if let Some(fidx) = current_file_idx {
                let function_scope = header_ctx.and_then(extract_scope_hint);
                files[fidx].hunks.push(HunkSummary {
                    start_line,
                    end_line,
                    changed: Vec::new(),
                    control_signals: Vec::new(),
                    function_scope,
                });
            }
            continue;
        }

        let Some(fidx) = current_file_idx else {
            continue;
        };
        let Some(hunk) = files[fidx].hunks.last_mut() else {
            continue;
        };

        if (raw.starts_with('+') || raw.starts_with('-'))
            && !raw.starts_with("+++")
            && !raw.starts_with("---")
        {
            let sign = &raw[..1];
            let trimmed = raw[1..].trim();
            if trimmed.is_empty() {
                continue;
            }
            if hunk.changed.len() < 12 {
                let compact = collapse_whitespace(trimmed);
                let clipped = truncate_utf8(&compact, 160);
                hunk.changed.push(format!("{sign}{clipped}"));
            }
            for tag in all_control_tags(trimmed) {
                if !hunk.control_signals.contains(&tag) {
                    hunk.control_signals.push(tag);
                }
            }
            if hunk.function_scope.is_none() {
                hunk.function_scope = extract_scope_hint(trimmed);
            }
        } else if let Some(ctx) = raw.strip_prefix(' ')
            && hunk.function_scope.is_none()
        {
            hunk.function_scope = extract_scope_hint(ctx.trim());
        }
    }

    files.retain(|f| !f.hunks.is_empty());
    if files.is_empty() {
        return String::new();
    }

    let mut out = format!(
        "Diff summary ({} {}):\n",
        files.len(),
        if files.len() == 1 { "file" } else { "files" }
    );

    for f in &files {
        out.push_str(&format!("file: {}\n", f.file));
        for h in &f.hunks {
            out.push_str("  @@ +");
            out.push_str(&h.start_line.to_string());
            if h.end_line > h.start_line {
                out.push_str(&format!("..{}", h.end_line));
            }
            if let Some(scope) = &h.function_scope {
                out.push_str(&format!(" ({scope})"));
            }
            if !h.control_signals.is_empty() {
                out.push_str(&format!(" [{}]", h.control_signals.join(", ")));
            }
            out.push('\n');
            for line in &h.changed {
                out.push_str(&format!("    {line}\n"));
            }
        }
    }

    clamp_summary(out, max_bytes)
}

/// Run `git diff` in `root` and return a bounded L2 diff summary when changes exist.
pub fn summarize_git_diff(root: &Path, max_bytes: usize) -> Option<String> {
    if max_bytes == 0 {
        return None;
    }

    let diff_text = run_git_diff(root)?;
    let summary = summarize_unified_diff(&diff_text, max_bytes);
    if summary.is_empty() {
        None
    } else {
        Some(summary)
    }
}

fn format_docs_dir_label(root: &Path, docs_dir: &Path) -> String {
    if docs_dir == root.join(".codebase-indexer").join("docs") {
        return ".codebase-indexer/docs/".to_string();
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && let Ok(rel) = docs_dir.strip_prefix(&home)
    {
        let rel_str = rel.to_string_lossy();
        let trimmed = rel_str.trim_matches('/');
        return if trimmed.is_empty() {
            "~/".to_string()
        } else {
            format!("~/{trimmed}/")
        };
    }
    let raw = docs_dir.to_string_lossy();
    let trimmed = raw.trim_end_matches('/');
    format!("{trimmed}/")
}

/// Load a compact pointer and key architecture/patterns lines from resolved index docs.
pub fn load_docs_excerpt(root: &Path, max_bytes: usize) -> Option<String> {
    let home = indexer_home_from_env();
    load_docs_excerpt_with_home(root, max_bytes, home.as_deref())
}

fn load_docs_excerpt_with_home(
    root: &Path,
    max_bytes: usize,
    indexer_home: Option<&Path>,
) -> Option<String> {
    if max_bytes == 0 {
        return None;
    }
    let docs_dir = resolve_store_base_with_home(root, indexer_home).join("docs");
    if !docs_dir.is_dir() {
        return None;
    }

    let present: Vec<&str> = DOC_FILES
        .iter()
        .copied()
        .filter(|name| docs_dir.join(name).is_file())
        .collect();
    if present.is_empty() {
        return None;
    }

    let label = format_docs_dir_label(root, &docs_dir);
    let mut out = format!("Index docs ({label}): {}\n", present.join(", "));
    let pointer_tip = format!("Note: read `{label}` before broad repo scans.\n");
    if out.len() + pointer_tip.len() <= max_bytes {
        out.push_str(&pointer_tip);
    }

    let priority = [
        ("architecture.md", 6usize),
        ("patterns.md", 4usize),
        ("implementation.md", 4usize),
        ("decisions.md", 3usize),
        ("changelog.md", 3usize),
    ];

    let mut snippets = Vec::new();
    for (filename, limit) in priority {
        let path = docs_dir.join(filename);
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let mut taken = 0usize;
        for line in extract_doc_highlights(&text) {
            if taken >= limit {
                break;
            }
            let clipped = truncate_utf8(&line, 110);
            snippets.push(format!("- [{filename}] {clipped}"));
            taken += 1;
            if snippets.len() >= 10 {
                break;
            }
        }
        if snippets.len() >= 10 {
            break;
        }
    }

    for snippet in snippets {
        let line_len = snippet.len() + 1;
        if out.len() + line_len > max_bytes {
            break;
        }
        out.push_str(&snippet);
        out.push('\n');
    }

    let clamped = clamp_summary(out, max_bytes);
    if clamped.is_empty() {
        None
    } else {
        Some(clamped)
    }
}

/// Deterministic code-aware BPE-calibrated token estimator.
/// Groups consecutive punctuation runs and blends structural token count with byte-length (~4 bytes/token).
pub fn estimate_tokens(text: &str) -> usize {
    if text.trim().is_empty() {
        return 0;
    }

    let mut structural = 0usize;
    let mut in_word = false;
    let mut punct_run = 0usize;

    let flush_punct = |run: &mut usize, count: &mut usize| {
        if *run > 0 {
            *count += (*run).div_ceil(3);
            *run = 0;
        }
    };

    for ch in text.chars() {
        if ch.is_whitespace() {
            if in_word {
                structural += 1;
                in_word = false;
            }
            flush_punct(&mut punct_run, &mut structural);
        } else if is_split_punct(ch) {
            if in_word {
                structural += 1;
                in_word = false;
            }
            punct_run += 1;
        } else {
            flush_punct(&mut punct_run, &mut structural);
            in_word = true;
        }
    }
    if in_word {
        structural += 1;
    }
    flush_punct(&mut punct_run, &mut structural);

    let byte_est = text.len().div_ceil(4);
    structural.saturating_add(byte_est).div_ceil(2).max(1)
}

fn is_split_punct(ch: char) -> bool {
    matches!(
        ch,
        '{' | '}'
            | '('
            | ')'
            | '['
            | ']'
            | ';'
            | ','
            | '.'
            | ':'
            | '='
            | '<'
            | '>'
            | '!'
            | '&'
            | '|'
            | '?'
            | '+'
            | '-'
            | '*'
            | '/'
            | '^'
            | '~'
            | '@'
            | '#'
            | '$'
            | '%'
            | '\\'
    )
}

fn walk_source_files(root: &Path) -> Vec<WalkedFile> {
    if !root.is_dir() {
        return Vec::new();
    }
    let has_git_ancestor = root.ancestors().any(|a| a.join(".git").exists());
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(has_git_ancestor)
        .parents(has_git_ancestor)
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let is_dir = entry
                .file_type()
                .map(|ft| ft.is_dir())
                .unwrap_or_else(|| entry.path().is_dir());
            if is_dir {
                let name = entry.file_name().to_string_lossy();
                return !IGNORED_DIRS.contains(&name.as_ref());
            }
            true
        });

    struct ThreadBatch<'a> {
        shared: &'a Mutex<Vec<WalkedFile>>,
        local: Vec<WalkedFile>,
    }
    impl Drop for ThreadBatch<'_> {
        fn drop(&mut self) {
            if !self.local.is_empty()
                && let Ok(mut guard) = self.shared.lock()
            {
                guard.append(&mut self.local);
            }
        }
    }

    let shared = Mutex::new(Vec::<WalkedFile>::new());
    builder.build_parallel().run(|| {
        let mut batch = ThreadBatch {
            shared: &shared,
            local: Vec::new(),
        };
        Box::new(move |entry_res| {
            let Ok(entry) = entry_res else {
                return ignore::WalkState::Continue;
            };
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                return ignore::WalkState::Continue;
            }
            let abs_path = entry.path().to_path_buf();
            if !is_source_path(&abs_path) {
                return ignore::WalkState::Continue;
            }
            let rel = abs_path
                .strip_prefix(root)
                .unwrap_or(&abs_path)
                .to_string_lossy()
                .replace('\\', "/");
            let meta = entry.metadata().ok();
            let bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let mtime = meta.as_ref().and_then(|m| m.modified().ok());
            let depth = rel.split('/').filter(|p| !p.is_empty()).count();
            batch.local.push(WalkedFile {
                abs_path,
                rel_path: rel,
                bytes,
                depth,
                mtime,
            });
            ignore::WalkState::Continue
        })
    });
    let mut files = shared.into_inner().unwrap_or_else(|e| e.into_inner());
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    files
}

fn is_source_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            let lower = ext.to_ascii_lowercase();
            SOURCE_EXTS.contains(&lower.as_str())
        })
}

fn is_valid_source_rel_path(rel: &str) -> bool {
    let p = Path::new(rel);
    if !is_source_path(p) {
        return false;
    }
    !p.components().any(|comp| {
        let s = comp.as_os_str().to_string_lossy();
        IGNORED_DIRS.contains(&s.as_ref())
    })
}

fn detect_comprehensive_claude_md(root: &Path) -> bool {
    let Ok(text) = fs::read_to_string(root.join("CLAUDE.md")) else {
        return false;
    };
    let lower = text.to_ascii_lowercase();
    let bytes = text.len();
    if bytes < 600 {
        return false;
    }

    let mut headings = 0usize;
    let mut in_fence = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence && line.starts_with('#') && line.trim_start_matches('#').starts_with(' ') {
            // Skip boilerplate Codebase Index auto-update heading.
            if !line.to_ascii_lowercase().contains("codebase index") {
                headings += 1;
            }
        }
    }

    let topic_groups = [
        &[
            "architecture",
            "overview",
            "data flow",
            "entry point",
            "subsystem",
        ][..],
        &[
            "directory",
            "folder",
            "structure",
            "layout",
            "module",
        ][..],
        &[
            "abstraction",
            "implementation",
            "component",
            "state",
            "routing",
            "pipeline",
        ][..],
        &[
            "convention",
            "pattern",
            "testing",
            "verification",
            "command",
            "style",
        ][..],
    ];
    let matched_groups = topic_groups
        .iter()
        .filter(|keywords| keywords.iter().any(|kw| lower.contains(kw)))
        .count();

    (bytes >= 600 && headings >= 3 && matched_groups >= 3)
        || (bytes >= 900 && headings >= 2 && matched_groups >= 2)
}

fn existing_doc_paths(docs_dir: &Path) -> Vec<PathBuf> {
    if !docs_dir.is_dir() {
        return Vec::new();
    }
    DOC_FILES
        .iter()
        .map(|name| docs_dir.join(name))
        .filter(|path| path.is_file())
        .collect()
}

fn collect_changed_since_docs(
    root: &Path,
    existing_docs: &[PathBuf],
    walked: &[WalkedFile],
) -> (Vec<String>, usize) {
    let Some(latest_doc_mtime) = existing_docs
        .iter()
        .filter_map(|p| fs::metadata(p).and_then(|m| m.modified()).ok())
        .max()
    else {
        return (Vec::new(), 0);
    };

    let mut changed = HashSet::new();
    let mut structural = HashSet::new();
    let in_git = root.ancestors().any(|a| a.join(".git").exists());

    if in_git {
        collect_git_status_changed(root, latest_doc_mtime, &mut changed, &mut structural);
        collect_git_log_changed(root, latest_doc_mtime, &mut changed);
    } else {
        for wf in walked {
            if wf.mtime.is_some_and(|m| m > latest_doc_mtime) {
                changed.insert(wf.rel_path.clone());
            }
        }
    }

    let mut list: Vec<String> = changed.into_iter().collect();
    list.sort();
    (list, structural.len())
}

fn git_cmd(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(root)
        .arg("-c")
        .arg("core.quotepath=false")
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}

fn collect_git_status_changed(
    root: &Path,
    latest_doc_mtime: SystemTime,
    out: &mut HashSet<String>,
    structural: &mut HashSet<String>,
) {
    let Ok(output) = git_cmd(root)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }

    let mut records = output.stdout.split(|b| *b == 0).filter(|r| !r.is_empty());
    while let Some(rec) = records.next() {
        if rec.len() < 4 {
            continue;
        }
        let x = rec[0];
        let y = rec[1];
        let path_bytes = &rec[3..];
        let rel = String::from_utf8_lossy(path_bytes).replace('\\', "/");
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _ = records.next();
        }
        if !is_valid_source_rel_path(&rel) {
            continue;
        }
        let full = root.join(&rel);
        let changed = match fs::metadata(&full).and_then(|m| m.modified()) {
            Ok(mtime) => mtime > latest_doc_mtime,
            Err(_) => !full.exists(),
        };
        if changed {
            if matches!(x, b'A' | b'D' | b'R' | b'?') || matches!(y, b'A' | b'D' | b'R' | b'?') {
                structural.insert(rel.clone());
            }
            out.insert(rel);
        }
    }
}

fn collect_git_log_changed(
    root: &Path,
    latest_doc_mtime: SystemTime,
    out: &mut HashSet<String>,
) {
    let Ok(doc_dur) = latest_doc_mtime.duration_since(UNIX_EPOCH) else {
        return;
    };
    let doc_secs = doc_dur.as_secs();
    let since_arg = chrono::DateTime::<chrono::Utc>::from(latest_doc_mtime).to_rfc3339();

    let Ok(output) = git_cmd(root)
        .args([
            "log",
            &format!("--since={since_arg}"),
            "-n",
            "200",
            "--format=__COMMIT__%ct",
            "--name-only",
        ])
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut commit_after_docs = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(ts_str) = line.strip_prefix("__COMMIT__") {
            let commit_secs = ts_str.trim().parse::<u64>().unwrap_or(0);
            commit_after_docs = commit_secs > doc_secs;
            continue;
        }
        if commit_after_docs {
            let rel = line.replace('\\', "/");
            if is_valid_source_rel_path(&rel) {
                out.insert(rel);
            }
        }
    }
}

fn run_git_diff(root: &Path) -> Option<String> {
    let out = git_cmd(root)
        .args(["diff", "HEAD", "--no-ext-diff", "--no-color"])
        .output()
        .ok()?;
    if out.status.success() {
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        if !text.trim().is_empty() {
            return Some(text);
        }
        return None;
    }

    // Fallback when HEAD is unborn: inspect working tree + cached diffs.
    let mut combined = String::new();
    for args in [
        &["diff", "--cached", "--no-ext-diff", "--no-color"][..],
        &["diff", "--no-ext-diff", "--no-color"][..],
    ] {
        if let Ok(part) = git_cmd(root).args(args).output()
            && part.status.success()
        {
            combined.push_str(&String::from_utf8_lossy(&part.stdout));
        }
    }
    if combined.trim().is_empty() {
        None
    } else {
        Some(combined)
    }
}

fn tokenize_query(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut seen = HashSet::new();
    let mut current = String::new();

    for ch in query.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            current.push(ch.to_ascii_lowercase());
        } else if !current.is_empty() {
            push_query_term(&mut current, &mut seen, &mut terms);
        }
    }
    if !current.is_empty() {
        push_query_term(&mut current, &mut seen, &mut terms);
    }
    terms
}

fn push_query_term(current: &mut String, seen: &mut HashSet<String>, terms: &mut Vec<String>) {
    let valid_start = current
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if valid_start
        && current.len() >= 2
        && !STOPWORDS.contains(&current.as_str())
        && seen.insert(current.clone())
    {
        terms.push(std::mem::take(current));
    } else {
        current.clear();
    }
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn lexical_score(
    q_lower: &str,
    terms: &[String],
    rel_path: &str,
    l0: &str,
    code: &str,
    raw_tokens: usize,
) -> Option<f64> {
    let mut score = 0.0_f64;
    let mut strong_hit = false;
    let mut code_term_hits = 0usize;

    for term in terms {
        if contains_ascii_ci(rel_path, term) {
            score += 4.0;
            strong_hit = true;
        }
        if contains_ascii_ci(l0, term) {
            score += 2.5;
            strong_hit = true;
        }
        if contains_ascii_ci(code, term) {
            score += 1.0;
            code_term_hits += 1;
        }
    }

    if !q_lower.is_empty() {
        if contains_ascii_ci(code, q_lower) {
            score += 6.0;
            if terms.is_empty() {
                strong_hit = true;
            }
        }
        if contains_ascii_ci(rel_path, q_lower) {
            score += 8.0;
            strong_hit = true;
        }
    }

    score -= (raw_tokens as f64 / 20_000.0).min(1.5);
    if (!strong_hit && code_term_hits < 2) || score <= 0.0 {
        return None;
    }
    Some(score)
}

fn is_comment_line(trimmed: &str) -> bool {
    trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
        || (trimmed.starts_with('#')
            && !trimmed.starts_with("#include ")
            && !trimmed.starts_with("#import "))
}

fn is_import_line(trimmed: &str) -> bool {
    let rest = if let Some(after) = strip_pub_prefix(trimmed) {
        after
    } else {
        trimmed
    };
    rest.starts_with("import ")
        || rest.starts_with("import\"")
        || rest.starts_with("import(")
        || (rest.starts_with("from ") && rest.contains(" import "))
        || rest.starts_with("use ")
        || rest.starts_with("#include ")
        || rest.starts_with("#import ")
        || rest.starts_with("using ")
}

fn strip_pub_prefix(s: &str) -> Option<&str> {
    if let Some(rest) = s.strip_prefix("pub(")
        && let Some(close) = rest.find(')')
    {
        return Some(rest[close + 1..].trim_start());
    }
    strip_word(s, "pub")
}

fn strip_word<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let after = s.strip_prefix(word)?;
    let next = after.chars().next()?;
    if next.is_ascii_whitespace() {
        Some(after.trim_start())
    } else {
        None
    }
}

fn parse_decl(trimmed: &str) -> Option<String> {
    if trimmed.starts_with('#') || trimmed.starts_with('@') {
        return None;
    }

    let mut rest = trimmed;
    let mut saw_export = false;

    loop {
        let before = rest;
        if let Some(after_pub) = strip_pub_prefix(rest) {
            rest = after_pub;
            continue;
        }
        if let Some(after) = strip_word(rest, "export") {
            saw_export = true;
            rest = strip_word(after, "default").unwrap_or(after);
            continue;
        }
        if let Some(after) = strip_word(rest, "extern") {
            rest = after
                .strip_prefix("\"C\"")
                .map(str::trim_start)
                .unwrap_or(after);
            continue;
        }

        for kw in [
            "declare",
            "public",
            "private",
            "protected",
            "internal",
            "open",
            "fileprivate",
            "async",
            "unsafe",
            "static",
            "final",
            "abstract",
            "override",
            "suspend",
            "mutating",
            "nonmutating",
        ] {
            if let Some(after) = strip_word(rest, kw) {
                rest = after;
                break;
            }
        }
        if rest != before {
            continue;
        }

        // Strip Rust `const fn` / `const unsafe fn` while preserving TS `export const`.
        if !saw_export
            && let Some(after) = strip_word(rest, "const")
            && (strip_word(after, "fn").is_some() || strip_word(after, "unsafe").is_some())
        {
            rest = after;
            continue;
        }

        break;
    }

    if let Some(after) = strip_word(rest, "fn")
        .or_else(|| strip_word(rest, "def"))
        .or_else(|| strip_word(rest, "fun"))
    {
        return extract_ident(after).map(|name| format!("FN:{name}"));
    }

    if let Some(after) = strip_word(rest, "function") {
        let after = after.strip_prefix('*').map(str::trim_start).unwrap_or(after);
        return extract_ident(after).map(|name| format!("FN:{name}"));
    }

    if let Some(after) = strip_word(rest, "func") {
        let target = if after.starts_with('(') {
            skip_balanced_parens(after).map(str::trim_start)?
        } else {
            after
        };
        return extract_ident(target).map(|name| format!("FN:{name}"));
    }

    for (kw, tag) in [
        ("class", "CLASS"),
        ("actor", "CLASS"),
        ("struct", "STRUCT"),
        ("enum", "ENUM"),
        ("trait", "TRAIT"),
        ("interface", "INTERFACE"),
        ("protocol", "PROTOCOL"),
        ("type", "TYPE"),
    ] {
        if let Some(after) = strip_word(rest, kw) {
            return extract_ident(after).map(|name| format!("{tag}:{name}"));
        }
    }

    if rest.starts_with("impl")
        && rest[4..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_whitespace() || c == '<')
    {
        return parse_impl_decl(&rest[4..]);
    }

    if saw_export
        && let Some(after) = strip_word(rest, "const").or_else(|| strip_word(rest, "let"))
    {
        return extract_ident(after).map(|name| format!("CONST:{name}"));
    }

    None
}

fn parse_impl_decl(after_impl: &str) -> Option<String> {
    let mut s = after_impl.trim_start();
    if s.starts_with('<') {
        s = skip_balanced_angles(s)?.trim_start();
    }
    let header = s.split('{').next().unwrap_or(s);
    let header = header.split(" where ").next().unwrap_or(header).trim();
    if header.is_empty() {
        return None;
    }

    if let Some((trait_part, type_part)) = header.split_once(" for ") {
        let trait_name = clean_type_name(trait_part)?;
        let type_name = clean_type_name(type_part)?;
        Some(format!("IMPL:{trait_name} for {type_name}"))
    } else {
        clean_type_name(header).map(|type_name| format!("IMPL:{type_name}"))
    }
}

fn clean_type_name(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut depth = 0usize;
    for ch in raw.trim().chars() {
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    let cleaned = out.trim();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

fn extract_ident(s: &str) -> Option<&str> {
    let mut chars = s.char_indices();
    let (_, first) = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return None;
    }
    let mut end = first.len_utf8();
    for (idx, ch) in chars {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' {
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    Some(&s[..end])
}

fn skip_balanced_parens(s: &str) -> Option<&str> {
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&s[idx + 1..]);
                }
            }
            _ => {}
        }
    }
    None
}

fn skip_balanced_angles(s: &str) -> Option<&str> {
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&s[idx + 1..]);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_scope_hint(line: &str) -> Option<String> {
    if let Some(decl) = parse_decl(line) {
        return Some(
            decl.split_once(':')
                .map(|(_, name)| name.to_string())
                .unwrap_or(decl),
        );
    }
    for kw in [
        "function",
        "def",
        "class",
        "interface",
        "type",
        "enum",
        "fn",
        "func",
        "struct",
        "trait",
        "protocol",
    ] {
        if let Some(pos) = find_word(line, kw) {
            let after = line[pos + kw.len()..].trim_start();
            let after = if kw == "func" && after.starts_with('(') {
                skip_balanced_parens(after).map(str::trim_start).unwrap_or(after)
            } else {
                after
            };
            if let Some(ident) = extract_ident(after) {
                return Some(ident.to_string());
            }
        }
    }
    None
}

fn first_control_tag(line: &str) -> Option<&'static str> {
    all_control_tags(line).into_iter().next()
}

fn all_control_tags(line: &str) -> Vec<&'static str> {
    let mut tags = Vec::new();
    if contains_word(line, "if") {
        tags.push("IF");
    }
    if contains_word(line, "switch") || contains_word(line, "match") {
        tags.push("SWITCH");
    }
    if contains_word(line, "for") || contains_word(line, "while") || contains_word(line, "loop") {
        tags.push("LOOP");
    }
    if contains_word(line, "return") {
        tags.push("RET");
    }
    if contains_word(line, "throw")
        || contains_word(line, "raise")
        || contains_panic_macro(line)
    {
        tags.push("THROW");
    }
    if contains_word(line, "try") || contains_word(line, "catch") || contains_word(line, "except") {
        tags.push("TRY");
    }
    tags
}

fn contains_word(haystack: &str, word: &str) -> bool {
    find_word(haystack, word).is_some()
}

fn find_word(haystack: &str, word: &str) -> Option<usize> {
    let mut offset = 0usize;
    while let Some(rel) = haystack[offset..].find(word) {
        let idx = offset + rel;
        let end = idx + word.len();
        let before_ok = haystack[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        let after_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if before_ok && after_ok {
            return Some(idx);
        }
        offset = idx + word.len();
    }
    None
}

fn contains_panic_macro(haystack: &str) -> bool {
    let needle = "panic!";
    let mut offset = 0usize;
    while let Some(rel) = haystack[offset..].find(needle) {
        let idx = offset + rel;
        let before_ok = haystack[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if before_ok {
            return true;
        }
        offset = idx + needle.len();
    }
    false
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize, Option<&str>)> {
    let rest = line.strip_prefix("@@ ")?;
    let second_at = rest.find(" @@")?;
    let range_part = &rest[..second_at];
    let trailing = rest[second_at + 3..].trim();
    let plus_part = range_part.split_whitespace().find_map(|p| p.strip_prefix('+'))?;
    let (start_str, len_str) = plus_part
        .split_once(',')
        .map(|(s, l)| (s, Some(l)))
        .unwrap_or((plus_part, None));
    let start: usize = start_str.parse().ok()?;
    let len: usize = len_str.and_then(|l| l.parse().ok()).unwrap_or(1);
    let end = start + len.saturating_sub(1);
    let ctx = (!trailing.is_empty()).then_some(trailing);
    Some((start, end, ctx))
}

fn extract_doc_highlights(text: &str) -> Vec<String> {
    let mut highlights = Vec::new();
    let mut in_fence = false;

    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence
            || line.is_empty()
            || line == "---"
            || line.starts_with('>')
            || line.starts_with("<!--")
            || line.starts_with("# ")
        {
            continue;
        }
        // Skip Markdown table separator rows like `|---|---|`.
        if line.starts_with('|')
            && line
                .chars()
                .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
        {
            continue;
        }
        highlights.push(collapse_whitespace(line));
    }

    highlights
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "chat-codebase-index-{}-{}-{id}",
                label,
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn write(&self, rel: &str, contents: &str) {
            let full = self.path.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(full, contents).unwrap();
        }

        fn set_mtime(&self, rel: &str, time: SystemTime) {
            let full = self.path.join(rel);
            let file = fs::OpenOptions::new().write(true).open(full).unwrap();
            file.set_modified(time).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn run_git(root: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .stdin(Stdio::null())
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_git(root: &Path) {
        run_git(root, &["init", "-b", "main"]);
        run_git(root, &["config", "user.email", "test@example.com"]);
        run_git(root, &["config", "user.name", "Test User"]);
        run_git(root, &["config", "commit.gpgsign", "false"]);
    }

    #[test]
    fn eligibility_gate_skips_small_and_ignores_build_dirs() {
        let dir = TempDir::new("skip-small");
        for i in 0..10 {
            dir.write(&format!("src/mod_{i}.rs"), "pub fn f() {}\n");
        }
        // Ignored dirs must not count toward source_files or total_bytes.
        for i in 0..30 {
            dir.write(&format!("target/gen_{i}.rs"), &"x".repeat(6000));
            dir.write(&format!("node_modules/pkg_{i}/index.js"), "export const x = 1;\n");
            dir.write(&format!("dist/bundle_{i}.js"), "export const y = 2;\n");
            dir.write(&format!(".claude/cache_{i}.ts"), "export const z = 3;\n");
        }

        let report = evaluate_project(dir.path());
        assert_eq!(report.stats.source_files, 10);
        assert!(!report.stats.has_comprehensive_claude_md);
        assert_eq!(report.verdict, IndexVerdict::Skip);
    }

    #[test]
    fn eligibility_gate_respects_gitignore() {
        let dir = TempDir::new("gitignore");
        dir.write(".gitignore", "generated/\n*.generated.rs\n");
        for i in 0..5 {
            dir.write(&format!("src/file_{i}.rs"), "pub fn keep() {}\n");
        }
        for i in 0..30 {
            dir.write(&format!("generated/gen_{i}.rs"), "pub fn skip() {}\n");
            dir.write(&format!("src/mod_{i}.generated.rs"), "pub fn skip2() {}\n");
        }

        let report = evaluate_project(dir.path());
        assert_eq!(report.stats.source_files, 5);
        assert_eq!(report.verdict, IndexVerdict::Skip);
    }

    #[test]
    fn eligibility_gate_triggers_on_file_count_bytes_depth_and_supplement() {
        // 1) >= 25 files
        let dir_count = TempDir::new("eligible-count");
        for i in 0..25 {
            dir_count.write(&format!("src/f{i}.rs"), "fn f() {}\n");
        }
        let r1 = evaluate_project(dir_count.path());
        assert_eq!(r1.stats.source_files, 25);
        assert_eq!(r1.verdict, IndexVerdict::Eligible { supplement: false });
        assert!(index_prompt(dir_count.path(), &r1).contains("architecture.md"));

        // 2) >= 150KB total bytes
        let dir_bytes = TempDir::new("eligible-bytes");
        dir_bytes.write("src/big.rs", &"a".repeat(150_500));
        let r2 = evaluate_project(dir_bytes.path());
        assert_eq!(r2.stats.source_files, 1);
        assert!(r2.stats.total_bytes >= 150_000);
        assert_eq!(r2.verdict, IndexVerdict::Eligible { supplement: false });

        // 3) >= 12 files && max_depth >= 3 + comprehensive CLAUDE.md => supplement: true
        let dir_depth = TempDir::new("eligible-depth-supplement");
        for i in 0..11 {
            dir_depth.write(&format!("src/f{i}.rs"), "fn f() {}\n");
        }
        dir_depth.write("src/nested/deep.rs", "pub fn deep() {}\n");
        dir_depth.write(
            "CLAUDE.md",
            concat!(
                "# Project Guide\n\n",
                "## Architecture\n",
                "This service uses an event-driven pipeline with isolated worker actors and typed message passing across layers.\n\n",
                "## Directory Structure\n",
                "- `src/core/` holds state machines and core domain types.\n",
                "- `src/nested/` contains storage adapters and transport codecs.\n",
                "- `tests/` contains integration harnesses and fixtures.\n\n",
                "## Key Abstractions\n",
                "The central pipeline coordinates ingestion, validation, state transitions, and persistence through clean trait boundaries.\n",
                "Each module exposes a single entrypoint and avoids shared mutable globals.\n\n",
                "## Conventions and Commands\n",
                "Run `cargo test` before pushing. Keep functions focused, preserve existing error context, and avoid broad refactors.\n",
                "All public APIs carry concise doc comments explaining invariants and threading expectations.\n"
            ),
        );
        let r3 = evaluate_project(dir_depth.path());
        assert_eq!(r3.stats.source_files, 12);
        assert!(r3.stats.max_depth >= 3);
        assert!(r3.stats.has_comprehensive_claude_md);
        assert_eq!(r3.verdict, IndexVerdict::Eligible { supplement: true });
        let prompt = index_prompt(dir_depth.path(), &r3);
        assert!(prompt.contains("patterns.md"));
        assert!(prompt.contains("skip `architecture.md`"));
    }

    #[test]
    fn freshness_detection_distinguishes_fresh_and_stale_with_git_and_cache() {
        let dir = TempDir::new("fresh-stale");
        init_git(dir.path());

        let old_time = SystemTime::now() - Duration::from_secs(120);
        let old_rfc3339 = chrono::DateTime::<chrono::Utc>::from(old_time).to_rfc3339();
        for i in 0..25 {
            let rel = format!("src/mod_{i}.rs");
            dir.write(&rel, "pub fn initial() {}\n");
            dir.set_mtime(&rel, old_time);
        }
        run_git(dir.path(), &["add", "."]);
        let init_commit = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["commit", "-m", "initial"])
            .stdin(Stdio::null())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_DATE", &old_rfc3339)
            .env("GIT_COMMITTER_DATE", &old_rfc3339)
            .output()
            .unwrap();
        assert!(
            init_commit.status.success(),
            "initial git commit failed: {}",
            String::from_utf8_lossy(&init_commit.stderr)
        );

        let doc_time = SystemTime::now() - Duration::from_secs(60);
        dir.write(".codebase-indexer/docs/architecture.md", "# Architecture\nClean\n");
        dir.write(".codebase-indexer/docs/patterns.md", "# Patterns\nIdiomatic\n");
        dir.set_mtime(".codebase-indexer/docs/architecture.md", doc_time);
        dir.set_mtime(".codebase-indexer/docs/patterns.md", doc_time);

        let fresh = cached_evaluate_project_sync(dir.path());
        assert_eq!(fresh.verdict, IndexVerdict::Fresh { docs_count: 2 });
        assert!(fresh.head_sha.is_some());

        // Modify 4 source files (< 5): still Fresh.
        let newer_time = SystemTime::now() - Duration::from_secs(10);
        for i in 0..4 {
            let rel = format!("src/mod_{i}.rs");
            dir.write(&rel, "pub fn updated() {}\n");
            dir.set_mtime(&rel, newer_time);
        }
        let still_fresh = evaluate_project(dir.path());
        assert_eq!(
            still_fresh.verdict,
            IndexVerdict::Fresh { docs_count: 2 }
        );

        // Cached variant still returns earlier entry until HEAD moves.
        let cached_before_commit = cached_evaluate_project_sync(dir.path());
        assert_eq!(cached_before_commit, fresh);

        // Modify 5th source file (>= 5) and commit so HEAD changes.
        dir.write("src/mod_4.rs", "pub fn updated_fifth() {}\n");
        dir.set_mtime("src/mod_4.rs", newer_time);
        run_git(dir.path(), &["add", "src/"]);
        run_git(dir.path(), &["commit", "-m", "update 5 files"]);

        let stale = cached_evaluate_project_sync(dir.path());
        assert_eq!(
            stale.verdict,
            IndexVerdict::Stale {
                docs_count: 2,
                changed_files: 5
            }
        );
        let upd = update_prompt(dir.path(), &stale);
        assert!(upd.contains("5 source files changed"));
        assert!(!upd.contains("savings_report"));
    }

    #[test]
    fn extract_l0_captures_rust_and_polyglot_declarations() {
        let rust_code = r#"
use std::path::Path;
pub use crate::agent::Step;

pub struct IndexReport {
    pub count: usize,
}

pub(crate) enum IndexMode {
    Full,
    Supplement,
}

pub trait Summarizer {
    fn summarize(&self) -> String;
}

impl<T: Clone> Summarizer for Wrapper<T> {
    pub async fn run_async(&self) {}
}

pub fn top_level() {}
pub(crate) fn crate_visible() {}
pub(super) fn super_visible() {}
async fn local_async() {}
pub type BoxResult<T> = Result<T, String>;
"#;
        let l0 = extract_l0("src/demo.rs", rust_code);
        assert!(l0.contains("USE:[use std::path::Path;, pub use crate::agent::Step;]"));
        assert!(l0.contains("STRUCT:IndexReport"));
        assert!(l0.contains("ENUM:IndexMode"));
        assert!(l0.contains("TRAIT:Summarizer"));
        assert!(l0.contains("FN:summarize"));
        assert!(l0.contains("IMPL:Summarizer for Wrapper"));
        assert!(l0.contains("FN:run_async"));
        assert!(l0.contains("FN:top_level"));
        assert!(l0.contains("FN:crate_visible"));
        assert!(l0.contains("FN:super_visible"));
        assert!(l0.contains("FN:local_async"));
        assert!(l0.contains("TYPE:BoxResult"));

        let ts_code = r#"
import { useState } from "react";
export const API_URL = "https://example.com";
export async function fetchSession() {}
export class SessionClient {}
export interface SessionData {}
export type SessionId = string;
export enum SessionState { Ready }
"#;
        let l0_ts = extract_l0("web/session.ts", ts_code);
        assert!(l0_ts.contains("CONST:API_URL"));
        assert!(l0_ts.contains("FN:fetchSession"));
        assert!(l0_ts.contains("CLASS:SessionClient"));
        assert!(l0_ts.contains("INTERFACE:SessionData"));
        assert!(l0_ts.contains("TYPE:SessionId"));
        assert!(l0_ts.contains("ENUM:SessionState"));

        let poly = r#"
def handle_event():
    pass
class Worker:
    pass
func (s *Server) Serve() {}
type Config struct {}
public func connect() {}
protocol Transport {}
"#;
        let l0_poly = extract_l0("mixed.txt", poly);
        assert!(l0_poly.contains("FN:handle_event"));
        assert!(l0_poly.contains("CLASS:Worker"));
        assert!(l0_poly.contains("FN:Serve"));
        assert!(l0_poly.contains("TYPE:Config"));
        assert!(l0_poly.contains("FN:connect"));
        assert!(l0_poly.contains("PROTOCOL:Transport"));
    }

    #[test]
    fn pack_context_ranks_matches_and_enforces_token_budget() {
        let dir = TempDir::new("pack-context");
        dir.write(".gitignore", "ignored_dir/\n");
        dir.write(
            "ignored_dir/rate_limiter.rs",
            "pub fn rate_limiter_secret() {}\n",
        );
        dir.write(
            "src/rate_limiter.rs",
            concat!(
                "use std::time::Instant;\n",
                "pub struct TokenBucket {\n",
                "    tokens: usize,\n",
                "}\n",
                "impl TokenBucket {\n",
                "    pub fn allow_request(&mut self) -> bool {\n",
                "        if self.tokens > 0 {\n",
                "            self.tokens -= 1;\n",
                "            return true;\n",
                "        }\n",
                "        false\n",
                "    }\n",
                "}\n"
            ),
        );
        dir.write(
            "src/auth.rs",
            concat!(
                "pub fn verify_token(token: &str) -> bool {\n",
                "    !token.is_empty()\n",
                "}\n"
            ),
        );
        for i in 0..10 {
            dir.write(
                &format!("src/noise_{i}.rs"),
                &format!("pub fn helper_{i}() {{\n    let _rate = {i};\n}}\n"),
            );
        }

        let packed = pack_context(dir.path(), "how does the rate limiter token bucket work?", 90, 5);
        assert!(!packed.is_empty());
        assert!(packed.contains("src/rate_limiter.rs"));
        assert!(!packed.contains("ignored_dir/rate_limiter.rs"));
        assert!(estimate_tokens(&packed) <= 90);
    }

    #[test]
    fn summarize_unified_diff_extracts_hunks_scopes_and_control_signals() {
        let diff = concat!(
            "diff --git a/src/auth.rs b/src/auth.rs\n",
            "index 1111111..2222222 100644\n",
            "--- a/src/auth.rs\n",
            "+++ b/src/auth.rs\n",
            "@@ -10,4 +10,7 @@ pub fn validate_token(token: &str) -> bool {\n",
            "-    !token.is_empty()\n",
            "+    if token.len() < 8 {\n",
            "+        return false;\n",
            "+    }\n",
            "+    true\n",
        );

        let summary = summarize_unified_diff(diff, 600);
        assert!(summary.contains("file: src/auth.rs"));
        assert!(summary.contains("+10..16"));
        assert!(summary.contains("validate_token"));
        assert!(summary.contains("IF"));
        assert!(summary.contains("RET"));
        assert!(summary.len() <= 600);

        let tiny = summarize_unified_diff(diff, 45);
        assert!(tiny.len() <= 45);
    }

    #[test]
    fn extract_l1_captures_control_flow_and_deduplicates() {
        let code = r#"
use std::fs;
pub fn process(items: &[i32]) -> i32 {
    for item in items {
        if *item < 0 {
            return -1;
        }
    }
    match items.len() {
        0 => panic!("empty"),
        _ => 1,
    }
}
"#;
        let l1 = extract_l1("src/proc.rs", code);
        assert!(l1.contains("USE:use std::fs;"));
        assert!(l1.contains("OUT FN:process"));
        assert!(l1.contains("LOOP:for item in items {"));
        assert!(l1.contains("IF:if *item < 0 {"));
        assert!(l1.contains("RET:return -1;"));
        assert!(l1.contains("SWITCH:match items.len() {"));
        assert!(l1.contains("THROW:0 => panic!(\"empty\"),"));
    }

    #[test]
    fn context_pack_appends_bounded_index_excerpt_when_docs_exist() {
        let dir = TempDir::new("ctx-pack-excerpt");
        dir.write("Cargo.toml", "[package]\nname = \"indexed-app\"\n");
        dir.write("src/main.rs", "fn main() {}\n");
        dir.write(
            ".codebase-indexer/docs/architecture.md",
            concat!(
                "# Architecture\n\n",
                "## Project Type\n",
                "Rust desktop app with native GPUI workspace.\n\n",
                "## Module Overview\n",
                "| Module | Purpose |\n",
                "|---|---|\n",
                "| `src/codebase_index.rs` | Eligibility gate and L0/L1/L2 packer |\n"
            ),
        );
        dir.write(
            ".codebase-indexer/docs/patterns.md",
            concat!(
                "# Patterns\n\n",
                "## Conventions\n",
                "- Keep prompt priming bounded under 3200 bytes.\n"
            ),
        );

        let pack = crate::context_pack::build_context_pack(dir.path());
        assert!(pack.summary.len() <= 3200);
        assert!(pack.est_tokens <= 800);
        assert!(pack.summary.contains("Index docs (.codebase-indexer/docs/):"));
        assert!(pack.summary.contains("architecture.md"));
        assert!(pack.summary.contains("patterns.md"));
        assert!(pack.summary.contains("Rust desktop app"));

        // Even with huge top-level entries + many commands, MAX_SUMMARY_BYTES holds strictly.
        let big = TempDir::new("ctx-pack-bounded");
        let mut scripts = String::new();
        for i in 0..80 {
            if i > 0 {
                scripts.push(',');
            }
            scripts.push_str(&format!(
                "\"long-script-{i:03}\": \"echo running long command step {i}\""
            ));
        }
        big.write(
            "package.json",
            &format!(r#"{{"name": "big-indexed", "scripts": {{{scripts}}}}}"#),
        );
        for i in 0..120 {
            big.write(&format!("module-file-{i:03}-with-very-long-name.ts"), "");
        }
        big.write(
            ".codebase-indexer/docs/architecture.md",
            &format!("# Architecture\n{}\n", "Module summary line.\n".repeat(40)),
        );

        let big_pack = crate::context_pack::build_context_pack(big.path());
        assert!(big_pack.summary.len() <= 3200);
        assert!(big_pack.summary.contains("Index docs (.codebase-indexer/docs/):"));
    }

    #[test]
    fn pstack_prompt_for_project_attaches_ranked_and_diff_context() {
        let dir = TempDir::new("pstack-proj");
        init_git(dir.path());
        dir.write(
            "src/search.rs",
            "pub fn rank_candidates(query: &str) -> usize {\n    if query.is_empty() { return 0; }\n    1\n}\n",
        );
        run_git(dir.path(), &["add", "."]);
        run_git(dir.path(), &["commit", "-m", "initial"]);

        let plan = crate::pstack::PStackPhase::Plan.prompt_for_project(
            Some(dir.path()),
            Some("Project: demo"),
            Some("rank candidates search"),
        );
        assert!(plan.contains("Ranked codebase context:"));
        assert!(plan.contains("src/search.rs"));

        dir.write(
            "src/search.rs",
            "pub fn rank_candidates(query: &str) -> usize {\n    if query.trim().is_empty() { return 0; }\n    2\n}\n",
        );
        let polish = crate::pstack::PStackPhase::Polish.prompt_for_project(
            Some(dir.path()),
            None,
            None,
        );
        assert!(polish.contains("Diff summary:"));
        assert!(polish.contains("src/search.rs"));
    }

    #[test]
    fn cached_report_nonblocking_returns_immediately_and_populates_cache() {
        let dir = TempDir::new("nonblocking-cache");
        for i in 0..25 {
            dir.write(&format!("src/m_{i}.rs"), "pub fn m() {}\n");
        }
        dir.write(".codebase-indexer/docs/architecture.md", "# Arch\n");
        invalidate_cache(dir.path());

        let start = std::time::Instant::now();
        let first = cached_report_nonblocking(dir.path());
        let elapsed = start.elapsed();
        assert!(first.is_none(), "cold cache miss should return None immediately");
        assert!(
            elapsed < Duration::from_millis(50),
            "cached_report_nonblocking blocked for {elapsed:?}"
        );

        let fallback = cached_evaluate_project(dir.path());
        assert_eq!(fallback.verdict, IndexVerdict::Skip);

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut populated = None;
        while std::time::Instant::now() < deadline {
            if let Some(report) = cached_report_nonblocking(dir.path()) {
                populated = Some(report);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let report = populated.expect("background refresh should populate cache");
        assert_eq!(report.verdict, IndexVerdict::Fresh { docs_count: 1 });
        assert_eq!(
            cached_evaluate_project(dir.path()).verdict,
            IndexVerdict::Fresh { docs_count: 1 }
        );
    }

    #[test]
    fn active_notes_filters_stale_notes_and_resolves_repo_slug() {
        let dir = TempDir::new("notes-and-ext");
        for i in 0..25 {
            dir.write(&format!("src/m_{i}.rs"), "pub fn m() {}\n");
        }
        let root_str = dir.path().to_string_lossy().to_string();
        let _ = Command::new("git").args(["-C", &root_str, "init", "-q"]).status();
        let _ = Command::new("git").args(["-C", &root_str, "add", "src"]).status();
        let _ = Command::new("git")
            .args([
                "-C", &root_str,
                "-c", "user.name=test",
                "-c", "user.email=test@example.com",
                "-c", "commit.gpgsign=false",
                "-c", "core.hooksPath=/dev/null",
                "commit", "--no-verify", "-qm", "init",
            ])
            .status();
        let sha = read_head_sha(dir.path()).unwrap_or_default();

        dir.write(".codebase-indexer/docs/architecture.md", "# Arch\n");
        dir.write(
            ".codebase-indexer/notes.jsonl",
            &format!(
                "{{\"kind\":\"gotcha\",\"scope\":\"repo\",\"text\":\"Fresh note about m_1\",\"files\":[\"src/m_1.rs\"],\"commit_sha\":\"{sha}\"}}\n\
                 {{\"kind\":\"quirk\",\"scope\":\"repo\",\"text\":\"Stale note about modified m_0\",\"files\":[\"src/m_0.rs\"],\"commit_sha\":\"{sha}\"}}\n"
            ),
        );
        dir.write("src/m_0.rs", "pub fn m() { let _changed = 1; }\n");

        let section = active_notes_section(dir.path()).expect("fresh note should remain");
        assert!(section.contains("Fresh note about m_1"));
        assert!(!section.contains("Stale note about modified m_0"));
        assert!(!repo_slug(dir.path()).is_empty());
    }

    #[test]
    fn l0_cache_warms_hits_preserves_across_invalidate_and_self_invalidates_on_mtime() {
        let dir = TempDir::new("l0-cache");
        let old_time = SystemTime::now() - Duration::from_secs(30);
        dir.write("src/alpha.rs", "pub fn alpha_token() -> usize { 1 }\n");
        dir.set_mtime("src/alpha.rs", old_time);

        // Large (> 256 KiB) file caches L0 + raw_tokens without retaining source `code`.
        let mut large_code = String::from("pub fn large_bucket() {}\n");
        large_code.push_str(&"// padding line for large file test\n".repeat(7_600));
        assert!(large_code.len() > MAX_CACHED_CODE_BYTES as usize);
        dir.write("src/large.rs", &large_code);
        dir.set_mtime("src/large.rs", old_time);

        // Binary file with NUL byte is excluded from L0 index.
        let bin_path = dir.path().join("src/bin_blob.rs");
        fs::write(&bin_path, b"pub fn nope() {}\0\x01\x02").unwrap();

        let count = warm_l0_index(dir.path());
        assert_eq!(count, 2);

        let alpha_abs = dir.path().join("src/alpha.rs");
        let large_abs = dir.path().join("src/large.rs");
        {
            let guard = l0_file_cache().lock().unwrap();
            let alpha_entry = guard.get(&alpha_abs).expect("alpha should be cached");
            assert!(alpha_entry.code.is_some());
            assert!(alpha_entry.l0.contains("FN:alpha_token"));

            let large_entry = guard.get(&large_abs).expect("large should be cached");
            assert!(large_entry.code.is_none());
            assert!(large_entry.l0.contains("FN:large_bucket"));
        }

        let packed_before = pack_context(dir.path(), "alpha_token", 200, 3);
        assert!(packed_before.contains("src/alpha.rs"));
        assert!(packed_before.contains("alpha_token"));

        let packed_large = pack_context(dir.path(), "large_bucket", 200, 3);
        assert!(packed_large.contains("src/large.rs"));

        // `invalidate_cache` must NOT clear the self-invalidating mtime-keyed L0 cache.
        invalidate_cache(dir.path());
        {
            let guard = l0_file_cache().lock().unwrap();
            assert!(guard.contains_key(&alpha_abs));
        }

        // Updating content + mtime invalidates the entry on next pack_context.
        dir.write(
            "src/alpha.rs",
            "pub fn beta_renamed_symbol() -> usize { 42 }\n",
        );
        dir.set_mtime("src/alpha.rs", SystemTime::now());
        let packed_after = pack_context(dir.path(), "beta_renamed_symbol", 200, 3);
        assert!(packed_after.contains("src/alpha.rs"));
        assert!(packed_after.contains("beta_renamed_symbol"));
    }

    #[test]
    fn external_docs_dir_resolution_and_excerpt_header() {
        let dir = TempDir::new("ext-docs-repo");
        let ext_home = TempDir::new("ext-docs-home");
        dir.write("src/lib.rs", "pub fn demo() {}\n");

        let target = external_docs_target_dir_with_home(dir.path(), Some(ext_home.path()));
        let expected_ext = ext_home
            .path()
            .join("repos")
            .join(repo_slug(dir.path()))
            .join("docs");
        assert_eq!(target, expected_ext);

        fs::create_dir_all(&target).unwrap();
        fs::write(
            target.join("architecture.md"),
            "# Architecture\nExternal non-polluting companion index.\n",
        )
        .unwrap();

        let excerpt = load_docs_excerpt_with_home(dir.path(), 600, Some(ext_home.path()))
            .expect("external docs excerpt should load");
        assert!(excerpt.contains("External non-polluting companion index."));
        assert!(!excerpt.contains("Index docs (.codebase-indexer/docs/):"));
        assert!(excerpt.contains(&format!("{}/", target.display())));

        // Once local `.codebase-indexer/docs/` exists, it takes precedence.
        dir.write(
            ".codebase-indexer/docs/architecture.md",
            "# Architecture\nLocal repo docs.\n",
        );
        assert_eq!(
            external_docs_target_dir_with_home(dir.path(), Some(ext_home.path())),
            dir.path().join(".codebase-indexer").join("docs")
        );
        let local_excerpt = load_docs_excerpt_with_home(dir.path(), 600, Some(ext_home.path()))
            .expect("local docs excerpt should load");
        assert!(local_excerpt.contains("Index docs (.codebase-indexer/docs/):"));
        assert!(local_excerpt.contains("Local repo docs."));
    }

    #[test]
    fn index_prompt_prepacks_manifest_and_bounded_l0_skeleton() {
        let dir = TempDir::new("index-prepack");
        dir.write("Cargo.toml", "[package]\nname = \"demo-index\"\n");
        dir.write(
            "src/lib.rs",
            "pub struct Engine {}\npub fn start_engine() {}\n",
        );
        for d in 0..8 {
            for i in 0..10 {
                dir.write(
                    &format!("src/mod_{d}/file_{i}.rs"),
                    &format!("pub struct Item_{d}_{i} {{}}\npub fn run_{d}_{i}() {{}}\n"),
                );
            }
        }

        let report = evaluate_project(dir.path());
        assert_eq!(report.verdict, IndexVerdict::Eligible { supplement: false });

        let skeleton = build_l0_skeleton(dir.path(), MAX_L0_SKELETON_BYTES)
            .expect("skeleton should be generated");
        assert!(skeleton.len() <= MAX_L0_SKELETON_BYTES);
        assert!(skeleton.contains("Dirs:"));
        assert!(skeleton.contains("src/lib.rs"));
        assert!(skeleton.contains("STRUCT:Engine"));

        let prompt = index_prompt(dir.path(), &report);
        assert!(prompt.len() <= MAX_INDEX_PROMPT_BYTES);
        assert!(prompt.contains("Project context:"));
        assert!(prompt.contains("Project: demo-index"));
        assert!(prompt.contains("Stack: Rust/Cargo"));
        assert!(prompt.contains("Codebase L0 skeleton"));
        assert!(prompt.contains("STRUCT:Engine"));
        assert!(prompt.contains("FN:start_engine"));
    }

    #[test]
    fn update_prompt_includes_changed_sample_and_committed_changes_when_working_tree_clean() {
        let dir = TempDir::new("update-committed");
        init_git(dir.path());

        let old_time = SystemTime::now() - Duration::from_secs(120);
        let old_rfc3339 = chrono::DateTime::<chrono::Utc>::from(old_time).to_rfc3339();
        for i in 0..25 {
            let rel = format!("src/mod_{i}.rs");
            dir.write(&rel, "pub fn initial() {}\n");
            dir.set_mtime(&rel, old_time);
        }
        run_git(dir.path(), &["add", "."]);
        let init_commit = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["commit", "-m", "initial import"])
            .stdin(Stdio::null())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_DATE", &old_rfc3339)
            .env("GIT_COMMITTER_DATE", &old_rfc3339)
            .output()
            .unwrap();
        assert!(init_commit.status.success());

        let doc_time = SystemTime::now() - Duration::from_secs(60);
        dir.write(".codebase-indexer/docs/architecture.md", "# Arch\n");
        dir.set_mtime(".codebase-indexer/docs/architecture.md", doc_time);

        // Commit 5 changed files so working tree is completely clean.
        for i in 0..5 {
            dir.write(&format!("src/mod_{i}.rs"), "pub fn committed_change() {}\n");
        }
        run_git(dir.path(), &["add", "src/"]);
        run_git(dir.path(), &["commit", "-m", "refactor five modules"]);

        assert!(summarize_git_diff(dir.path(), 1400).is_none());

        let report = evaluate_project(dir.path());
        assert_eq!(
            report.verdict,
            IndexVerdict::Stale {
                docs_count: 1,
                changed_files: 5
            }
        );

        let prompt = update_prompt(dir.path(), &report);
        assert!(prompt.len() <= MAX_PROMPT_BYTES);
        assert!(prompt.contains("Changed files: src/mod_0.rs, src/mod_1.rs, src/mod_2.rs, src/mod_3.rs, src/mod_4.rs"));
        assert!(prompt.contains("Committed changes since last index:"));
        assert!(prompt.contains("refactor five modules"));
    }

    #[test]
    fn estimate_tokens_stays_close_to_bpe_on_punctuation_heavy_code() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("   \n\t "), 0);

        let rust_sig = "pub fn foo(a: &str, b: usize) -> Result<(), Error> { Ok(()) }";
        let est = estimate_tokens(rust_sig);
        // 59 bytes (~15 BPE tokens); old per-punct splitter gave 27 tokens.
        assert!((12..=21).contains(&est), "unexpected token estimate {est} for `{rust_sig}`");

        let nested_punct = "foo({[()]}); bar::baz::<Vec<(u8, u16)>>()?;";
        let nested_est = estimate_tokens(nested_punct);
        // 42 bytes (~12-16 BPE tokens); old splitter gave 27 tokens.
        assert!(
            (10..=18).contains(&nested_est),
            "unexpected token estimate {nested_est} for `{nested_punct}`"
        );
    }

    #[test]
    fn contains_ascii_ci_matches_case_insensitively_without_allocating() {
        assert!(contains_ascii_ci("PubFnTokenBucket", ""));
        assert!(contains_ascii_ci("PubFnTokenBucket", "tokenbucket"));
        assert!(contains_ascii_ci("src/Rate_Limiter.rs", "rate_limiter"));
        assert!(contains_ascii_ci("café_Handler", "café_handler"));
        assert!(!contains_ascii_ci("café_Handler", "CAFÉ_handler"));
        assert!(!contains_ascii_ci("abc", "abcd"));
        assert!(!contains_ascii_ci("TokenBucket", "auth"));

        let score = lexical_score(
            "tokenbucket",
            &["tokenbucket".to_string()],
            "src/Bucket.rs",
            "STRUCT:TokenBucket",
            "pub struct TokenBucket {}",
            10,
        );
        assert!(score.is_some());
    }

    #[test]
    fn extract_symbol_slice_finds_rust_symbols_and_respects_max_lines() {
        let code = "\
use std::fmt;

pub const MAX_RETRIES: usize = 3;

pub struct Worker {
    id: usize,
}

impl Worker {
    pub fn run(&self) -> usize {
        let brace_str = \"}\";
        let _ = brace_str;
        if self.id > 0 {
            return self.id;
        }
        0
    }
}
";
        let (start, end, slice) =
            extract_symbol_slice("src/worker.rs", code, "MAX_RETRIES", 20).unwrap();
        assert_eq!((start, end), (3, 3));
        assert_eq!(slice, "3: pub const MAX_RETRIES: usize = 3;");

        let (start, end, slice) =
            extract_symbol_slice("src/worker.rs", code, "Worker", 20).unwrap();
        assert_eq!((start, end), (5, 7));
        assert!(slice.contains("5: pub struct Worker {"));
        assert!(slice.contains("7: }"));

        let (start, end, slice) = extract_symbol_slice("src/worker.rs", code, "run", 20).unwrap();
        assert_eq!((start, end), (10, 17));
        assert!(slice.contains("11:         let brace_str = \"}\";"));
        assert!(slice.ends_with("17:     }"));

        // Truncates cleanly when max_lines is smaller than the symbol body.
        let (start, end, slice) = extract_symbol_slice("src/worker.rs", code, "run", 3).unwrap();
        assert_eq!((start, end), (10, 12));
        assert_eq!(slice.lines().count(), 3);

        assert!(extract_symbol_slice("src/worker.rs", code, "missing_sym", 20).is_none());
    }

    #[test]
    fn extract_symbol_slice_finds_typescript_and_js_symbols() {
        let code = "\
export interface ApiConfig {
    baseUrl: string;
    timeoutMs: number;
}

export class Client {
    constructor(private cfg: ApiConfig) {}
}

export async function fetchItem(id: string): Promise<string> {
    if (!id) {
        throw new Error('missing');
    }
    return id;
}

export const DEFAULT_TIMEOUT = 5000;
";
        let (start, end, slice) =
            extract_symbol_slice("src/api.ts", code, "ApiConfig", 20).unwrap();
        assert_eq!((start, end), (1, 4));
        assert!(slice.starts_with("1: export interface ApiConfig {"));

        let (start, end, _) = extract_symbol_slice("src/api.ts", code, "Client", 20).unwrap();
        assert_eq!((start, end), (6, 8));

        let (start, end, slice) =
            extract_symbol_slice("src/api.ts", code, "fetchItem", 20).unwrap();
        assert_eq!((start, end), (10, 15));
        assert!(slice.contains("15: }"));

        let (start, end, slice) =
            extract_symbol_slice("src/api.ts", code, "DEFAULT_TIMEOUT", 20).unwrap();
        assert_eq!((start, end), (17, 17));
        assert_eq!(slice, "17: export const DEFAULT_TIMEOUT = 5000;");
    }

    #[test]
    fn extract_numbered_outline_adds_exact_line_numbers() {
        let code = "\
use std::io;

pub fn greet(name: &str) {
    if name.is_empty() {
        return;
    }
}
";
        let outline = extract_numbered_outline("src/lib.rs", code);
        assert!(outline.starts_with("src/lib.rs\n"));
        assert!(outline.contains("L1: USE:use std::io;"));
        assert!(outline.contains("L3: OUT FN:greet"));
        assert!(outline.contains("L4: IF:if name.is_empty() {"));
        assert!(outline.contains("L5: RET:return;"));
    }

    #[test]
    fn extract_symbol_slice_handles_rust_lifetimes_and_array_types() {
        let code = "\
pub fn foo<'a>(s: &'a str) -> [u8; 4] {
    let _ = s;
    [b'a', b'\\n', 0, 1]
}

pub fn bar<'a, 'b>(
    s: &'a str,
    arr: [u8; 4],
) -> [u8; 4]
{
    let _ = s;
    arr
}
";
        let (start, end, slice) = extract_symbol_slice("src/lib.rs", code, "foo", 20).unwrap();
        assert_eq!((start, end), (1, 4));
        assert!(slice.contains("1: pub fn foo<'a>(s: &'a str) -> [u8; 4] {"));
        assert!(slice.contains("4: }"));

        let (start, end, slice) = extract_symbol_slice("src/lib.rs", code, "bar", 20).unwrap();
        assert_eq!((start, end), (6, 13));
        assert!(slice.contains("6: pub fn bar<'a, 'b>("));
        assert!(slice.contains("13: }"));
    }

    #[test]
    fn dead_end_note_appends_deduplicates_and_reads_anti_context() {
        let dir = TempDir::new("dead-end-notes");
        init_git(dir.path());
        dir.write("src/auth.rs", "pub fn login() {}\n");
        run_git(dir.path(), &["add", "."]);
        run_git(
            dir.path(),
            &["-c", "core.hooksPath=/dev/null", "commit", "--no-verify", "-m", "init"],
        );
        dir.write(".codebase-indexer/docs/architecture.md", "# Arch\n");

        // Rejects notes shorter than 12 chars.
        assert!(append_dead_end_note(dir.path(), "dead_end", "too short", &[]).is_err());

        // First append writes and defaults unknown kind to `dead_end`.
        let wrote = append_dead_end_note(
            dir.path(),
            "unknown_kind",
            "Do not use mutex inside async paint callback",
            &["src/auth.rs".to_string()],
        )
        .unwrap();
        assert!(wrote);

        // Deduplicates by normalized lowercase text.
        let dup = append_dead_end_note(
            dir.path(),
            "dead_end",
            "  do not use   MUTEX inside async paint callback ",
            &["src/auth.rs".to_string()],
        )
        .unwrap();
        assert!(!dup);

        // Explicit `avoid` kind is preserved.
        let wrote_avoid = append_dead_end_note(
            dir.path(),
            "avoid",
            "Avoid spawning blocking git commands on UI thread",
            &[],
        )
        .unwrap();
        assert!(wrote_avoid);

        let anti = active_anti_context_section(dir.path()).expect("anti-context should be present");
        assert!(anti.contains("[dead_end] Do not use mutex inside async paint callback"));
        assert!(anti.contains("[avoid] Avoid spawning blocking git commands on UI thread"));

        // Modifying a referenced file marks the dead_end note stale while keeping the unpinned avoid note.
        dir.write("src/auth.rs", "pub fn login() { /* changed */ }\n");
        let anti_after =
            active_anti_context_section(dir.path()).expect("unpinned avoid note should remain");
        assert!(!anti_after.contains("Do not use mutex inside async paint callback"));
        assert!(anti_after.contains("Avoid spawning blocking git commands on UI thread"));

        // Prompt-cache split: frozen guidance omits volatile notes/drift; volatile suffix includes them.
        let frozen = frozen_session_guidance_for_project(dir.path())
            .expect("frozen guidance should exist");
        assert!(frozen.contains("architecture.md"));
        assert!(frozen.contains("query_codebase"));
        assert!(!frozen.contains("Avoid spawning blocking git commands"));
        assert!(!frozen.contains("Index drift"));

        let volatile = volatile_session_suffix_for_project(dir.path())
            .expect("volatile suffix should include anti-context");
        assert!(volatile.contains("Avoid spawning blocking git commands"));
    }

    #[test]
    fn infer_task_lens_classifies_prompts() {
        assert_eq!(
            infer_task_lens("Debug the crash and panic in auth error handling"),
            TaskLens::Debug
        );
        assert_eq!(
            infer_task_lens("Refactor and rename the legacy session module"),
            TaskLens::Refactor
        );
        assert_eq!(
            infer_task_lens("Please review this PR diff and audit security"),
            TaskLens::Review
        );
        assert_eq!(
            infer_task_lens("Explain how the context packer works"),
            TaskLens::Default
        );
    }

    #[test]
    fn telemetry_records_and_reads_bounded_boosts() {
        let dir = TempDir::new("telemetry-boosts");
        fs::create_dir_all(dir.path().join(".codebase-indexer")).unwrap();
        assert_eq!(
            resolve_index_db(dir.path()),
            dir.path().join(".codebase-indexer").join("index.db")
        );

        assert!(read_telemetry_boosts(dir.path()).is_empty());

        record_telemetry_access(dir.path(), "src/hot.rs", "edit", Some("run"), Some("hot"));
        record_telemetry_access(dir.path(), "src/hot.rs", "read", None, Some("hot"));
        record_telemetry_access(dir.path(), "src/cold.rs", "ignored", None, Some("cold"));

        let boosts = read_telemetry_boosts(dir.path());
        let hot = *boosts.get("src/hot.rs").expect("hot file boost");
        let cold = *boosts.get("src/cold.rs").expect("cold file boost");
        assert!(hot > 0.0 && hot <= 2.0, "unexpected hot boost: {hot}");
        assert!(cold < 0.0 && cold >= -0.5, "unexpected cold boost: {cold}");
    }

    #[test]
    fn covering_test_files_for_matches_conventions_and_imports() {
        let dir = TempDir::new("covering-tests");
        dir.write("src/rate_limiter.rs", "pub struct TokenBucket {}\n");
        dir.write("src/auth.rs", "pub fn verify() {}\n");
        dir.write("tests/rate_limiter_test.rs", "use crate::rate_limiter::TokenBucket;\n");
        dir.write("src/auth.test.ts", "import { verify } from './auth';\n");
        dir.write("tests/integration_flow.rs", "fn check() { rate_limiter::allow(); }\n");
        dir.write("tests/unrelated_test.rs", "fn other() {}\n");

        let hits = covering_test_files_for(
            dir.path(),
            &["src/rate_limiter.rs".to_string(), "src/auth.rs".to_string()],
            5,
        );
        assert!(hits.contains(&"tests/rate_limiter_test.rs".to_string()));
        assert!(hits.contains(&"src/auth.test.ts".to_string()));
        assert!(hits.contains(&"tests/integration_flow.rs".to_string()));
        assert!(!hits.contains(&"tests/unrelated_test.rs".to_string()));
        // Exact naming convention matches should outrank loose body references.
        let exact_pos = hits
            .iter()
            .position(|p| p == "tests/rate_limiter_test.rs")
            .unwrap();
        let loose_pos = hits
            .iter()
            .position(|p| p == "tests/integration_flow.rs")
            .unwrap();
        assert!(exact_pos < loose_pos);
    }

    #[test]
    fn query_index_sql_returns_toon_and_rejects_unsafe_queries() {
        let dir = TempDir::new("query-index-sql");
        let idx_dir = dir.path().join(".codebase-indexer");
        fs::create_dir_all(&idx_dir).unwrap();
        let db_path = idx_dir.join("index.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE symbols (name TEXT, kind TEXT, line INTEGER, note TEXT);
             INSERT INTO symbols VALUES ('parse', 'fn', 12, 'a,b');
             INSERT INTO symbols VALUES ('Token', 'struct', 30, NULL);
             INSERT INTO symbols VALUES ('render', 'fn', 44, 'line1\nline2');",
        )
        .unwrap();
        drop(conn);

        let toon = query_index_sql(
            dir.path(),
            "SELECT name, kind, line, note FROM symbols ORDER BY line ASC;",
            2,
        )
        .expect("valid SELECT should succeed");
        assert_eq!(
            toon,
            "rows[2]{name,kind,line,note}: truncated=true\nparse,fn,12,a\\,b\nToken,struct,30,null"
        );

        let with_cte = query_index_sql(
            dir.path(),
            "WITH fns AS (SELECT name, note FROM symbols WHERE kind = 'fn') SELECT name, note FROM fns ORDER BY name",
            0,
        )
        .expect("valid WITH query should succeed");
        assert_eq!(
            with_cte,
            "rows[2]{name,note}:\nparse,a\\,b\nrender,line1\\nline2"
        );

        assert!(query_index_sql(dir.path(), "", 10).is_err());
        assert!(query_index_sql(dir.path(), "DROP TABLE symbols", 10).is_err());
        assert!(query_index_sql(dir.path(), "DELETE FROM symbols", 10).is_err());
        assert!(
            query_index_sql(dir.path(), "SELECT * FROM symbols; DROP TABLE symbols", 10).is_err()
        );
        assert!(query_index_sql(dir.path(), "SELECT 1; SELECT 2", 10).is_err());
        assert!(query_index_sql(dir.path(), "PRAGMA table_info(symbols)", 10).is_err());
    }

    #[test]
    fn sync_index_db_incremental_skip_byte_offsets_and_lazy_query() {
        let dir = TempDir::new("sync-index-db");
        fs::create_dir_all(dir.path().join(".codebase-indexer")).unwrap();
        let src = concat!(
            "use crate::util;\n\n",
            "pub fn alpha(x: i32) -> i32 {\n",
            "    x + 1\n",
            "}\n\n",
            "pub struct Beta {\n",
            "    pub v: i32,\n",
            "}\n"
        );
        dir.write("src/lib.rs", src);
        dir.write("src/util.rs", "pub fn helper() -> i32 { 7 }\n");

        // Lazy query_index_sql initializes a fresh repo automatically.
        let lazy = query_index_sql(
            dir.path(),
            "SELECT name, byte_start, byte_len FROM symbols WHERE file_path = 'src/lib.rs' ORDER BY byte_start ASC",
            10,
        )
        .expect("lazy query on fresh repo should succeed");
        assert!(lazy.contains("alpha"));
        assert!(lazy.contains("Beta"));

        // Second sync skips unchanged files via SHA-256.
        let second = sync_index_db(dir.path()).expect("second sync should succeed");
        assert_eq!(second.added, 0);
        assert_eq!(second.updated, 0);
        assert_eq!(second.removed, 0);
        assert_eq!(second.unchanged, 2);

        // Verify byte_start/byte_len slice the exact symbol body.
        let db = resolve_index_db(dir.path());
        let conn = rusqlite::Connection::open(&db).unwrap();
        let (byte_start, byte_len): (i64, i64) = conn
            .query_row(
                "SELECT byte_start, byte_len FROM symbols WHERE name = 'alpha'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let sliced = slice_by_bytes(dir.path(), "src/lib.rs", byte_start as u64, byte_len as usize)
            .expect("slice should succeed");
        assert!(sliced.starts_with("pub fn alpha(x: i32) -> i32 {"));
        assert!(sliced.contains("x + 1"));
    }

    #[test]
    fn export_machine_ir_round_trips_and_slice_rejects_traversal() {
        let dir = TempDir::new("machine-ir");
        fs::create_dir_all(dir.path().join(".codebase-indexer")).unwrap();
        dir.write("src/a.rs", "use crate::b;\npub fn entry() { b::work(); }\n");
        dir.write("src/b.rs", "pub fn work() -> usize { 42 }\n");

        let ir = export_machine_ir(dir.path()).expect("export_machine_ir should succeed");
        assert!(ir.starts_with("#IR1\n@F\n"));
        assert!(ir.contains("1=src/a.rs|"));
        assert!(ir.contains("2=src/b.rs|"));
        assert!(ir.contains("\n@E\n1>2\n"));
        assert!(ir.contains(":F:entry@"));
        assert!(ir.contains(":F:work@"));

        // Find `work@start+len` and round-trip through slice_by_bytes.
        let work_line = ir
            .lines()
            .find(|l| l.contains(":F:work@"))
            .expect("work symbol present in IR");
        let loc = work_line.split('@').nth(1).unwrap();
        let (s, l) = loc.split_once('+').unwrap();
        let sliced = slice_by_bytes(
            dir.path(),
            "src/b.rs",
            s.parse::<u64>().unwrap(),
            l.parse::<usize>().unwrap(),
        )
        .unwrap();
        assert!(sliced.contains("pub fn work() -> usize { 42 }"));

        // Path traversal must be rejected.
        assert!(slice_by_bytes(dir.path(), "../secret.txt", 0, 64).is_err());
        assert!(slice_by_bytes(dir.path(), "/etc/passwd", 0, 64).is_err());
    }

    #[test]
    fn export_machine_ir_filtered_scopes_and_truncates_and_dedupes_docs_guidance() {
        let dir = TempDir::new("machine-ir-filtered");
        fs::create_dir_all(dir.path().join(".codebase-indexer").join("docs")).unwrap();
        dir.write(".codebase-indexer/docs/architecture.md", "# Arch\n");
        dir.write("docs/architecture.md", "# Root Arch\n");
        dir.write("src/services/pay.rs", "pub fn calc_pay() -> usize { 10 }\n");
        dir.write("src/ui/button.rs", "pub fn render_btn() -> usize { 20 }\n");

        // Scoped prefix returns only matching files and symbols.
        let scoped = export_machine_ir_filtered(dir.path(), Some("src/services/"), true, None)
            .expect("scoped IR should succeed");
        assert!(scoped.contains("src/services/pay.rs"));
        assert!(scoped.contains(":F:calc_pay@"));
        assert!(!scoped.contains("src/ui/button.rs"));
        assert!(!scoped.contains("render_btn"));

        // `include_symbols = false` omits the @S section entirely.
        let no_syms = export_machine_ir_filtered(dir.path(), None, false, None)
            .expect("no-symbols IR should succeed");
        assert!(no_syms.contains("src/services/pay.rs"));
        assert!(no_syms.contains("src/ui/button.rs"));
        assert!(!no_syms.contains("\n@S\n"));

        // Tight byte cap truncates cleanly with guidance footer.
        let truncated = export_machine_ir_filtered(dir.path(), None, true, Some(180))
            .expect("truncated IR should succeed");
        assert!(truncated.contains("# TRUNCATED at 180B"));
        assert!(truncated.contains("path_prefix"));

        // Frozen guidance warns against reading both `.codebase-indexer/docs` and root `docs/`.
        let frozen = frozen_session_guidance_for_project(dir.path())
            .expect("frozen guidance should exist");
        assert!(frozen.contains("root `docs/` also exists"));
        assert!(frozen.contains("do not read both"));

        // Verify FTS5 candidate lookup finds `calc_pay` directly from `index.db`.
        let cands = fts5_candidate_files(dir.path(), &["calc_pay".to_string()], 10)
            .expect("FTS5 candidates should match indexed symbol");
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].rel_path, "src/services/pay.rs");

        // Second sync hits the `(mtime, size)` fast-path with 0 changed files.
        let fast = sync_index_db(dir.path()).expect("fast sync should succeed");
        assert_eq!(fast.added, 0);
        assert_eq!(fast.updated, 0);
        assert_eq!(fast.unchanged, 2);
    }

    #[test]
    fn distill_log_output_folds_noise_and_preserves_errors() {
        let noisy = "\
\x1b[32mCompiling foo v0.1.0\x1b[0m
\rprogress 10%\rprogress 20%
progress 30%
progress 40%
error[E0308]: mismatched types
  --> src/lib.rs:12:5
Checking bar v0.2.0
Checking baz v0.3.0
warning: unused variable x
";
        let distilled = distill_log_output(noisy, 20);
        assert!(!distilled.contains("\x1b["));
        assert!(distilled.contains("[... repeated 3x]"));
        assert!(distilled.contains("error[E0308]: mismatched types"));
        assert!(distilled.contains("src/lib.rs:12:5"));
        assert!(distilled.contains("warning: unused variable x"));
    }
}
