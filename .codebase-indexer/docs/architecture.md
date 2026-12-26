# Architecture

## Project Type
Native macOS GPUI agent IDE (Rust, edition 2024, MSRV 1.88) with an iOS SwiftUI companion app (`mobile/Chat/`) backed by a Rust staticlib C-ABI bridge (`mobile/bridge/`, crate `chat-bridge`).

## Directory Map
```
chat/
  Cargo.toml              # Main macOS GPUI app crate (`chat`)
  build.rs                # Embeds `migrations/*.sql` into OUT_DIR/migrations.rs & stamps CHAT_BUILD_COMMIT
  migrations/             # 11 SQLite schema migrations (WAL + FTS5)
  helpers/voice/          # Bundled macOS Swift CLI (`chat-voice`, Apple SpeechAnalyzer + --pcm)
  scripts/                # build-app.sh, build-voice.sh, install-app.sh, mock-agent.py, mock-voice.py, new-migration.sh
  vendor/gpui/            # Vendored GPUI 0.2.2 patched via [patch.crates-io] for Metal backdrop blur
  assets/                 # AppIcon.icns, provider SVGs, screenshot
  src/
    main.rs               # GUI entry point + `--worktree-tool` & `--mcp-proxy` CLI dispatch
    agent.rs              # ACP (Agent Client Protocol) subprocess & session bridge
    agent/                # Provider usage helpers (antigravity_usage.rs)
    model.rs              # Core domain model: Project, Thread, Block, TurnRecord
    store.rs              # SQLite persistence + FTS5 trigram search + telemetry effectiveness queries
    store/                # Migration runner (migrations.rs)
    workspace.rs          # Top-level GPUI Workspace entity & actions
    workspace/            # 62 UI, motion, editor, terminal, git, voice, board, monitor, prototype, e2e submodules
    git.rs, git/          # Local git status/diff/branch/push + commit history
    git_watch.rs          # Filesystem watcher filtered by .gitignore
    graph.rs              # Gitflow-style commit graph lane layout
    lsp/                  # LSP client, registry, server status, UTF-16 positions
    remote.rs             # iroh P2P encrypted remote access transport
    canvas.rs, canvas/    # HTML/CSS prototyping canvas + viewer assets
    codebase_index.rs     # Native SQLite FTS5/BM25/PageRank index, #IR1 IR, byte/AST slicing, L2P pruning, telemetry
    companion.rs          # Companion repo broker, headless doc indexer, isolated worker edits
    context_pack.rs       # Cached ~800-token project context pack
    context_gc.rs         # Dead-context analyzer and clean-handoff brief builder
    shadow_verifier.rs    # Synchronous fast type/compile verifier with distilled repair prompts
    pipeline.rs           # Multi-agent orchestration (Scout-to-Surgeon, parallel review, A/B worktree race)
    mcp_proxy.rs          # Single-meta-tool stdio MCP proxy (`--mcp-proxy`: discover_tools + call_tool)
    spill_firewall.rs     # Disk-backed >8 KiB output spill firewall + `read_spill` handle queries
    voice.rs, voice/      # Local voice dictation (`chat-voice` SpeechAnalyzer + Handy Metal STT worker)
    dev_server.rs         # Auto-detected/custom dev-server process manager & TCP port probe
    board.rs              # Per-project Jira/Kanban board persistence (`boards.json`)
    monitor.rs            # Native macOS system & child-process subtree telemetry sampler
    trace_learning.rs     # SPANS turn analyzer, self-improvements ledger, heavy-turn auto-handoff
    build_cache.rs        # Cargo profile cache cleaner (`debug`/`local`/`release`)
    pstack.rs             # P-Stack workflow phases (Plan/Patch/Prove/Repair/Polish)
    revisit.rs, ztk.rs    # Local Revisit UI MCP & ztk CLI hook integrations
    worktree_tool.rs      # Stdio MCP server (`--worktree-tool`) over Unix socket
    accessibility.rs, project_icon.rs, sys_limits.rs, settings.rs, theme.rs, motion.rs, stats.rs, missions.rs, editors.rs, icons.rs, menu.rs, notify.rs, pasteboard.rs
  mobile/
    Chat/                 # SwiftUI iPhone companion app
    bridge/               # Standalone Rust crate (`chat-bridge`) for iroh C ABI
    Chat.xcodeproj/       # Xcode project
```

## Module Overview
| Module/Package | Purpose |
|---|---|
| `src/main.rs` | Boots GPUI `Application`, menus, keybindings, or dispatches `--worktree-tool` / `--mcp-proxy` |
| `src/agent.rs` | Spawns ACP agent subprocesses (`npx`, `agy`) and translates protocol events |
| `src/model.rs` | Holds `Project`, `Thread` (pinned/archived/work mode/checkpoints), `Block`, `TurnRecord`, and turn-folding state |
| `src/store.rs` | SQLite read/writer connections, incremental block saves, FTS5 trigram search, effectiveness queries |
| `src/workspace.rs` + `src/workspace/` | GPUI views: chat, composer, sidebar, diffs, terminal, commit graph, board, monitor, dev servers, voice, prototypes, e2e |
| `src/git.rs` + `src/git_watch.rs` + `src/graph.rs` | Git CLI wrappers (NUL-delimited), `.gitignore`-aware FS watch, lane layout |
| `src/lsp/` | Read-only LSP client (`clangd`, `rust-analyzer`, etc.) for go-to-definition/references |
| `src/remote.rs` | iroh `chat/remote/1` QUIC endpoint for paired iPhone companion |
| `src/worktree_tool.rs` | Stdio MCP server for worktree/title/prototype, codebase index (`query_codebase`, `get_machine_ir`, `slice_bytes`, `ast_slice`, `review_context`, `query_index_sql`), `read_spill`, and companion repo tools |
| `src/codebase_index.rs` + `src/companion.rs` + `src/context_pack.rs` | Native incremental SQLite FTS5/BM25/PageRank indexer, `#IR1` export, slicing/pruning, companion repo broker, and surgical context packing |
| `src/mcp_proxy.rs` + `src/spill_firewall.rs` | Single-meta-tool external MCP proxy (`discover_tools`/`call_tool`) and >8 KiB disk-backed spill firewall |
| `src/context_gc.rs` + `src/shadow_verifier.rs` + `src/pipeline.rs` | Dead-context GC, synchronous fast post-edit verifier, Scout-to-Surgeon / parallel review / worktree A/B race orchestration |
| `src/voice.rs` + `src/voice/` + `helpers/voice/` | Local voice dictation via `chat-voice` (Apple `SpeechAnalyzer` / `--pcm`) and Handy Metal STT worker |
| `src/dev_server.rs` + `src/board.rs` + `src/monitor.rs` + `src/trace_learning.rs` | Dev-server process runner, per-project Kanban board, macOS system/process monitor, SPANS trace-learning analyzer |
| `src/build_cache.rs` + `src/project_icon.rs` + `src/accessibility.rs` + `src/sys_limits.rs` | Cargo build-cache cleaner, project icon discovery, macOS Accessibility check, `RLIMIT_NOFILE` lift |
| `src/pstack.rs` + `src/revisit.rs` + `src/ztk.rs` | P-Stack state machine, Revisit UI MCP wiring, and `ztk` hook/telemetry integration |
| `vendor/gpui/` | Vendored GPUI `0.2.2` with Metal `MPSImageGaussianBlur` frosted-glass backdrop blur |
| `mobile/bridge/` + `mobile/Chat/` | iOS iroh C-ABI staticlib (`chat-bridge`) and SwiftUI companion UI |

## Execution Entry Map
| Entry Point | Type | Notes |
|---|---|---|
| `src/main.rs:main` | GUI | Opens 1440x900 GPUI window (`Workspace` inside `Root`) |
| `src/main.rs:main` (`--worktree-tool`) | CLI / MCP | Runs `worktree_tool::serve` stdio MCP server talking to app over Unix socket |
| `src/main.rs:main` (`--mcp-proxy`) | CLI / MCP | Runs `mcp_proxy::serve` stdio MCP proxy wrapping external MCP servers behind `discover_tools` / `call_tool` |
| `helpers/voice/main.swift` (`chat-voice`) | CLI Helper | Bundled macOS Swift binary for Apple `SpeechAnalyzer` transcription and `--pcm` audio capture |
| `mobile/Chat/ChatApp.swift:ChatApp` | iOS App | SwiftUI `@main` entry point for iPhone companion |
| `mobile/bridge/src/lib.rs` | C ABI | `chat_bridge_*` functions exported as `staticlib` for iOS |
| `mobile/bridge/examples/probe.rs` | CLI | Terminal probe to dial a Mac over iroh |
| `scripts/mock-agent.py` | CLI (Test) | Stand-in ACP agent for E2E tests |
| `scripts/mock-voice.py` | CLI (Test) | Stand-in `chat-voice` helper for voice E2E tests |

## Data Flow
1. **Agent turns:** `Workspace` sends a `Command` to `src/agent.rs`, which spawns/communicates with an ACP subprocess over stdio. Incoming ACP `SessionUpdate`s become plain `Event`s folded into `Thread` (`src/model.rs`) and persisted incrementally to SQLite (`src/store.rs`). Completed turns feed `trace_learning.rs` and optional `shadow_verifier.rs` post-edit checks.
2. **Agent-to-app MCP tools & token firewall:** Agent subprocesses launch `chat --worktree-tool` (`src/worktree_tool.rs`) for workspace RPCs over Unix socket plus local native codebase index tools (`query_codebase`, `get_machine_ir`, `slice_bytes`, `ast_slice`, `review_context`, `query_index_sql`, `read_spill`). External stdio MCP servers can route through `chat --mcp-proxy` (`src/mcp_proxy.rs`), which spills >8 KiB responses via `src/spill_firewall.rs`.
3. **Code review & Git:** `git_watch.rs` watches project folders and `.git` refs; `git.rs` runs NUL-delimited git commands; `lsp/` queries local language servers read-only for symbol navigation in `workspace/panes.rs`.
4. **Local voice dictation:** `workspace/voice.rs` spawns `chat-voice` (`helpers/voice/main.swift`) for Apple `SpeechAnalyzer` JSON events or `--pcm` 16 kHz mono frames piped to Handy's headless `--transcribe-worker` (`src/voice/handy.rs`), feeding `voice/dictation.rs` into the composer.
5. **Dev servers & telemetry:** `dev_server.rs` spawns project run commands and probes listening TCP ports; `monitor.rs` samples macOS host and child-process subtrees for `workspace/monitor_view.rs`.
6. **Remote companion:** `src/remote.rs` accepts iroh `chat/remote/1` streams from paired iPhones running `ChatApp` + `chat-bridge`, exchanging newline-delimited JSON and dedicated media file streams.

## Multi-Layer Context Artifacts
| Artifact | Location | Why It Matters |
|---|---|---|
| Database schema | `migrations/*.sql` (11 files) | Defines `projects`, `threads` (including `pinned_at`, `archived_at`, `work_mode`, `turn_checkpoints`, `turn_diffs`, `pending_fork_context`), `blocks`, `block_text` (FTS5 trigram), usage stats, missions, context audits, and skill snapshots |
| Native codebase index DB | `.codebase-indexer/index.db` | SQLite FTS5 + BM25 + PageRank symbol/file index and `access_log` telemetry maintained by `src/codebase_index.rs` |
| Kanban board store | App Support `boards.json` | Per-project persistent task cards keyed by project root (`src/board.rs`) |
| API contract | `openapi*.yaml` / `openapi*.json` | — not found in scan |
| Runtime topology | `docker-compose*.yml` | — not found in scan |
| C ABI header | `mobile/bridge/include/chat_bridge.h` | Defines the FFI boundary between Swift (`mobile/Chat/`) and Rust (`mobile/bridge/`) |
| Prototype canvas spec | `src/canvas/prototype.md` | Defines `.chat/canvases/<name>/` layout (`canvas.json`, `tokens.css`, `kit.css`, `screens/*.html`) |
| Vendored GPUI patch notice | `vendor/gpui/NOTICE` | Lists the Metal backdrop-blur modifications applied to vendored GPUI `0.2.2` |

## External Dependencies
| Name | Purpose |
|---|---|
| `gpui` (`=0.2.2`, patched at `vendor/gpui`), `gpui-component` (`=0.5.0`) | Native GPU-accelerated UI framework with frosted-glass Metal blur, tree-sitter syntax, webview (`lb-wry 0.53.3`) |
| `agent-client-protocol` (`5.5`) | ACP subprocess protocol for Claude Code, Codex, and Antigravity |
| `rusqlite` (`0.40.2`, bundled) | SQLite storage with WAL and FTS5 (app DB + `.codebase-indexer/index.db`) |
| `iroh` (`1.5`), `tokio` (`1.54.1`) | P2P encrypted QUIC transport for Mac–iPhone companion |
| `alacritty_terminal` (`0.25`) | Embedded terminal emulation |
| `lsp-types` (`0.97`) | Language Server Protocol types |
| `similar` (`2`), `markdown` (`=1.0.0`), `resvg` (`0.45`), `image` (`0.25`) | Diffing, Markdown parsing, offline Mermaid SVG rasterization, image encoding |
| `notify` (`7`), `ignore` (`0.4`) | Filesystem watching and `.gitignore` filtering |
| `security-framework`, `cocoa`, `objc`, `block`, `libc` | macOS Keychain, notifications, Accessibility, `libproc`/Mach telemetry, `rlimit`, and Cocoa/AppKit bindings |
