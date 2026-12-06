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

/// Preset skill filter profiles that trim a project's catalog to relevant skills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillProfile {
    All,
    Minimal,
    Frontend,
    Rust,
    Review,
}

impl SkillProfile {
    pub const ALL: [SkillProfile; 5] = [
        Self::All,
        Self::Frontend,
        Self::Rust,
        Self::Review,
        Self::Minimal,
    ];

    pub const fn label(&self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Minimal => "Minimal",
            Self::Frontend => "Frontend",
            Self::Rust => "Rust",
            Self::Review => "Review",
        }
    }

    pub fn matches(&self, skill_name: &str, description: &str) -> bool {
        if *self == Self::All {
            return true;
        }
        let name = skill_name.to_ascii_lowercase();
        if matches!(name.as_str(), "codebase-indexer" | "codebase_indexer") {
            return true;
        }
        if *self == Self::Minimal {
            return has_any_token(
                &name,
                &[],
                &["ztk", "security", "debug", "plan", "test", "git", "compact", "pstack"],
            );
        }
        let desc = description.to_ascii_lowercase();
        match self {
            Self::All | Self::Minimal => unreachable!(),
            Self::Frontend => {
                let exact = ["ui", "uikit", "uis", "css", "scss", "emil", "ztk"];
                let prefixes = [
                    "design",
                    "redesign",
                    "frontend",
                    "animat",
                    "thumb",
                    "revisit",
                    "mobbin",
                    "minimalist",
                    "impeccable",
                    "browser",
                    "ztk",
                ];
                let phrases = ["front-end", "css"];
                matches_text(&name, &exact, &prefixes, &phrases)
                    || matches_text(&desc, &exact, &prefixes, &phrases)
            }
            Self::Rust => {
                let exact = ["ztk"];
                let prefixes = [
                    "rust",
                    "cargo",
                    "gpui",
                    "debug",
                    "security",
                    "ztk",
                    "cloudflare",
                    "wrangler",
                ];
                let has_perf = |text: &str| {
                    text.split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|tok| tok.starts_with("perf") && !tok.starts_with("perfect"))
                };
                matches_text(&name, &exact, &prefixes, &[])
                    || matches_text(&desc, &exact, &prefixes, &[])
                    || has_perf(&name)
                    || has_perf(&desc)
            }
            Self::Review => {
                let prefixes = ["review", "security", "debug", "audit", "test", "ztk"];
                let phrases = ["thumb-first"];
                matches_text(&name, &[], &prefixes, &phrases)
                    || matches_text(&desc, &[], &prefixes, &phrases)
            }
        }
    }
}

fn has_any_token(lower: &str, exact: &[&str], prefixes: &[&str]) -> bool {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .any(|tok| exact.contains(&tok) || prefixes.iter().any(|p| tok.starts_with(p)))
}

fn matches_text(lower: &str, exact: &[&str], prefixes: &[&str], phrases: &[&str]) -> bool {
    phrases.iter().any(|p| lower.contains(p)) || has_any_token(lower, exact, prefixes)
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

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    /// Whether missions (tiny games from the status bar) are offered; unset means disabled.
    pub missions: Option<bool>,
    /// Whether ambient snowfall is shown in the chat pane; unset means disabled.
    pub snow: Option<bool>,
    /// Whether an image's change shows before above after rather than beside it.
    pub image_diff_stacked: bool,
    /// Language servers beside or instead of the defaults, matched by name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub language_servers: Vec<crate::lsp::ServerSpec>,
    /// Compress noisy agent shell output via `ztk` (hooks for Claude/Gemini,
    /// concise session guidance for Codex, and live savings telemetry); enabled by default.
    #[serde(default = "default_true")]
    pub ztk_compression: bool,
    /// Attach the local Revisit UI & Animation Library stdio MCP server and
    /// session rule to Claude Code and Codex threads (Antigravity loads its own).
    #[serde(default)]
    pub revisit_ui: bool,
    /// Authorize Claude Code and Codex threads in Chat to run `git add`,
    /// `git commit`, `git push`, and `gh pr` commands when explicitly asked by
    /// the user, overriding global `AGENTS.md` / `CLAUDE.md` bans; unset means disabled.
    pub allow_git_push_pr: Option<bool>,
    /// Evaluate projects locally with the native Rust codebase indexer and inject
    /// compact session guidance when `.codebase-indexer/docs/` exists; unset means enabled.
    pub codebase_indexer: Option<bool>,
    /// Automatically hand off to a fresh thread with a compact digest when
    /// context usage reaches `auto_handoff_tokens` or 75% of the window; unset means enabled.
    pub auto_handoff: Option<bool>,
    /// Token cap for the context kill switch / auto-handoff; unset means 250,000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_handoff_tokens: Option<u64>,
    /// Optional override path to Revisit's `ui_mcp.py` script.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revisit_ui_script: Option<PathBuf>,
    /// Canonical `SKILL.md` paths disabled for threads created in each project.
    /// Existing threads keep their own snapshot, so changing this only affects
    /// future work. Keeping this map separate from `projects` means removing a
    /// project and adding it again does not forget its choices.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_disabled_skills: BTreeMap<PathBuf, Vec<PathBuf>>,
    /// The setting choices (id, value) last made for each agent, by agent
    /// name, so a thread handed to an agent opens on the model, effort, and
    /// mode the user last picked for it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_picks: BTreeMap<String, Vec<(String, String)>>,
}

