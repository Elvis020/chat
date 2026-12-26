# Implementation

## Entry Points
- `src/main.rs:main` — Initializes GPUI `Application`, theme, terminal keys, global keybindings (`key_bindings()`), app menus, and opens the main `Workspace` window; branches early to `worktree_tool::serve` (`--worktree-tool`) or `mcp_proxy::serve` (`--mcp-proxy`).
- `helpers/voice/main.swift` (`chat-voice`) — Bundled macOS Swift CLI helper for Apple `SpeechAnalyzer` transcription and `--pcm` 16 kHz mono f32 PCM capture.
- `mobile/Chat/ChatApp.swift:ChatApp` — SwiftUI `@main` entry point for the iOS companion (`RootView`, pairing URL handling, foreground resume).
- `mobile/bridge/src/lib.rs` — Exports the `chat_bridge_*` C ABI (`staticlib`/`rlib`) wrapping `iroh` connections and resumable media fetches.

## Per-Module Breakdown

### Agent Bridge (`src/agent.rs`, `src/agent/antigravity_usage.rs`)
- **Entry point:** `src/agent.rs`
- **Key types/functions:** `AgentSpec` (defaults: Claude Code via `npx @agentclientprotocol/claude-agent-acp`, Codex via `npx @agentclientprotocol/codex-acp`, Antigravity via `agy acp`), `Command`, `Event`, `AuthStatus`, `antigravity_usage` quota reader.
- **Initialization:** Spawns one ACP subprocess per active thread over stdio; injects `revisit-ui` MCP server and guidance (`codebase_index::SESSION_GUIDANCE`, `ztk` guidance) when enabled.
- **Non-obvious logic:** Protocol types stop at `src/agent.rs`; the rest of the app consumes plain `Command`/`Event` enums. Supports session resume and agent handoff with brief generation.

### Domain Model, Persistence & Theming (`src/model.rs`, `src/store.rs`, `src/store/migrations.rs`, `src/theme.rs`, `src/settings.rs`, `migrations/`)
- **Entry point:** `src/model.rs`, `src/store.rs`, `src/theme.rs`
- **Key types/functions:** `Project` (with `PROJECT_EMOJIS` / `default_project_emoji`), `Thread` (`pinned_at`, `archived_at`, `work_mode`, `turn_checkpoints`, `turn_diffs`, `pending_fork_context`), `ThreadState`, `Block`, `TurnRecord`, `tally()`, `tally_tool_key()`, `Store`, `effectiveness_summary_from_db()`, `migrations::run()`, `AppearanceMode` (`System`/`Light`/`Dark`), `ThemePreset`, `LightThemePreset`, `ThemeConfig`, `set_theme()`.
- **Initialization:** `build.rs` embeds `migrations/*.sql` (11 files, including `20261212002946_opencode_turns_and_mode.sql` and `20261215095600_archive_threads.sql`) into `OUT_DIR/migrations.rs` and stamps `CHAT_BUILD_COMMIT`. `Store` opens two SQLite connections (main-thread reader + `Arc<Mutex<Connection>>` writer) with WAL mode and `PRAGMA foreign_keys = ON`.
- **Non-obvious logic:** Only thread metadata loads at startup; thread `blocks` load lazily when opened and drop after inactivity. Block saves diff against prior hashes and update `block_text` (FTS5 trigram) by `(thread << 24) | seq`. Refuses to touch databases with migrations newer than the current binary. `settings.rs` persists token-efficiency toggles, per-project MCP gating, and explicit opt-in for auto-handoff (disabled by default).

