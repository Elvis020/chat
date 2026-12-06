//! Built-in P-Stack workflow phases: Plan, Patch, Prove, and Polish.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PStackPhase {
    Plan,
    Patch,
    Prove,
    Polish,
}

impl PStackPhase {
    pub const ALL: [PStackPhase; 4] = [
        Self::Plan,
        Self::Patch,
        Self::Prove,
        Self::Polish,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Plan => "P-Stack: Plan",
            Self::Patch => "P-Stack: Patch",
            Self::Prove => "P-Stack: Prove",
            Self::Polish => "P-Stack: Polish",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Plan => "Read-only exploration for a compact edit spec",
            Self::Patch => "Scoped implementation following the plan strictly",
            Self::Prove => "Run verification gate with compact failure-only output",
            Self::Polish => "Fresh-context read-only review against git diff",
        }
    }

    pub fn prompt(self, context_pack: Option<&str>) -> String {
        self.prompt_with_extra(context_pack, None)
    }

    /// Build a phase prompt with an optional project context pack and optional
    /// phase-specific extra context (ranked context for `Plan`, L2 diff summary
    /// for `Polish`).
    pub fn prompt_with_extra(
        self,
        context_pack: Option<&str>,
        extra_context: Option<&str>,
    ) -> String {
        let body = self.body();
        let pack = context_pack.map(str::trim).filter(|s| !s.is_empty());
        let extra = extra_context.map(str::trim).filter(|s| !s.is_empty());

        let mut sections = Vec::new();
        if let Some(pack) = pack {
            sections.push(format!("Project context:\n{pack}"));
        }
        if let Some(extra) = extra {
            let label = match self {
                Self::Plan => "Ranked codebase context",
                Self::Polish => "Diff summary",
                Self::Patch | Self::Prove => "Additional context",
            };
            sections.push(format!("{label}:\n{extra}"));
        }
        sections.push(body.to_string());
        sections.join("\n\n")
    }

    /// Build a phase prompt for `root`, automatically attaching ranked context
    /// for `Plan` (when `task_hint` is non-empty) or an L2 git diff summary for
    /// `Polish`.
    pub fn prompt_for_project(
        self,
        root: Option<&std::path::Path>,
        context_pack: Option<&str>,
        task_hint: Option<&str>,
    ) -> String {
        let extra = match (self, root) {
            (Self::Plan, Some(root)) => task_hint
                .map(str::trim)
                .filter(|q| !q.is_empty())
                .map(|q| crate::codebase_index::pack_context(root, q, 1200, 8))
                .filter(|s| !s.is_empty()),
            (Self::Polish, Some(root)) => {
                crate::codebase_index::summarize_git_diff(root, 2000)
            }
            _ => None,
        };
        self.prompt_with_extra(context_pack, extra.as_deref())
    }

    fn body(self) -> &'static str {
        match self {
            Self::Plan => concat!(
                "Run a read-only exploration for this task. Do not edit files yet.\n",
                "Output a compact spec with:\n",
                "1. Target files with line ranges\n",
                "2. Exact edits to apply\n",
                "3. Acceptance criteria\n",
                "4. The single verification command",
            ),
            Self::Patch => concat!(
                "Implement the approved plan strictly within scope.\n",
                "- Follow the plan strictly and edit only the target files\n",
                "- Avoid extra repository exploration\n",
                "- Keep edits minimal",
            ),
            Self::Prove => concat!(
                "Run the exact build/test/lint verification command as a gate.\n",
                "- Use compact failure-only output (`ztk run` or quiet flags)\n",
                "- Report pass/fail counts and only failing assertions",
            ),
            Self::Polish => concat!(
                "Perform a fresh-context read-only review against `git diff`.\n",
                "- Do not edit any files\n",
                "- Flag bugs, regressions, or token/perf issues concisely",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PStackPhase;
    use std::collections::HashSet;

    #[test]
    fn all_phases_have_expected_titles_and_non_empty_subtitles() {
        assert_eq!(
            PStackPhase::ALL,
            [
                PStackPhase::Plan,
                PStackPhase::Patch,
                PStackPhase::Prove,
                PStackPhase::Polish,
            ]
        );
        let expected_titles = [
            "P-Stack: Plan",
            "P-Stack: Patch",
            "P-Stack: Prove",
            "P-Stack: Polish",
        ];
        let mut subtitles = HashSet::new();
        for (phase, expected_title) in PStackPhase::ALL.into_iter().zip(expected_titles) {
            assert_eq!(phase.title(), expected_title);
            let sub = phase.subtitle();
            assert!(!sub.trim().is_empty(), "subtitle missing for {phase:?}");
            assert!(subtitles.insert(sub), "duplicate subtitle for {phase:?}");
        }
    }

    #[test]
    fn phase_prompts_cover_their_gates() {
        let plan = PStackPhase::Plan.prompt(None);
        assert!(plan.contains("read-only"));
        assert!(plan.contains("line ranges"));
        assert!(plan.contains("Acceptance criteria"));
        assert!(plan.contains("single verification command"));
        assert!(plan.contains("Do not edit files yet"));

        let patch = PStackPhase::Patch.prompt(None);
        assert!(patch.contains("Follow the plan strictly"));
        assert!(patch.contains("target files"));
        assert!(patch.contains("Avoid extra repository exploration"));
        assert!(patch.contains("Keep edits minimal"));

        let prove = PStackPhase::Prove.prompt(None);
        assert!(prove.contains("verification command"));
        assert!(prove.contains("ztk run"));
        assert!(prove.contains("pass/fail counts"));
        assert!(prove.contains("failing assertions"));

        let polish = PStackPhase::Polish.prompt(None);
        assert!(polish.contains("read-only review"));
        assert!(polish.contains("git diff"));
        assert!(polish.contains("Do not edit any files"));
        assert!(polish.contains("token/perf issues"));
    }

    #[test]
    fn context_pack_is_prepended_only_when_non_empty() {
        for phase in PStackPhase::ALL {
            let base = phase.prompt(None);
            assert!(!base.starts_with("Project context:"));
            assert_eq!(phase.prompt(Some("")), base);
            assert_eq!(phase.prompt(Some("   \n\t  ")), base);

            let with_context = phase.prompt(Some("  repo: chat\ncmd: cargo test  "));
            assert_eq!(
                with_context,
                format!("Project context:\nrepo: chat\ncmd: cargo test\n\n{base}")
            );
        }
    }

    #[test]
    fn prompt_with_extra_labels_plan_and_polish_context() {
        let plan = PStackPhase::Plan.prompt_with_extra(
            Some("Project: chat"),
            Some("--- [L0] src/pstack.rs ---"),
        );
        assert!(plan.contains("Project context:\nProject: chat"));
        assert!(plan.contains("Ranked codebase context:\n--- [L0] src/pstack.rs ---"));
        assert!(plan.contains("Run a read-only exploration"));

        let polish = PStackPhase::Polish.prompt_with_extra(None, Some("file: src/pstack.rs\n  @@ +10..20"));
        assert!(!polish.contains("Project context:"));
        assert!(polish.contains("Diff summary:\nfile: src/pstack.rs"));
        assert!(polish.contains("fresh-context read-only review"));

        assert_eq!(
            PStackPhase::Patch.prompt_with_extra(Some("Project: chat"), Some("   ")),
            PStackPhase::Patch.prompt(Some("Project: chat"))
        );
    }
}
