//! Explicit local builds for a trusted Chat checkout.
use super::*;
use gpui_component::IconName;
use std::process::{Command, Output, Stdio};

const REPOS: &[&str] = &["blackmann/chat", "Elvis020/chat"];

/// What the status-bar update control can safely offer next.
#[derive(Default)]
pub(super) enum UpdateStatus {
    #[default]
    Idle,
    Building,
    Installed,
    Deferred,
    Failed,
}

trait CommandRunner {
    fn output(&self, program: &Path, args: &[&str], cwd: Option<&Path>) -> std::io::Result<Output>;
}

struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn output(&self, program: &Path, args: &[&str], cwd: Option<&Path>) -> std::io::Result<Output> {
        let mut command = Command::new(program);
        command.args(args).stdin(Stdio::null());
        if let Some(path) = crate::agent::shell_path() {
            command.env("PATH", path);
        }
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        command.output()
    }
}

fn recognized_origin(origin: &str) -> bool {
    let origin = origin.trim().trim_end_matches('/').trim_end_matches(".git");
    REPOS.iter().any(|repo| {
        [
            format!("https://github.com/{repo}"),
            format!("git@github.com:{repo}"),
            format!("ssh://git@github.com/{repo}"),
        ]
        .iter()
        .any(|allowed| origin == allowed)
    })
}

fn is_own_repo_with(folder: &Path, runner: &impl CommandRunner) -> bool {
    if !folder.join(".git").exists() || !folder.join("scripts/install-app.sh").is_file() {
        return false;
    }

    let folder_text = folder.to_string_lossy();
    let output = runner.output(
        Path::new("git"),
        &["-C", &folder_text, "remote", "get-url", "origin"],
        None,
    );
    output.is_ok_and(|out| {
        out.status.success() && recognized_origin(&String::from_utf8_lossy(&out.stdout))
    })
}

fn is_own_repo(folder: &Path) -> bool {
    is_own_repo_with(folder, &SystemRunner)
}

fn installed_app() -> PathBuf {
    std::env::var_os("CHAT_INSTALL_DIR")
        .map_or_else(|| PathBuf::from("/Applications"), PathBuf::from)
        .join("Chat.app")
}