### Workspace UI (`src/workspace.rs`, `src/workspace/*`)
- **Entry point:** `src/workspace.rs` (`Workspace::new`)
- **Key modules (62 submodules):** `chat.rs` & `composer_view.rs` & `transcript.rs` & `activity_cards.rs` & `ask.rs` (transcript, inline delegation/permission/question cards, queue tray, image attachments, handoff dividers), `sidebar.rs` & `chrome.rs` & `title_tabs.rs` (unified sidebar with All/Archived/Recent views, pinned threads, project icons/emojis, collapsed icon rail, title/tab/status bars), `side.rs` & `monitor_view.rs` (Monitor, Context, Changes, Files, Budget, Skills, Companions), `board.rs` (per-project Kanban board), `dev_servers.rs` (managed/external dev servers), `voice.rs` & `voice_view.rs` (live dictation dock), `next_steps.rs` (post-turn suggestion pills), `panes.rs` & `lsp.rs` & `servers.rs` (diff/file viewer, LSP hover/jump/diagnostics), `md.rs` & `mermaid.rs` & `syntax.rs` (Markdown + offline `resvg` Mermaid diagrams), `git_panel.rs` & `history.rs` (branch switcher, push bar, commit graph), `terminal.rs`, `effort.rs`, `points.rs` & `composer_keys.rs` & `commands.rs` (slash commands, list continuation), `launcher.rs` & `quick_composer.rs`, `prototype.rs`, `notifications.rs`, `self_update.rs`, `about.rs`, `dashboard.rs`, `preferences.rs` (appearance/theme presets, Build Cache cleaner rows, token-efficiency toggles), `remote.rs`, `missions.rs`, visual/motion effects (`composer_motion.rs`, `context_meter.rs`, `ink_field.rs`, `live_activity.rs`, `particle_text.rs`, `reveal.rs`, `send_morph.rs`, `tab_motion.rs`, `confetti.rs`, `snow.rs`, `stars.rs`, `retro_mac.rs`).
- **Initialization:** `Workspace::new` restores settings/DB, wires `Store`, `git_watch`, `DevServerManager`, `MonitorSampler`, `BoardStore`, `remote::Server`, and key actions (`cmd-1`..`cmd-7` for side panels, `ctrl-space` for dictation).
- **Non-obvious logic:** `src/workspace/e2e/` (11 submodules, including `opencode.rs` and `voice.rs`) houses GPUI `TestAppContext`/`VisualTestContext` integration suites driving the real `Workspace`.

### Git, Watcher, and Commit Graph (`src/git.rs`, `src/git/history.rs`, `src/git_watch.rs`, `src/graph.rs`)
- **Entry point:** `src/git.rs`
- **Key types/functions:** `Entry`, `history` commit loader/search/diff reader, `git_watch` (`notify` + `ignore::Gitignore`), `graph` (Gitflow lane layout).
- **Non-obvious logic:** Git status parses NUL-delimited output; failing push output is bounded to `PUSH_OUTPUT_TAIL` (64 KiB); `graph.rs` computes per-row lane segments so commit lists virtualize cleanly.

### LSP & Worktree Tooling (`src/lsp/*`, `src/worktree_tool.rs`)
- **Entry point:** `src/lsp/mod.rs`, `src/worktree_tool.rs`
- **Key types/functions:** `lsp::Client`, `lsp::Server`, `lsp::registry::ServerSpec`, `worktree_tool::serve` (`set_worktree`, `set_title`, `prototype_create`, `prototype_open`, `query_codebase`, `query_index_sql`, `get_machine_ir`, `slice_bytes`, `ast_slice`, `review_context`, `read_spill`, plus `companion_repo_overview`, `query_companion_repo`, `delegate_companion_edit` when companion repos are attached).
- **Non-obvious logic:** `lsp` is strictly read-only (only reads on-disk files). `worktree_tool` validates paths, handles local index/slice/spill queries directly against `.codebase-indexer/index.db`, and forwards workspace mutations over a Unix socket to `Workspace`.

### Native Indexer, Companion Broker, Context Pack, P-Stack & Integrations (`src/codebase_index.rs`, `src/companion.rs`, `src/context_pack.rs`, `src/pstack.rs`, `src/revisit.rs`, `src/ztk.rs`, `src/canvas.rs`)
- **Entry point:** Respective module roots.
- **Key types/functions:** `codebase_index::SESSION_GUIDANCE`, `frozen_session_guidance_for_project`, `volatile_session_suffix_for_project`, `sync_index_db`, `export_machine_ir` / `export_machine_ir_filtered`, `slice_by_bytes`, `extract_symbol_slice`, `prune_code_for_query`, `distill_log_output`, `query_index_sql`, `build_review_context`, `record_telemetry_access` / `read_telemetry_boosts`, `append_dead_end_note`, `warm_l0_index`, `companion::warm_companion_sync`, `companion::handle_tool_call`, `companion::run_headless_doc_index`, `context_pack::cached_context_pack`, `PStackPhase` / `RunPhase` / `PStackRun`, `RevisitStatus`, `ZtkStatus`, `Canvas`.
- **Non-obvious logic:** `codebase_index.rs` maintains a per-repo SQLite `index.db` (FTS5 + BM25 + PageRank + `access_log` telemetry using pooled `OnceLock<Mutex<HashMap<PathBuf, Connection>>>` connections) and supports batched `ast_slice` / `slice_bytes` calls and `#IR1` compact IR export.

