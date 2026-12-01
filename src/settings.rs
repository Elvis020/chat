//! What survives a restart, stored as JSON in Application Support: the projects on
//! the rail and the agents that can be started. No credentials live here; each
//! agent uses whatever sign-in its own CLI already holds.
pub use crate::agent::AgentSpec;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// What sending another message does while the agent is still working.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FollowUpMode {
    /// Hold the message until the current turn finishes.
    Queue,
    /// Deliver the message to the running turn immediately.
    #[default]
    Steer,
}

/// What orders the thread list, newest first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadSort {
    /// The latest message sent or turn finished.
    #[default]
    LastActive,
    /// The first message sent.
    Created,
}

/// How a turn's thinking and tool calls show in the transcript.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActivityMode {
    /// Never shown; edits that open a diff still are.
    Hidden,
    /// Shown while the turn runs, then folded into one line at its end.
    #[default]
    Summary,
    /// Always shown in place.
    Visible,
}

/// The dark palette used when the system appearance (or `CHAT_THEME`) is dark.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreset {
    /// Chat's default: the soft, high-contrast Dracula palette.
    #[default]
    DraculaSoft,
    OneDark,
    Midnight,
}

impl gpui::Global for ThemePreset {}

impl ThemePreset {
    pub const ALL: [Self; 3] = [Self::DraculaSoft, Self::OneDark, Self::Midnight];

    pub const fn label(self) -> &'static str {
        match self {
            Self::DraculaSoft => "Dracula Soft",
            Self::OneDark => "One Dark",
            Self::Midnight => "Midnight",
        }
    }
}

/// A project on the rail: its main folder (where agents run and threads are
/// filed), the name it goes by, and any further folders it spans.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "SavedEntry")]
pub struct ProjectEntry {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<PathBuf>,
}

/// Earlier settings listed projects as bare paths.
#[derive(Deserialize)]
#[serde(untagged)]
enum SavedEntry {
    Path(PathBuf),
    Full {
        path: PathBuf,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        folders: Vec<PathBuf>,
    },
}
impl From<SavedEntry> for ProjectEntry {
    fn from(saved: SavedEntry) -> Self {
        match saved {
            SavedEntry::Path(path) => Self { path, name: None, folders: Vec::new() },
            SavedEntry::Full { path, name, folders } => Self { path, name, folders },
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub projects: Vec<ProjectEntry>,
    /// Folder projects deliberately removed from the sidebar. They are kept
    /// only to restore their display name and additional roots if re-added.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_projects: Vec<ProjectEntry>,
    /// Any command that speaks ACP on stdio can be listed here.
    pub agents: Vec<AgentSpec>,
    /// The agent new threads start with: the last one picked.
    pub agent: usize,
    /// Interface and code fonts by family name; unset means the default.
    pub ui_font: Option<String>,
    pub mono_font: Option<String>,
    /// Base sizes for interface copy and monospace content; unset means the default.
    pub ui_font_size: Option<f32>,
    pub mono_font_size: Option<f32>,
    /// The palette to use for dark appearance. Light follows the system palette.
    #[serde(default)]
    pub theme_preset: ThemePreset,
    /// How messages sent during a running turn are delivered.
    pub follow_up_mode: FollowUpMode,
    /// How thinking and tool calls show in the transcript.
    pub activity: ActivityMode,
    /// What orders the thread list.
    pub thread_sort: ThreadSort,
    /// Whether threads that finish or need an answer out of sight post a
    /// system notification; unset means they do.
    pub notifications: Option<bool>,
    /// Columns per tab stop in code views; unset means the default (4).
    pub tab_width: Option<usize>,
    /// Whether code views draw indent guides; unset means they do.
    pub indent_guides: Option<bool>,
    /// The commit box's height, once dragged; unset means it grows with its text.
    pub commit_box_height: Option<f32>,
    /// Whether missions (tiny games from the status bar) are offered; unset means they are.
    pub missions: Option<bool>,
    /// Whether an image's change shows before above after rather than beside it.
    pub image_diff_stacked: bool,
    /// Language servers beside or instead of the defaults, matched by name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub language_servers: Vec<crate::lsp::ServerSpec>,
    /// Compress noisy agent shell output via `ztk` (hooks for Claude/Gemini,
    /// concise session guidance for Codex, and live savings telemetry).
    #[serde(default)]
    pub ztk_compression: bool,
    /// Canonical `SKILL.md` paths disabled for threads created in each project.
    /// Existing threads keep their own snapshot, so changing this only affects
    /// future work. Keeping this map separate from `projects` means removing a
    /// project and adding it again does not forget its choices.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_disabled_skills: BTreeMap<PathBuf, Vec<PathBuf>>,
}

/// The commit box can't be dragged shorter than this.
pub const COMMIT_BOX_MIN: f32 = 96.;

/// Where settings live; `CHAT_CONFIG_DIR` overrides it, for trying things out.
pub fn dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CHAT_CONFIG_DIR") {
        return Some(dir.into());
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    Some(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Chat")
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config")).join("chat")
    })
}

