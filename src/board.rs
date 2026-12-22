//! Per-project Jira/Kanban board persistence and task lifecycle helpers.
//!
//! Each project owns one persistent board stored in Application Support
//! (`boards.json`) keyed by the project's primary root path so repository git
//! status stays clean. Cards stay on the board across threads and restarts.

use crate::model::ThreadState;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoardColumn {
    #[default]
    Todo,
    InProgress,
    InReview,
    Done,
}

impl BoardColumn {
    pub const ALL: [Self; 4] = [Self::Todo, Self::InProgress, Self::InReview, Self::Done];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Todo => "To Do",
            Self::InProgress => "In Progress",
            Self::InReview => "In Review",
            Self::Done => "Done",
        }
    }

    pub const fn next(self) -> Option<Self> {
        match self {
            Self::Todo => Some(Self::InProgress),
            Self::InProgress => Some(Self::InReview),
            Self::InReview => Some(Self::Done),
            Self::Done => None,
        }
    }

    pub const fn prev(self) -> Option<Self> {
        match self {
            Self::Todo => None,
            Self::InProgress => Some(Self::Todo),
            Self::InReview => Some(Self::InProgress),
            Self::Done => Some(Self::InReview),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRunMode {
    #[default]
    Normal,
    Worktree,
    Scout,
    Race,
}

impl TaskRunMode {
    pub const ALL: [Self; 4] = [Self::Normal, Self::Worktree, Self::Scout, Self::Race];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Worktree => "Worktree",
            Self::Scout => "Scout",
            Self::Race => "Race",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardTask {
    pub id: u64,
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub column: BoardColumn,
    #[serde(default)]
    pub mode: TaskRunMode,
    /// Runtime thread id in the active session (not persisted across restarts).
    #[serde(skip)]
    pub thread_id: Option<usize>,
    /// Database row id of the linked thread so links survive restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_stored_id: Option<i64>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

impl BoardTask {
    pub fn matches_thread(&self, thread_id: usize, stored_id: Option<i64>) -> bool {
        if self.thread_id == Some(thread_id) {
            return true;
        }
        if let (Some(a), Some(b)) = (self.thread_stored_id, stored_id) {
            return a == b;
        }
        false
    }

    pub fn has_linked_thread(&self) -> bool {
        self.thread_id.is_some() || self.thread_stored_id.is_some()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectBoard {
    #[serde(default = "default_next_number")]
    pub next_number: u64,
    #[serde(default)]
    pub tasks: Vec<BoardTask>,
}

fn default_next_number() -> u64 {
    1
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardStore {
    #[serde(default = "default_next_task_id")]
    next_task_id: u64,
    #[serde(default)]
    boards: BTreeMap<PathBuf, ProjectBoard>,
}

fn default_next_task_id() -> u64 {
    1
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Derive a short uppercase Jira-like key prefix from a project name (e.g. "chat" -> "CHAT").
pub fn project_prefix(project_name: &str) -> String {
    let mut prefix: String = project_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(5)
        .collect::<String>()
        .to_ascii_uppercase();
    if prefix.is_empty() {
        prefix.push_str("TASK");
    }
    prefix
}

/// Stable storage key for a project given its primary root (or fallback name).
pub fn project_key(root: Option<&Path>, fallback_name: &str) -> PathBuf {
    match root {
        Some(path) => path.to_path_buf(),
        None => PathBuf::from(format!("__project__/{fallback_name}")),
    }
}

impl BoardStore {
    pub fn path() -> Option<PathBuf> {
        crate::settings::dir().map(|d| d.join("boards.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(bytes) = fs::read(path) else {
            return Self::default();
        };
        let mut store: Self = serde_json::from_slice(&bytes).unwrap_or_default();
        store.ensure_monotonic_ids();
        store
    }

    pub fn save(&self) -> io::Result<()> {
        let Some(path) = Self::path() else {
            return Ok(());
        };
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    fn ensure_monotonic_ids(&mut self) {
        let max_id = self
            .boards
            .values()
            .flat_map(|b| b.tasks.iter().map(|t| t.id))
            .max()
            .unwrap_or(0);
        if self.next_task_id <= max_id {
            self.next_task_id = max_id + 1;
        }
        for board in self.boards.values_mut() {
            if board.next_number == 0 {
                board.next_number = (board.tasks.len() as u64) + 1;
            }
        }
    }

    pub fn tasks_for(&self, project_key: &Path) -> &[BoardTask] {
        self.boards
            .get(project_key)
            .map(|b| b.tasks.as_slice())
            .unwrap_or(&[])
    }

    pub fn task_count(&self, project_key: &Path) -> usize {
        self.tasks_for(project_key).len()
    }

    pub fn get_task(&self, project_key: &Path, task_id: u64) -> Option<&BoardTask> {
        self.tasks_for(project_key).iter().find(|t| t.id == task_id)
    }

    pub fn get_task_mut(&mut self, project_key: &Path, task_id: u64) -> Option<&mut BoardTask> {
        self.boards
            .get_mut(project_key)
            .and_then(|b| b.tasks.iter_mut().find(|t| t.id == task_id))
    }

    pub fn find_by_thread(
        &self,
        project_key: &Path,
        thread_id: usize,
        stored_id: Option<i64>,
    ) -> Option<&BoardTask> {
        self.tasks_for(project_key)
            .iter()
            .find(|t| t.matches_thread(thread_id, stored_id))
    }

    pub fn add_task(
        &mut self,
        project_key: &Path,
        project_name: &str,
        title: String,
        prompt: String,
        column: BoardColumn,
        mode: TaskRunMode,
    ) -> BoardTask {
        let id = self.next_task_id;
        self.next_task_id += 1;
        let prefix = project_prefix(project_name);
        let board = self.boards.entry(project_key.to_path_buf()).or_default();
        let num = board.next_number.max(1);
        board.next_number = num + 1;
        let now = now_ms();
        let clean_title = title.trim().to_string();
        let clean_prompt = if prompt.trim().is_empty() {
            clean_title.clone()
        } else {
            prompt.trim().to_string()
        };
        let task = BoardTask {
            id,
            key: format!("{prefix}-{num}"),
            title: clean_title,
            prompt: clean_prompt,
            column,
            mode,
            thread_id: None,
            thread_stored_id: None,
            created_at: now,
            updated_at: now,
        };
        board.tasks.insert(0, task.clone());
        task
    }

    /// Pin an existing chat thread to the project board, returning the existing
    /// card if already pinned.
    pub fn pin_thread(
        &mut self,
        project_key: &Path,
        project_name: &str,
        thread_id: usize,
        stored_id: Option<i64>,
        title: String,
        prompt: String,
        state: ThreadState,
    ) -> (BoardTask, bool) {
        if let Some(existing) = self
            .boards
            .get_mut(project_key)
            .and_then(|b| b.tasks.iter_mut().find(|t| t.matches_thread(thread_id, stored_id)))
        {
            existing.thread_id = Some(thread_id);
            if stored_id.is_some() {
                existing.thread_stored_id = stored_id;
            }
            return (existing.clone(), false);
        }
        let col = match state {
            ThreadState::Running => BoardColumn::InProgress,
            ThreadState::Waiting | ThreadState::Done | ThreadState::Failed => BoardColumn::InReview,
            ThreadState::Idle => BoardColumn::Todo,
        };
        let mut task = self.add_task(
            project_key,
            project_name,
            title,
            prompt,
            col,
            TaskRunMode::Normal,
        );
        task.thread_id = Some(thread_id);
        task.thread_stored_id = stored_id;
        if let Some(saved) = self.get_task_mut(project_key, task.id) {
            saved.thread_id = Some(thread_id);
            saved.thread_stored_id = stored_id;
        }
        (task, true)
    }

    pub fn link_thread(
        &mut self,
        project_key: &Path,
        task_id: u64,
        thread_id: usize,
        stored_id: Option<i64>,
    ) -> bool {
        let Some(task) = self.get_task_mut(project_key, task_id) else {
            return false;
        };
        task.thread_id = Some(thread_id);
        if stored_id.is_some() {
            task.thread_stored_id = stored_id;
        }
        task.updated_at = now_ms();
        true
    }

    pub fn move_task(&mut self, project_key: &Path, task_id: u64, column: BoardColumn) -> bool {
        let Some(task) = self.get_task_mut(project_key, task_id) else {
            return false;
        };
        if task.column == column {
            return false;
        }
        task.column = column;
        task.updated_at = now_ms();
        true
    }

    pub fn update_task(
        &mut self,
        project_key: &Path,
        task_id: u64,
        title: String,
        prompt: String,
        column: BoardColumn,
        mode: TaskRunMode,
    ) -> bool {
        let Some(task) = self.get_task_mut(project_key, task_id) else {
            return false;
        };
        let clean_title = title.trim();
        if !clean_title.is_empty() {
            task.title = clean_title.to_string();
        }
        task.prompt = prompt.trim().to_string();
        task.column = column;
        task.mode = mode;
        task.updated_at = now_ms();
        true
    }

    pub fn delete_task(&mut self, project_key: &Path, task_id: u64) -> bool {
        let Some(board) = self.boards.get_mut(project_key) else {
            return false;
        };
        let before = board.tasks.len();
        board.tasks.retain(|t| t.id != task_id);
        board.tasks.len() != before
    }

    /// Synchronize a linked card's column when its thread transitions state.
    /// Returns true if any card changed.
    pub fn sync_thread_state(
        &mut self,
        project_key: &Path,
        thread_id: usize,
        stored_id: Option<i64>,
        state: ThreadState,
    ) -> bool {
        let Some(board) = self.boards.get_mut(project_key) else {
            return false;
        };
        let mut changed = false;
        for task in &mut board.tasks {
            if !task.matches_thread(thread_id, stored_id) {
                continue;
            }
            if task.thread_id != Some(thread_id) {
                task.thread_id = Some(thread_id);
            }
            if stored_id.is_some() && task.thread_stored_id != stored_id {
                task.thread_stored_id = stored_id;
                changed = true;
            }
            let next_col = match state {
                ThreadState::Running => match task.column {
                    BoardColumn::Todo | BoardColumn::InReview | BoardColumn::Done => {
                        Some(BoardColumn::InProgress)
                    }
                    BoardColumn::InProgress => None,
                },
                ThreadState::Waiting | ThreadState::Done | ThreadState::Failed => {
                    if task.column == BoardColumn::InProgress {
                        Some(BoardColumn::InReview)
                    } else {
                        None
                    }
                }
                ThreadState::Idle => None,
            };
            if let Some(col) = next_col {
                task.column = col;
                task.updated_at = now_ms();
                changed = true;
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_prefix_extracts_uppercase_alnum() {
        assert_eq!(project_prefix("chat"), "CHAT");
        assert_eq!(project_prefix("bonarda-budget-sync"), "BONAR");
        assert_eq!(project_prefix("..."), "TASK");
    }

    #[test]
    fn add_move_update_delete_and_round_trip() {
        let mut store = BoardStore::default();
        let proj = PathBuf::from("/tmp/repo-chat");

        let t1 = store.add_task(
            &proj,
            "chat",
            "Add board store".into(),
            "Persist board cards".into(),
            BoardColumn::Todo,
            TaskRunMode::Worktree,
        );
        let t2 = store.add_task(
            &proj,
            "chat",
            "Wire toggle".into(),
            "".into(),
            BoardColumn::Todo,
            TaskRunMode::Normal,
        );

        assert_eq!(t1.key, "CHAT-1");
        assert_eq!(t2.key, "CHAT-2");
        assert_eq!(t2.prompt, "Wire toggle");
        assert_eq!(store.task_count(&proj), 2);

        assert!(store.move_task(&proj, t1.id, BoardColumn::InProgress));
        assert_eq!(store.get_task(&proj, t1.id).unwrap().column, BoardColumn::InProgress);

        assert!(store.update_task(
            &proj,
            t1.id,
            "Add project board store".into(),
            "Persist per project".into(),
            BoardColumn::InReview,
            TaskRunMode::Scout,
        ));
        let updated = store.get_task(&proj, t1.id).unwrap();
        assert_eq!(updated.title, "Add project board store");
        assert_eq!(updated.mode, TaskRunMode::Scout);

        let dir = std::env::temp_dir().join(format!("chat_board_test_{}", now_ms()));
        let file = dir.join("boards.json");
        store.save_to(&file).unwrap();
        let loaded = BoardStore::load_from(&file);
        assert_eq!(loaded.task_count(&proj), 2);
        assert_eq!(loaded.get_task(&proj, t1.id).unwrap().key, "CHAT-1");
        let _ = fs::remove_dir_all(&dir);

        assert!(store.delete_task(&proj, t2.id));
        assert_eq!(store.task_count(&proj), 1);
    }

    #[test]
    fn pin_thread_deduplicates_and_syncs_state() {
        let mut store = BoardStore::default();
        let proj = PathBuf::from("/tmp/repo-pin");

        let (card, created) = store.pin_thread(
            &proj,
            "chat",
            42,
            Some(9001),
            "Fix LSP diagnostics".into(),
            "Fix LSP diagnostics".into(),
            ThreadState::Running,
        );
        assert!(created);
        assert_eq!(card.column, BoardColumn::InProgress);

        let (dup, created_again) = store.pin_thread(
            &proj,
            "chat",
            42,
            Some(9001),
            "Fix LSP diagnostics".into(),
            "Fix LSP diagnostics".into(),
            ThreadState::Done,
        );
        assert!(!created_again);
        assert_eq!(dup.id, card.id);

        assert!(store.sync_thread_state(&proj, 42, Some(9001), ThreadState::Done));
        assert_eq!(
            store.get_task(&proj, card.id).unwrap().column,
            BoardColumn::InReview
        );

        assert!(store.move_task(&proj, card.id, BoardColumn::Done));
        // Finishing again does not yank a Done card back to InReview.
        assert!(!store.sync_thread_state(&proj, 42, Some(9001), ThreadState::Done));
        assert_eq!(
            store.get_task(&proj, card.id).unwrap().column,
            BoardColumn::Done
        );

        // Sending a new follow-up (Running) brings it back to InProgress.
        assert!(store.sync_thread_state(&proj, 42, Some(9001), ThreadState::Running));
        assert_eq!(
            store.get_task(&proj, card.id).unwrap().column,
            BoardColumn::InProgress
        );
    }
}