fn tail(text: &str, lines: usize) -> String {
    let all: Vec<_> = text.trim_end().lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

fn build_and_install(repo: &Path, runner: &impl CommandRunner) -> Result<(), String> {
    let output = runner
        .output(&repo.join("scripts/install-app.sh"), &[], Some(repo))
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    Err(tail(
        &format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        6,
    ))
}

impl Workspace {
    pub(super) fn find_own_repo(&mut self, cx: &mut Context<Self>) {
        let folders: Vec<PathBuf> = self
            .projects
            .iter()
            .enumerate()
            .filter(|(i, _)| self.project_visible(*i))
            .filter_map(|(_, p)| p.path.clone())
            .collect();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { folders.into_iter().find(|folder| is_own_repo(folder)) })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                workspace.own_repo = found;
                cx.notify();
            });
        })
        .detach();
    }

    fn restart_blocked(&self, cx: &App) -> bool {
        self.projects
            .iter()
            .flat_map(|p| &p.threads)
            .any(|t| t.is_active() || !t.queued.is_empty())
            || !self.composer.read(cx).value().trim().is_empty()
            || self
                .drafts
                .values()
                .any(|draft| !draft.composer.read(cx).value().trim().is_empty())
    }

    pub(super) fn install_update(&mut self, cx: &mut Context<Self>) {
        let Some(repo) = self.own_repo.clone() else {
            return;
        };
        if matches!(self.update_status, UpdateStatus::Building) {
            return;
        }
        self.update_status = UpdateStatus::Building;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if !is_own_repo(&repo) {
                        return Err("Chat checkout is no longer a trusted origin".into());
                    }
                    build_and_install(&repo, &SystemRunner)
                })
                .await;
            let _ = this.update(cx, |workspace, cx| {
                workspace.update_status = match outcome {
                    Ok(()) if workspace.restart_blocked(cx) => UpdateStatus::Deferred,
                    Ok(()) => {
                        workspace.restart_installed_update(cx);
                        UpdateStatus::Installed
                    }
                    Err(error) => {
                        eprintln!("chat: install failed: {error}");
                        UpdateStatus::Failed
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn restart_installed_update(&mut self, cx: &mut Context<Self>) {
        if self.restart_blocked(cx) {
            self.update_status = UpdateStatus::Deferred;
            cx.notify();
            return;
        }
        let script = "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; open \"$2\"";
        match Command::new("sh")
            .args(["-c", script, "sh", &std::process::id().to_string()])
            .arg(installed_app())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => cx.quit(),
            Err(error) => {
                eprintln!("chat: installed but could not restart: {error}");
                self.update_status = UpdateStatus::Installed;
                cx.notify();
            }
        }
    }

    pub(super) fn install_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.own_repo.as_ref()?;
        let (tip, action) = match self.update_status {
            UpdateStatus::Building => ("Building and installing Chat…", None),
            UpdateStatus::Installed | UpdateStatus::Deferred => {
                ("Restart Chat to use the installed build", Some(true))
            }
            UpdateStatus::Failed => ("Build and install failed — retry", Some(false)),
            UpdateStatus::Idle => ("Build, install and restart Chat", Some(false)),
        };
        let button =
            super::ui::icon_button(palette(cx), "install-update", IconName::ArrowDown, tip)
                .debug_selector(|| "install-update".into());
        Some(match action {
            Some(true) => button
                .on_click(cx.listener(|s, _, _, cx| s.restart_installed_update(cx)))
                .into_any_element(),
            Some(false) => button
                .on_click(cx.listener(|s, _, _, cx| s.install_update(cx)))
                .into_any_element(),
            None => button.opacity(0.5).into_any_element(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{CommandRunner, build_and_install, is_own_repo_with, recognized_origin};
    use std::{os::unix::process::ExitStatusExt, path::Path, process::Output};
    struct FakeRunner(Output);
    impl CommandRunner for FakeRunner {
        fn output(&self, _: &Path, _: &[&str], _: Option<&Path>) -> std::io::Result<Output> {
            Ok(Output {
                status: self.0.status,
                stdout: self.0.stdout.clone(),
                stderr: self.0.stderr.clone(),
            })
        }
    }
    #[test]
    fn matches_only_the_trusted_origins() {
        assert!(recognized_origin("git@github.com:Elvis020/chat.git"));
        assert!(recognized_origin("https://github.com/blackmann/chat/"));
        assert!(!recognized_origin("https://github.com/example/chat"));
        assert!(!recognized_origin(
            "https://attacker.invalid/github.com/Elvis020/chat"
        ));
    }
    #[test]
    fn fake_runner_returns_failure_tail() {
        let runner = FakeRunner(Output {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: b"one\ntwo\nthree\nfour\nfive\nsix\nseven\n".to_vec(),
            stderr: b"broken\n".to_vec(),
        });
        assert_eq!(
            build_and_install(Path::new("/fixture"), &runner),
            Err("three\nfour\nfive\nsix\nseven\nbroken".into())
        );
    }

    #[test]
    fn fake_runner_accepts_only_a_matching_origin() {
        let base = std::env::temp_dir().join(format!("chat-own-repo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("scripts")).unwrap();
        std::fs::create_dir(base.join(".git")).unwrap();
        std::fs::write(base.join("scripts/install-app.sh"), "#!/bin/sh\n").unwrap();
        let runner = FakeRunner(Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: b"git@github.com:Elvis020/chat.git\n".to_vec(),
            stderr: Vec::new(),
        });
        assert!(is_own_repo_with(&base, &runner));
        let _ = std::fs::remove_dir_all(base);
    }
}