### Token-Efficiency & Multi-Agent Pipeline (`src/mcp_proxy.rs`, `src/spill_firewall.rs`, `src/context_gc.rs`, `src/shadow_verifier.rs`, `src/pipeline.rs`)
- **Entry point:** `src/mcp_proxy.rs` (`--mcp-proxy`), `src/spill_firewall.rs`, `src/context_gc.rs`, `src/shadow_verifier.rs`, `src/pipeline.rs`
- **Key types/functions:** `mcp_proxy::serve` (`discover_tools`, `call_tool`), `spill_firewall::spill_if_large` (`SPILL_THRESHOLD_BYTES = 8_192`), `spill_firewall::query_spill`, `context_gc::analyze_dead_context`, `context_gc::build_clean_handoff_brief`, `shadow_verifier::detect_fast_check_command` / `verify_project_sync`, `pipeline::build_scout_prompt` / `build_surgeon_prompt` / `build_review_prompt` / `ReviewAxis` / `build_parallel_review_axis_prompt` / `build_parallel_review_synthesis_prompt` / `create_race_worktrees` / `score_race_candidate` / `pick_race_winner`.
- **Non-obvious logic:** `shadow_verifier.rs` distills noisy compiler/check output via `codebase_index::distill_log_output` into <=200-token repair prompts; `pipeline.rs` supports Scout-to-Surgeon, multi-axis parallel code review, and isolated Git worktree A/B races.

### Voice Dictation (`src/voice.rs`, `src/voice/dictation.rs`, `src/voice/handy.rs`, `helpers/voice/main.swift`)
- **Entry point:** `src/voice.rs` (`VoiceSession`), `src/voice/handy.rs` (`start_session`), `helpers/voice/main.swift`
- **Key types/functions:** `VoiceEvent`, `VoiceError`, `Probe`, `Dictation` / `DictationView`, `HandyModel`, `discover_models`, `HandySessionHandle`.
- **Non-obvious logic:** Supports Apple on-device `SpeechAnalyzer` (`chat-voice`, macOS 26) and Handy local Metal STT (`handy --transcribe-worker`) fed 16 kHz mono f32 PCM binary frames from `chat-voice --pcm`, including two-stage Parakeet preview + Qwen3-ASR refine and filler-word stripping.

### Dev Servers, Kanban Board, Telemetry Monitor & Utilities (`src/dev_server.rs`, `src/board.rs`, `src/monitor.rs`, `src/trace_learning.rs`, `src/build_cache.rs`, `src/project_icon.rs`, `src/accessibility.rs`, `src/sys_limits.rs`)
- **Entry point:** Respective module roots.
- **Key types/functions:** `DevServerManager` (`probe_listening_ports`, `terminate_pid_group`), `BoardStore` / `ProjectBoard` / `BoardTask`, `MonitorSampler` / `MonitorSnapshot` (60-sample sparkline ring via macOS `libproc`/Mach `host_statistics64`/`sysctl`/`statvfs`), `trace_learning::record_turn` / `evaluate_heavy_turn`, `build_cache::measure` / `clear` (`BuildProfile`), `project_icon::suggest`, `accessibility::is_trusted` / `request_access`, `sys_limits::raise_open_files` (`OPEN_MAX = 10240`).

### Remote Companion (`src/remote.rs`, `mobile/bridge/src/lib.rs`, `mobile/Chat/*`)
- **Entry point:** `src/remote.rs`, `mobile/Chat/ChatApp.swift`
- **Key types/functions:** `remote::ALPN` (`b"chat/remote/1"`), `remote::Saved`, `remote::Device`, `chat_bridge_connect`, `chat_bridge_fetch`, Swift `Store`, `Bridge`, `ThreadView`, `ProjectsView`.
- **Non-obvious logic:** Mac secret key is stored in macOS Login Keychain ("Chat Remote Access") unless `CHAT_CONFIG_DIR` is set or Keychain is unavailable, in which case it falls back to `remote.json`.