fn default_true() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            removed_projects: Vec::new(),
            agents: Vec::new(),
            agent: 0,
            ui_font: None,
            mono_font: None,
            ui_font_size: None,
            mono_font_size: None,
            theme_preset: ThemePreset::default(),
            follow_up_mode: FollowUpMode::default(),
            activity: ActivityMode::default(),
            thread_sort: ThreadSort::default(),
            notifications: None,
            tab_width: None,
            indent_guides: None,
            commit_box_height: None,
            missions: None,
            snow: None,
            image_diff_stacked: false,
            language_servers: Vec::new(),
            ztk_compression: true,
            revisit_ui: false,
            allow_git_push_pr: None,
            codebase_indexer: None,
            auto_handoff: None,
            auto_handoff_tokens: None,
            revisit_ui_script: None,
            project_disabled_skills: BTreeMap::new(),
            agent_picks: BTreeMap::new(),
        }
    }
}

/// The commit box can't be dragged shorter than this.
pub const COMMIT_BOX_MIN: f32 = 96.;
/// Default token cap for the context kill switch and auto-handoff.
pub const DEFAULT_AUTO_HANDOFF_TOKENS: u64 = 250_000;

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
    /// Whether the native Rust codebase indexer and session guidance are enabled.
    pub fn codebase_indexer_enabled(&self) -> bool {
        self.codebase_indexer != Some(false)
    }

    /// Whether the turn-boundary context kill switch / auto-handoff is enabled.
    pub fn auto_handoff_enabled(&self) -> bool {
        self.auto_handoff != Some(false)
    }

    /// Configured token cap for the context kill switch / auto-handoff.
    pub fn effective_auto_handoff_tokens(&self) -> u64 {
        self.auto_handoff_tokens
            .unwrap_or(DEFAULT_AUTO_HANDOFF_TOKENS)
            .clamp(50_000, 1_000_000)
    }

    /// Effective token threshold for `window_size`: the lesser of `token_cap`
    /// and 75% of `window_size` (or `token_cap` when `window_size == 0`).
    pub fn context_handoff_limit(token_cap: u64, window_size: u64) -> u64 {
        if window_size > 0 {
            token_cap.min((window_size.saturating_mul(3)) / 4).max(1)
        } else {
            token_cap.max(1)
        }
    }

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

    /// Apply a preset skill profile to `project`, disabling every skill in
    /// `available_skills` that does not match `profile`, and return the count
    /// of enabled skills.
    pub fn apply_skill_profile(
        &mut self,
        project: &Path,
        available_skills: &[(PathBuf, String, String)],
        profile: SkillProfile,
    ) -> usize {
        let project = canonical_path(project);
        if profile == SkillProfile::All {
            self.project_disabled_skills.remove(&project);
            return available_skills.len();
        }
        let mut disabled = Vec::new();
        let mut enabled = 0;
        for (path, name, description) in available_skills {
            if profile.matches(name, description) {
                enabled += 1;
            } else {
                disabled.push(canonical_path(path));
            }
        }
        disabled.sort();
        disabled.dedup();
        if disabled.is_empty() {
            self.project_disabled_skills.remove(&project);
        } else {
            self.project_disabled_skills.insert(project, disabled);
        }
        enabled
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
        settings.auto_handoff_tokens = settings
            .auto_handoff_tokens
            .filter(|tokens| (50_000..=1_000_000).contains(tokens));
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

    #[test]
    fn skill_profiles_filter_and_update_project_disabled_skills() {
        let project = PathBuf::from("/project");
        let ui_skill = PathBuf::from("/skills/revisit-ui/SKILL.md");
        let design_skill = PathBuf::from("/skills/make-interfaces-feel-better/SKILL.md");
        let rust_skill = PathBuf::from("/skills/gpui-perf/SKILL.md");
        let worker_skill = PathBuf::from("/skills/wrangler/SKILL.md");
        let review_skill = PathBuf::from("/skills/security-review/SKILL.md");
        let audit_skill = PathBuf::from("/skills/thumb-first/SKILL.md");
        let ztk_skill = PathBuf::from("/skills/ztk/SKILL.md");
        let git_skill = PathBuf::from("/skills/git-workflow/SKILL.md");
        let java_skill = PathBuf::from("/skills/java-coding-standards/SKILL.md");

        let catalog = vec![
            (
                ui_skill.clone(),
                "revisit-ui".into(),
                "Consult the personal Revisit UI library".into(),
            ),
            (
                design_skill.clone(),
                "make-interfaces-feel-better".into(),
                "Design engineering principles and animations for interfaces".into(),
            ),
            (
                rust_skill.clone(),
                "gpui-perf".into(),
                "Build and profile GPUI Rust components without trust gaps".into(),
            ),
            (
                worker_skill.clone(),
                "wrangler".into(),
                "Cloudflare Workers CLI".into(),
            ),
            (
                review_skill.clone(),
                "security-review".into(),
                "Security checklist for auth and untrusted inputs".into(),
            ),
            (
                audit_skill.clone(),
                "thumb-first".into(),
                "Mobile UX review and design audit".into(),
            ),
            (
                ztk_skill.clone(),
                "ztk".into(),
                "Inspect shell token compression savings".into(),
            ),
            (
                git_skill.clone(),
                "git-workflow".into(),
                "Preview diff and branch helpers".into(),
            ),
            (
                java_skill.clone(),
                "java-coding-standards".into(),
                "Spring Boot coding standards".into(),
            ),
        ];

        let mut settings = Settings::default();

        // Frontend: matches UI, design/animation, thumb-first, ztk; excludes gpui-perf ("build" != "ui"), wrangler, security-review, git-workflow, java.
        let enabled = settings.apply_skill_profile(&project, &catalog, SkillProfile::Frontend);
        assert_eq!(enabled, 4);
        assert_eq!(
            settings.disabled_skills_for(&project),
            vec![
                git_skill.clone(),
                rust_skill.clone(),
                java_skill.clone(),
                review_skill.clone(),
                worker_skill.clone(),
            ]
        );

        // Rust: matches gpui-perf, wrangler, security-review, ztk; excludes frontend/audit/git/java (even though security-review mentions "untrusted" and gpui-perf doesn't match Frontend).
        let enabled = settings.apply_skill_profile(&project, &catalog, SkillProfile::Rust);
        assert_eq!(enabled, 4);
        let disabled = settings.disabled_skills_for(&project);
        assert!(!disabled.contains(&rust_skill));
        assert!(!disabled.contains(&worker_skill));
        assert!(!disabled.contains(&review_skill));
        assert!(!disabled.contains(&ztk_skill));
        assert!(disabled.contains(&ui_skill));
        assert!(disabled.contains(&java_skill));

        // Review: matches security-review, thumb-first, ztk; excludes git-workflow even though description says "Preview".
        let enabled = settings.apply_skill_profile(&project, &catalog, SkillProfile::Review);
        assert_eq!(enabled, 3);
        let disabled = settings.disabled_skills_for(&project);
        assert!(!disabled.contains(&review_skill));
        assert!(!disabled.contains(&audit_skill));
        assert!(!disabled.contains(&ztk_skill));
        assert!(disabled.contains(&git_skill));
        assert!(disabled.contains(&rust_skill));

        // Minimal: matches only core universal skill names (security-review, ztk, git-workflow).
        let enabled = settings.apply_skill_profile(&project, &catalog, SkillProfile::Minimal);
        assert_eq!(enabled, 3);
        let disabled = settings.disabled_skills_for(&project);
        assert!(!disabled.contains(&review_skill));
        assert!(!disabled.contains(&ztk_skill));
        assert!(!disabled.contains(&git_skill));
        assert!(disabled.contains(&ui_skill));
        assert!(disabled.contains(&design_skill));
        assert!(disabled.contains(&rust_skill));
        assert!(disabled.contains(&audit_skill));

        // All: enables everything and removes the project entry from project_disabled_skills.
        let enabled = settings.apply_skill_profile(&project, &catalog, SkillProfile::All);
        assert_eq!(enabled, catalog.len());
        assert!(settings.disabled_skills_for(&project).is_empty());
        assert!(!settings.project_disabled_skills.contains_key(&project));

        // When every available skill matches a non-All profile, the map entry is also removed.
        let minimal_only = vec![(ztk_skill.clone(), "ztk".into(), "".into())];
        settings.set_skill_disabled(&project, &java_skill, true);
        let enabled = settings.apply_skill_profile(&project, &minimal_only, SkillProfile::Minimal);
        assert_eq!(enabled, 1);
        assert!(!settings.project_disabled_skills.contains_key(&project));
    }

    #[test]
    fn codebase_indexer_defaults_to_enabled_and_round_trips() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(old.codebase_indexer, None);
        assert!(old.codebase_indexer_enabled());
        assert!(Settings::default().codebase_indexer_enabled());

        let disabled = Settings {
            codebase_indexer: Some(false),
            ..Default::default()
        };
        assert!(!disabled.codebase_indexer_enabled());
        let restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&disabled).unwrap()).unwrap();
        assert_eq!(restored.codebase_indexer, Some(false));
        assert!(!restored.codebase_indexer_enabled());
    }

    #[test]
    fn ztk_compression_defaults_to_enabled_and_round_trips() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.ztk_compression);
        assert!(Settings::default().ztk_compression);

        let disabled = Settings {
            ztk_compression: false,
            ..Default::default()
        };
        let restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&disabled).unwrap()).unwrap();
        assert!(!restored.ztk_compression);
    }

    #[test]
    fn auto_handoff_defaults_to_enabled_and_scales_with_window() {
        let old: Settings = serde_json::from_str("{}").unwrap();
        assert!(old.auto_handoff_enabled());
        assert_eq!(old.effective_auto_handoff_tokens(), DEFAULT_AUTO_HANDOFF_TOKENS);
        assert_eq!(Settings::context_handoff_limit(250_000, 1_000_000), 250_000);
        assert_eq!(Settings::context_handoff_limit(250_000, 200_000), 150_000);
        assert_eq!(Settings::context_handoff_limit(250_000, 0), 250_000);

        let disabled = Settings {
            auto_handoff: Some(false),
            auto_handoff_tokens: Some(180_000),
            ..Default::default()
        };
        let restored: Settings =
            serde_json::from_slice(&serde_json::to_vec(&disabled).unwrap()).unwrap();
        assert!(!restored.auto_handoff_enabled());
        assert_eq!(restored.effective_auto_handoff_tokens(), 180_000);
    }

    #[test]
    fn skill_profiles_keep_codebase_indexer() {
        let desc = "Maintains .codebase-indexer/docs/ index files for repositories.";
        for profile in SkillProfile::ALL {
            assert!(
                profile.matches("codebase-indexer", desc),
                "{profile:?} should keep codebase-indexer"
            );
        }
        assert!(
            !SkillProfile::Minimal.matches("unrelated-skill", "codebase-indexer"),
            "Minimal should still gate by skill name"
        );
    }
}