impl Settings {
    /// The canonical disabled-skill paths for `project`, in stable order.
    pub fn disabled_skills_for(&self, project: &Path) -> Vec<PathBuf> {
        let key = canonical_path(project);
        self.project_disabled_skills
            .get(&key)
            .cloned()
            .unwrap_or_default()
    }

    /// Set one future-thread skill exclusion, normalizing both keys and values.
    pub fn set_skill_disabled(&mut self, project: &Path, skill: &Path, disabled: bool) {
        let project = canonical_path(project);
        let skill = canonical_path(skill);
        let skills = self
            .project_disabled_skills
            .entry(project.clone())
            .or_default();
        if disabled {
            if !skills.contains(&skill) {
                skills.push(skill);
                skills.sort();
            }
        } else {
            skills.retain(|path| path != &skill);
            if skills.is_empty() {
                self.project_disabled_skills.remove(&project);
            }
        }
    }

    pub fn load() -> Self {
        let mut settings = dir()
            .and_then(|d| std::fs::read(d.join("settings.json")).ok())
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .unwrap_or_default();
        if settings.agents.is_empty() {
            settings.agents = AgentSpec::defaults();
        }
        settings.agent = settings.agent.min(settings.agents.len() - 1);
        settings.ui_font_size = settings.ui_font_size.filter(|size| size.is_finite() && (11.0..=16.0).contains(size));
        settings.mono_font_size = settings.mono_font_size.filter(|size| size.is_finite() && (10.0..=16.0).contains(size));
        settings.tab_width = settings.tab_width.filter(|width| (1..=8).contains(width));
        settings.commit_box_height = settings.commit_box_height.filter(|h| h.is_finite() && *h >= COMMIT_BOX_MIN);
        settings
    }
    pub fn save(&self) -> anyhow::Result<()> {
        let dir = dir().ok_or_else(|| anyhow::anyhow!("no home directory"))?;
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("settings.json"), serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
    /// Where threads that belong to no project run.
    pub fn scratch() -> PathBuf {
        let dir = dir().unwrap_or_else(std::env::temp_dir).join("scratch");
        let _ = std::fs::create_dir_all(&dir);
        dir
    }
}

fn canonical_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_settings_default_to_steer_mode() {
        let settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.follow_up_mode, FollowUpMode::Steer);
    }

    #[test]
    fn activity_defaults_to_summary_and_round_trips() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.activity, ActivityMode::Summary);
        let settings = Settings { activity: ActivityMode::Hidden, ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.activity, ActivityMode::Hidden);
    }

    #[test]
    fn old_settings_default_to_dracula_soft() {
        let settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.theme_preset, ThemePreset::DraculaSoft);
    }

    #[test]
    fn theme_preset_round_trips() {
        let settings = Settings {
            theme_preset: ThemePreset::Midnight,
            ..Default::default()
        };
        let restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.theme_preset, ThemePreset::Midnight);
    }

    #[test]
    fn projects_read_bare_paths_and_full_entries() {
        let settings: Settings =
            serde_json::from_str(r#"{"projects": ["/a", {"path": "/b", "name": "Bee", "folders": ["/c"]}]}"#).unwrap();
        assert_eq!(settings.projects[0], ProjectEntry { path: "/a".into(), name: None, folders: vec![] });
        assert_eq!(settings.projects[1].name.as_deref(), Some("Bee"));
        assert_eq!(settings.projects[1].folders, [PathBuf::from("/c")]);
        let again: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(again.projects, settings.projects);
    }

    #[test]
    fn project_skill_defaults_round_trip_without_requiring_a_project_entry() {
        let project = PathBuf::from("/project");
        let skill = PathBuf::from("/shared/example/SKILL.md");
        let mut settings = Settings::default();
        settings.set_skill_disabled(&project, &skill, true);
        let restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.disabled_skills_for(&project), [skill]);
        assert!(
            restored.projects.is_empty(),
            "removing and re-adding a project keeps its independent skill defaults"
        );
    }

    #[test]
    fn follow_up_mode_round_trips() {
        let settings = Settings { follow_up_mode: FollowUpMode::Queue, ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.follow_up_mode, FollowUpMode::Queue);
    }

    #[test]
    fn typography_sizes_are_optional_and_round_trip() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.ui_font_size, None);
        assert_eq!(old.mono_font_size, None);

        let settings = Settings { ui_font_size: Some(15.), mono_font_size: Some(14.), ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.ui_font_size, Some(15.));
        assert_eq!(restored.mono_font_size, Some(14.));
    }

    #[test]
    fn indentation_is_optional_and_round_trips() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.tab_width, None);
        assert_eq!(old.indent_guides, None);

        let settings = Settings { tab_width: Some(2), indent_guides: Some(false), ..Default::default() };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        assert_eq!(restored.tab_width, Some(2));
        assert_eq!(restored.indent_guides, Some(false));
    }
}
