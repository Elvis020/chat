//! Evidence-only accounting for the optional Skills input comparison.
//!
//! Catalog estimates are useful for explaining what is present, but are never
//! presented as a saving. A comparison is valid only when both fresh probes
//! complete without using a tool or asking the user, and both report turn use.

use super::Workspace;
use crate::agent::{self, AgentSpec, Command, Event, Role, Stop, TurnUsage};
use futures::{
    StreamExt,
    channel::mpsc::{UnboundedReceiver, UnboundedSender},
};
use gpui::Context;
use std::{path::PathBuf, time::Duration};

/// All inputs that can change a comparison prompt's effective Codex request.
/// The display only exposes state produced with the current key.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct MeasurementKey {
    pub(super) project_root: PathBuf,
    pub(super) agent: AgentSpec,
    pub(super) picks: Vec<(String, String)>,
    pub(super) folders: Vec<PathBuf>,
    pub(super) ztk: bool,
    pub(super) exclusions: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProbeSelection {
    model: String,
    effort: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProbeReport {
    usage: ProbeUsage,
    selection: ProbeSelection,
    reported_models: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ProbeFailure {
    ToolAction,
    Permission,
    Question,
    Cancelled,
    Refused,
    Limit,
    Connection(String),
    SettingsMismatch,
    MissingUsage,
    Timeout,
}

impl ProbeFailure {
    pub(super) fn message(&self) -> String {
        match self {
            Self::ToolAction => "Probe stopped: the agent attempted a tool action.".into(),
            Self::Permission => "Probe stopped: the agent requested permission.".into(),
            Self::Question => "Probe stopped: the agent asked a question.".into(),
            Self::Cancelled => "Probe stopped: the agent cancelled the turn.".into(),
            Self::Refused => "Probe stopped: the agent refused the turn.".into(),
            Self::Limit => "Probe stopped: the agent hit a limit.".into(),
            Self::Connection(error) => format!("Probe failed: {error}"),
            Self::SettingsMismatch => {
                "Probe stopped: Codex did not confirm the selected model and effort.".into()
            }
            Self::MissingUsage => "Probe completed without reported token usage.".into(),
            Self::Timeout => "Probe timed out before a completed turn.".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProbeUsage {
    pub(super) input: u64,
}

impl ProbeUsage {
    pub(super) fn from_turn(usage: &TurnUsage) -> Self {
        Self {
            input: usage.tokens.input + usage.tokens.cache_read + usage.tokens.cache_write,
        }
    }
}

/// Stateful validator for a single deliberately tiny probe turn.
#[derive(Default)]
pub(super) struct ProbeGuard {
    usage: Option<ProbeUsage>,
    reported_models: Vec<String>,
    prompted: bool,
}

impl ProbeGuard {
    /// Returns `Ok(Some(..))` only for a valid, completed turn. Tool activity,
    /// permissions and questions make the pair invalid rather than answering
    /// them or producing a misleading measurement.
    pub(super) fn observe(&mut self, event: &Event) -> Result<Option<ProbeUsage>, ProbeFailure> {
        match event {
            Event::Ready { .. } => self.prompted = true,
            Event::Tool { .. } => return Err(ProbeFailure::ToolAction),
            Event::Permission { .. } => return Err(ProbeFailure::Permission),
            Event::Ask { .. } => return Err(ProbeFailure::Question),
            // A non-empty prompt without any reported prompt/cache input is
            // not a usable comparison point (some adapters report output only).
            Event::TurnUsage(usage) => {
                self.reported_models = usage
                    .models
                    .iter()
                    .map(|(model, _)| model.clone())
                    .collect();
                let usage = ProbeUsage::from_turn(usage);
                self.usage = (usage.input > 0).then_some(usage);
            }
            Event::TurnEnded(Ok(Stop::Finished)) => {
                return self.usage.ok_or(ProbeFailure::MissingUsage).map(Some);
            }
            Event::TurnEnded(Ok(Stop::Cancelled)) => return Err(ProbeFailure::Cancelled),
            Event::TurnEnded(Ok(Stop::Refused)) => return Err(ProbeFailure::Refused),
            Event::TurnEnded(Ok(Stop::Limit)) => return Err(ProbeFailure::Limit),
            Event::TurnEnded(Err(error)) | Event::Closed(Some(error)) => {
                return Err(ProbeFailure::Connection(format!("{error:?}")));
            }
            Event::Closed(None) if self.prompted => {
                return Err(ProbeFailure::Connection("connection closed".into()));
            }
            _ => {}
        }
        Ok(None)
    }
}

/// Drive one fresh ACP session's event stream. The caller owns the driver task
/// and timeout so dropping either promptly cancels the external process.
fn selection(settings: &[crate::agent::Setting]) -> Result<ProbeSelection, ProbeFailure> {
    let selected = |role| {
        settings
            .iter()
            .find(|setting| setting.role == role)
            .and_then(|setting| {
                setting
                    .choices
                    .iter()
                    .any(|choice| choice.id == setting.current)
                    .then(|| setting.current.clone())
            })
    };
    match (selected(Role::Model), selected(Role::Effort)) {
        (Some(model), Some(effort)) => Ok(ProbeSelection { model, effort }),
        _ => Err(ProbeFailure::SettingsMismatch),
    }
}

/// Return only requested values that differ, in the safe model-then-effort
/// order. Some adapters reset effort when a model changes, so each step must
/// settle before the next is sent.
fn changed_picks(
    settings: &[crate::agent::Setting],
    picks: &[(String, String)],
) -> Result<Vec<(String, String)>, ProbeFailure> {
    let mut changed = Vec::new();
    for (id, choice) in picks {
        let Some(setting) = settings.iter().find(|setting| setting.id == *id) else {
            return Err(ProbeFailure::SettingsMismatch);
        };
        if !setting
            .choices
            .iter()
            .any(|available| available.id == *choice)
        {
            return Err(ProbeFailure::SettingsMismatch);
        }
        if setting.current != *choice {
            let rank = match setting.role {
                Role::Model => 0,
                Role::Effort => 1,
                _ => return Err(ProbeFailure::SettingsMismatch),
            };
            changed.push((rank, id.clone(), choice.clone()));
        }
    }
    changed.sort_by_key(|(rank, _, _)| *rank);
    Ok(changed
        .into_iter()
        .map(|(_, id, choice)| (id, choice))
        .collect())
}

fn prompt(commands: &UnboundedSender<Command>) {
    let _ = commands.unbounded_send(Command::Prompt(
        "Reply with exactly one word. Do not use tools or ask questions.".into(),
    ));
}

async fn collect_probe(
    mut events: UnboundedReceiver<Event>,
    commands: UnboundedSender<Command>,
    picks: &[(String, String)],
) -> Result<ProbeReport, ProbeFailure> {
    let mut guard = ProbeGuard::default();
    let mut probe_selection = None;
    let mut active_pick = None;
    while let Some(event) = events.next().await {
        if let Event::Ready { settings, .. } = &event {
            let changed = changed_picks(settings, picks)?;
            if let Some(next) = changed.first().cloned() {
                active_pick = Some(next.clone());
                let _ = commands.unbounded_send(Command::Set {
                    setting: next.0,
                    choice: next.1,
                });
            } else {
                probe_selection = Some(selection(settings)?);
                prompt(&commands);
            }
        }
        if let Event::Settings(settings) = &event
            && let Some((id, choice)) = active_pick.as_ref()
            && settings
                .iter()
                .any(|setting| setting.id == *id && setting.current == *choice)
        {
            // Recompute from the agent-confirmed values: changing a model can
            // reset an effort that happened to match before the model change.
            let changed = changed_picks(settings, picks)?;
            if let Some(next) = changed.first().cloned() {
                active_pick = Some(next.clone());
                let _ = commands.unbounded_send(Command::Set {
                    setting: next.0,
                    choice: next.1,
                });
            } else {
                active_pick = None;
                probe_selection = Some(selection(settings)?);
                prompt(&commands);
            }
        }
        match guard.observe(&event) {
            Ok(Some(usage)) => {
                let Some(selection) = probe_selection else {
                    return Err(ProbeFailure::SettingsMismatch);
                };
                return Ok(ProbeReport {
                    usage,
                    selection,
                    reported_models: guard.reported_models.clone(),
                });
            }
            Ok(None) => {}
            Err(error) => {
                let _ = commands.unbounded_send(Command::Cancel);
                return Err(error);
            }
        }
    }
    Err(ProbeFailure::Connection("connection closed".into()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InputImpact {
    Lower(u64),
    Higher(u64),
    Equal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Comparison {
    pub(super) baseline: ProbeUsage,
    pub(super) changed: ProbeUsage,
    pub(super) impact: InputImpact,
}

pub(super) fn compare(baseline: ProbeUsage, changed: ProbeUsage) -> Comparison {
    let impact = match baseline.input.cmp(&changed.input) {
        std::cmp::Ordering::Greater => InputImpact::Lower(baseline.input - changed.input),
        std::cmp::Ordering::Less => InputImpact::Higher(changed.input - baseline.input),
        std::cmp::Ordering::Equal => InputImpact::Equal,
    };
    Comparison {
        baseline,
        changed,
        impact,
    }
}

fn compare_reports(
    baseline: ProbeReport,
    changed: ProbeReport,
) -> Result<Comparison, ProbeFailure> {
    if baseline.selection != changed.selection
        || baseline.reported_models != changed.reported_models
    {
        return Err(ProbeFailure::SettingsMismatch);
    }
    Ok(compare(baseline.usage, changed.usage))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum MeasurementState {
    #[default]
    Idle,
    Running {
        generation: u64,
    },
    Result(Comparison),
    Failed(ProbeFailure),
}

impl Workspace {
    pub(super) fn reset_skill_measurement(&mut self) {
        self.skill_measurement_task.take();
        self.skill_measurement_generation = self.skill_measurement_generation.wrapping_add(1);
        self.skill_measurement = MeasurementState::Idle;
        self.skill_measurement_key = None;
    }

    pub(super) fn measurement_key(&self) -> Option<MeasurementKey> {
        let project = self.current_project();
        let project_root = project.path.clone()?;
        let thread = self.current_thread()?;
        let agent = self.settings.agents.get(thread.agent)?.clone();
        if !agent.uses_codex_adapter() {
            return None;
        }

        // Do not guess a default while the displayed thread is still opening.
        // Once ACP has announced the controls, these are the actual defaults
        // or user choices we can replay and independently confirm in both probes.
        let mut picks: Vec<_> = thread
            .settings
            .iter()
            .filter(|setting| setting.role == Role::Model || setting.role == Role::Effort)
            .filter(|setting| {
                setting
                    .choices
                    .iter()
                    .any(|choice| choice.id == setting.current)
            })
            .map(|setting| (setting.id.clone(), setting.current.clone()))
            .collect();
        if picks.len() != 2 {
            return None;
        }
        picks.sort();

        Some(MeasurementKey {
            project_root,
            agent,
            picks,
            folders: project.folders.clone(),
            ztk: self.settings.ztk_compression,
            exclusions: self.disabled_project_skills().to_vec(),
        })
    }

    /// Compare two short Codex prompts. The app does not add their turns to a
    /// Chat transcript, while the provider may retain its own session history.
    /// Results publish only while their full effective input key holds.
    pub(super) fn measure_skill_input_impact(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.measurement_key() else {
            return;
        };
        if key.exclusions.is_empty() {
            self.skill_measurement = MeasurementState::Failed(ProbeFailure::MissingUsage);
            self.skill_measurement_key = Some(key);
            cx.notify();
            return;
        }
        if matches!(self.skill_measurement, MeasurementState::Running { .. })
            && self.skill_measurement_key.as_ref() == Some(&key)
        {
            return;
        }

        self.reset_skill_measurement();
        let generation = self.skill_measurement_generation;
        self.skill_measurement = MeasurementState::Running { generation };
        self.skill_measurement_key = Some(key.clone());
        let executor = cx.background_executor().clone();
        cx.notify();

        self.skill_measurement_task = Some(cx.spawn(async move |this, cx| {
            let run_pair = async {
                let probe = |disabled_skills: Vec<PathBuf>| {
                    let (commands, events, run) = agent::connect(
                        key.agent.clone(),
                        key.project_root.clone(),
                        key.folders.clone(),
                        None,
                        key.picks.clone(),
                        None,
                        agent::LaunchOptions {
                            ztk_compression: key.ztk,
                            disabled_skills,
                            measurement_read_only: true,
                            ..Default::default()
                        },
                    );
                    let driver = executor.spawn(run);
                    let picks = key.picks.clone();
                    async move {
                        let result = collect_probe(events, commands, &picks).await;
                        drop(driver);
                        result
                    }
                };
                let baseline = probe(Vec::new()).await?;
                let changed = probe(key.exclusions.clone()).await?;
                compare_reports(baseline, changed)
            };
            futures::pin_mut!(run_pair);
            let timeout = executor.timer(Duration::from_secs(45));
            futures::pin_mut!(timeout);
            let result = match futures::future::select(run_pair, timeout).await {
                futures::future::Either::Left((result, _)) => result,
                futures::future::Either::Right(_) => Err(ProbeFailure::Timeout),
            };
            let _ = this.update(cx, |workspace, cx| {
                let owns_running_state = matches!(workspace.skill_measurement, MeasurementState::Running { generation: active } if active == generation)
                    && workspace.skill_measurement_generation == generation
                    && workspace.skill_measurement_key.as_ref() == Some(&key);
                if !owns_running_state {
                    return;
                }
                if workspace.measurement_key().as_ref() != Some(&key) {
                    // The same run became incomparable (for example, the
                    // displayed thread finished opening and supplied picks).
                    // Clear only this generation so it cannot reappear if the
                    // old key later becomes current again.
                    workspace.skill_measurement_generation = workspace.skill_measurement_generation.wrapping_add(1);
                    workspace.skill_measurement = MeasurementState::Idle;
                    workspace.skill_measurement_key = None;
                    cx.notify();
                    return;
                }
                workspace.skill_measurement = match result {
                    Ok(comparison) => MeasurementState::Result(comparison),
                    Err(error) => MeasurementState::Failed(error),
                };
                cx.notify();
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{Choice, Event, Role, Setting, Stop, Tokens, TurnUsage};
    use futures::{channel::mpsc::unbounded, executor::block_on};

    fn confirmed_probe_settings() -> Vec<Setting> {
        [
            ("model", Role::Model, "large"),
            ("reasoning_effort", Role::Effort, "high"),
        ]
        .into_iter()
        .map(|(id, role, current)| Setting {
            id: id.into(),
            name: id.into(),
            role,
            current: current.into(),
            choices: vec![Choice {
                id: current.into(),
                name: current.into(),
                detail: None,
            }],
        })
        .collect()
    }

    #[test]
    fn comparison_counts_fresh_and_cached_input_only() {
        let before = ProbeUsage {
            input: 120 + 300 + 80,
        };
        let after = ProbeUsage {
            input: 100 + 200 + 50,
        };
        assert_eq!(compare(before, after).impact, InputImpact::Lower(150));
    }

    #[test]
    fn probe_requires_usage_and_rejects_actions() {
        let mut guard = ProbeGuard::default();
        assert_eq!(
            guard.observe(&Event::Ready {
                agent: "Codex".into(),
                session: "x".into(),
                history: crate::agent::History::New,
                settings: Vec::new(),
                supports_steering: false
            }),
            Ok(None)
        );
        assert_eq!(
            guard.observe(&Event::TurnUsage(TurnUsage {
                tokens: Tokens {
                    input: 10,
                    output: 1,
                    cache_read: 20,
                    cache_write: 30
                },
                models: Vec::new()
            })),
            Ok(None)
        );
        assert_eq!(
            guard.observe(&Event::TurnEnded(Ok(Stop::Finished))),
            Ok(Some(ProbeUsage { input: 60 }))
        );
        assert_eq!(
            ProbeGuard::default().observe(&Event::Tool {
                id: "x".into(),
                patch: Default::default()
            }),
            Err(ProbeFailure::ToolAction)
        );
    }

    #[test]
    fn comparison_withholds_numbers_when_fresh_selection_changes() {
        let report = |model: &str| ProbeReport {
            usage: ProbeUsage { input: 100 },
            selection: ProbeSelection {
                model: model.into(),
                effort: "high".into(),
            },
            reported_models: vec![model.into()],
        };
        assert_eq!(
            compare_reports(report("a"), report("b")),
            Err(ProbeFailure::SettingsMismatch)
        );
    }

    #[test]
    fn selection_rejects_missing_or_unknown_model_and_effort() {
        let setting = |role, current: &str| Setting {
            id: current.into(),
            name: current.into(),
            role,
            current: current.into(),
            choices: vec![Choice {
                id: "known".into(),
                name: "Known".into(),
                detail: None,
            }],
        };
        assert_eq!(
            selection(&[
                setting(Role::Model, "unknown"),
                setting(Role::Effort, "unknown")
            ]),
            Err(ProbeFailure::SettingsMismatch)
        );
    }

    #[test]
    fn confirmed_ready_picks_prompt_without_reapplying_settings() {
        let (events_tx, events) = unbounded();
        let (commands, mut commands_rx) = unbounded();
        events_tx
            .unbounded_send(Event::Ready {
                agent: "Codex".into(),
                session: "x".into(),
                history: crate::agent::History::New,
                settings: confirmed_probe_settings(),
                supports_steering: false,
            })
            .unwrap();
        events_tx
            .unbounded_send(Event::TurnUsage(TurnUsage {
                tokens: Tokens {
                    input: 10,
                    output: 1,
                    cache_read: 0,
                    cache_write: 0,
                },
                models: vec![("large".into(), Tokens::default())],
            }))
            .unwrap();
        events_tx
            .unbounded_send(Event::TurnEnded(Ok(Stop::Finished)))
            .unwrap();

        let report = block_on(collect_probe(
            events,
            commands,
            &[
                ("model".into(), "large".into()),
                ("reasoning_effort".into(), "high".into()),
            ],
        ))
        .unwrap();
        assert_eq!(report.selection.model, "large");
        assert_eq!(report.selection.effort, "high");
        match commands_rx.try_recv().unwrap() {
            Command::Prompt(_) => {}
            other => panic!("expected only a prompt, got {other:?}"),
        }
        assert!(commands_rx.try_recv().is_err());
    }
}