## Configuration
| Variable / Property | Default | Purpose |
|---|---|---|
| `CHAT_CONFIG_DIR` | macOS App Support / `$XDG_CONFIG_HOME/chat` | Overrides settings, SQLite DB, and `remote.json` directory |
| `CHAT_THEME` | System appearance | Overrides dark/light appearance (`src/theme.rs`) |
| `CHAT_REDUCE_MOTION` | Unset (`0` = off) | Disables UI animations (`src/motion.rs`) |
| `CHAT_ACP_LOG` | Unset | Enables ACP protocol logging (`src/agent.rs`) |
| `CHAT_LSP_LOG` | Unset | Enables LSP client logging (`src/lsp/client.rs`) |
| `CHAT_INSTALL_DIR` | Default app bundle location | Overrides self-update install target (`src/workspace/self_update.rs`) |
| `CHAT_BUILD_MODE` | `local` | Selects Cargo profile (`debug`, `local`, `release`) in `scripts/build-app.sh` |
| `CHAT_BUILD_COMMIT` | Compile-time git short SHA (`build.rs`) | Displayed in About panel and self-update version checks |
| `CODEBASE_INDEXER_HOME` | `~/.codebase-indexer` | Overrides external codebase-indexer docs/index storage (`src/codebase_index.rs`) |
| `CHAT_MCP_PROXY_SERVERS` | Unset | JSON config for downstream stdio servers wrapped by `chat --mcp-proxy` (`src/mcp_proxy.rs`) |
| `CHAT_SPILL_FIREWALL` | Enabled in proxy | Controls output spill firewall inside `--mcp-proxy` (`src/mcp_proxy.rs`) |
| `CHAT_HANDY_BIN` | `/Applications/Handy.app/Contents/MacOS/handy` | Overrides Handy local STT binary path (`src/voice/handy.rs`) |
| `REVISIT_UI_MCP_PATH` | `~/Documents/personal/ideas/x-bookmark-idea/ui_mcp.py` | Overrides `revisit-ui` MCP script path (`src/revisit.rs`) |
| `CODEX_HOME` / `CODEX_CONFIG` | `~/.codex` | Inherited/resolved for Codex ACP adapter (`src/agent.rs`) |
| `CLAUDE_CODE_ENABLE_TODO_TOOLS` | Unset | Set/checked when launching Claude ACP adapter (`src/agent.rs`) |
| `CHAT_SIGN_IDENTITY` | `.signing-identity` | Overrides macOS code-signing identity in `scripts/install-app.sh` |
| `CHAT_PAIR_URL`, `CHAT_SWITCH_TO`, `CHAT_RESET_MACS`, `CHAT_OPEN_PROJECT`, `CHAT_OPEN_THREAD`, `CHAT_OPEN_PANEL`, `CHAT_PANEL_TAB` | Unset | Debug-only launch flags for `mobile/Chat/` (`mobile/README.md`) |

## Test Coverage
> Claude-inferred — not a coverage report. Based on `#[cfg(test)]` / `#[test]` scan and `src/workspace/e2e/` inspection.

| Module / Function | Test File |
|---|---|
| `src/agent.rs` (38), `src/agent/antigravity_usage.rs` (7) | Inline `#[cfg(test)]` |
| `src/model.rs` (53), `src/store.rs` (13), `src/store/migrations.rs` (4) | Inline `#[cfg(test)]` |
| `src/git.rs` (27), `src/git/history.rs` (2), `src/git_watch.rs` (2), `src/graph.rs` (4) | Inline `#[cfg(test)]` |
| `src/workspace.rs` (11) + `src/workspace/*` (`chat.rs` 22, `md.rs` 21, `points.rs` 19, `reveal.rs` 10, `sidebar.rs` 9, `syntax.rs` 9, `live_activity.rs` 8, `mentions.rs` 8, `panes.rs` 8, `mermaid.rs` 6, `next_steps.rs` 5, plus 110+ tests across submodules) | Inline `#[cfg(test)]` |
| End-to-end Workspace (LSP, handoff, branches, graph, queue tray, prototypes, remote, opencode, voice, borrowed launcher) | `src/workspace/e2e.rs` (48) + `src/workspace/e2e/*.rs` (11 submodules, incl. `voice.rs` 25, `opencode.rs` 7) |
| `src/lsp/*` (23 across 6 files) | Inline `#[cfg(test)]` (includes `clangd` / `rust-analyzer` round trips) |
| `src/codebase_index.rs` (31), `src/context_pack.rs` (12), `src/canvas.rs` (11), `src/pstack.rs` (11), `src/companion.rs` (9) | Inline `#[cfg(test)]` |
| `src/voice.rs` (10), `src/voice/dictation.rs` (16), `src/voice/handy.rs` (4) | Inline `#[cfg(test)]` |
| `src/dev_server.rs` (10), `src/spill_firewall.rs` (5), `src/mcp_proxy.rs` (4), `src/shadow_verifier.rs` (4), `src/context_gc.rs` (3), `src/pipeline.rs` (3), `src/board.rs` (3), `src/monitor.rs` (2), `src/trace_learning.rs` (2), `src/build_cache.rs` (2), `src/project_icon.rs` (5), `src/sys_limits.rs` (1) | Inline `#[cfg(test)]` |
| `src/remote.rs` (8), `mobile/bridge/src/lib.rs` (3) | Inline `#[cfg(test)]` |
| `src/settings.rs` (20), `src/worktree_tool.rs` (13), `src/motion.rs` (7), `src/editors.rs` (6), `src/missions.rs` (6), `src/stats.rs` (6), `src/ztk.rs` (4), `src/notify.rs` (2), `src/pasteboard.rs` (2), `src/revisit.rs` (2), `src/icons.rs` (1), `src/theme.rs` (1) | Inline `#[cfg(test)]` |
| `src/accessibility.rs`, `src/menu.rs`, `helpers/voice/main.swift`, `mobile/Chat/*.swift` | — no test found |
