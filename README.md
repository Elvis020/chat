<p align="center">
  <img src="assets/icon/AppIcon-painting.png" width="120" alt="Chat icon">
</p>

<h1 align="center">Chat</h1>

<p align="center">
  A native macOS workspace for building with coding agents.
</p>

<p align="center">
  <a href="#workspace--multi-agent-chat">Product Tour</a> ·
  <a href="https://github.com/Elvis020/chat/releases">Releases</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="docs/architecture.md">Technical Architecture</a> ·
  <a href="docs/development.md">Development &amp; Build</a> ·
  <a href="mobile/README.md">iPhone Companion</a>
</p>

<p align="center">
  <img src="assets/screenshots/workspace-context.jpg" alt="Chat workspace with active thread, sidebar activity heatmap, and Context panel">
</p>

---

## Why Chat

Chat brings your projects, coding agents, diffs, terminal, and context budget into one fast native window so you can steer complex engineering work without tab sprawl.

## Workspace & Multi-Agent Chat

- **Project & Thread Sidebar**: Keep repositories organized with pinned threads, an activity heatmap, and quick filtering across All, Pinned, and Heavy sessions.
- **Seamless Agent Handoff**: Switch agents mid-project using the agent picker. Chat leaves an undoable divider, carries over a compact brief (or lets the current agent write one via **Hand off with a note**), and resumes prior sessions with only the new delta when you switch back.
- **Message Queue Tray**: Send follow-ups while an agent is still working. Edit queued messages in place, drag to reorder, or use **Steer** to inject them into the running turn.
- **Drag-and-Drop Attachments**: Drop files anywhere in the chat column to attach them directly to your draft.

## Context & Token Intelligence

Inspect exactly what your agent sees in the right-hand **Context** panel:

- Live token budget breakdown across instructions, skills, tools, and chat history
- Cache hit rate, output volume, turn timeline chart, and top context spikes
- Local codebase index status and loaded instruction files (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`)

## Code, Diffs & Git Workflow

<p align="center">
  <img src="assets/screenshot.png" alt="Chat transcript, file tabs, and inline tool outputs">
</p>

- **Changes Panel**: Review staged, unstaged, and conflicted files with line stats, switch branches from the two-row summary bar, stash changes, or open the **Commit Graph** to browse history.
- **Inline Diffs & LSP Navigation**: Open file and Git diffs in tabs with side-by-side or stacked image diff views and symbol navigation.
- **Embedded Terminal & Prototypes**: Run commands in the integrated terminal or open **Prototypes** from the launcher (`/prototype`) to design and preview multi-screen HTML flows inside the app. See the [Prototype Canvas Guide](src/canvas/prototype.md).

## Themes & Ambient Effects

Press **⌘K** to jump to any tab, thread, file, or command, or **⌘K ⌘T** to open the **Color Theme** picker with live hover and keyboard preview across segregated Light and Dark themes.

<table>
  <tr>
    <td align="center">
      <img src="assets/screenshots/workspace.png" alt="Cosmos dark gradient theme with shooting stars">
      <br>
      <sub><b>Cosmos</b> dark gradient with Shooting Stars</sub>
    </td>
    <td align="center">
      <img src="assets/screenshots/light-workspace.png" alt="Morning Mist light gradient theme">
      <br>
      <sub><b>Morning Mist</b> light gradient</sub>
    </td>
  </tr>
</table>

- **27 Built-In Themes**: 12 light themes and 15 dark themes, including subtle linear gradient themes (`Cosmos`, `Aurora`, `Dusk`, `Ember`, `Morning Mist`, `Apricot`, `Matcha`).
- **Ambient Overlays**: Toggle **Snow** (with composer rim drift and typing bounce) or **Shooting Stars** from **Settings → Appearance** or the **⌘K** launcher.

## iPhone Companion

Read threads, inspect context, and reply from your phone while Chat is open on your Mac. See [iPhone Companion Setup & Pairing](mobile/README.md).

## Quick Start

Download the latest macOS `.dmg` or `.zip` package from [GitHub Releases](https://github.com/Elvis020/chat/releases), or build from source:

```sh
cargo run
```

Or build, code-sign, and install `Chat.app` into `/Applications`:

```sh
./scripts/install-app.sh
```

Use the self-update arrow in the bottom-right status bar to rebuild, install, and restart Chat cleanly once active turns finish.

## Technical Documentation

All engineering internals, build options, and protocol details live in dedicated guides:

- [Technical Architecture](docs/architecture.md) — GPUI workspace, ACP agent bridge, SQLite/FTS5 store, Gitflow graph, read-only LSP, and `iroh` P2P transport
- [Development & Build Guide](docs/development.md) — code signing, `local` build profile, test suites, migrations, and environment variables
- [iPhone Companion](mobile/README.md) — iOS SwiftUI app and Rust C-ABI bridge (`chat-bridge`)
- [Prototype Canvas Spec](src/canvas/prototype.md) — `.chat/canvases/` layout, tokens, and screen authoring
