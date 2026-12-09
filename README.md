<p align="center">
  <img src="assets/icon/AppIcon.png" width="120" alt="Chat icon">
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

---

## Why Chat

Chat brings your projects, coding agents, diffs, terminal, and context budget into one fast native window so you can steer complex engineering work without tab sprawl.

## Workspace & Multi-Agent Chat

<table>
  <tr>
    <td width="240" valign="top">
      <img src="assets/screenshots/workspace-sidebar.png" alt="Project and thread sidebar with activity heatmap">
    </td>
    <td valign="top">
      <ul>
        <li><strong>Project &amp; Thread Sidebar</strong>: Keep repositories organized with pinned threads, an activity heatmap, and quick filtering across All, Pinned, and Heavy sessions.</li>
        <li><strong>Seamless Agent Handoff</strong>: Switch agents mid-project using the agent picker. Chat leaves an undoable divider, carries over a compact brief (or lets the current agent write one via <strong>Hand off with a note</strong>), and resumes prior sessions with only the new delta when you switch back.</li>
        <li><strong>Message Queue Tray</strong>: Send follow-ups while an agent is still working. Edit queued messages in place, drag to reorder, or use <strong>Steer</strong> to inject them into the running turn.</li>
        <li><strong>Drag-and-Drop Attachments</strong>: Drop files anywhere in the chat column to attach them directly to your draft.</li>
      </ul>
    </td>
  </tr>
</table>

## Context & Token Intelligence

Inspect exactly what your agent sees in the right-hand **Context** panel:

<table>
  <tr>
    <td align="center" valign="top">
      <img src="assets/screenshots/context-intelligence.png" alt="Context panel with token budget, cache hit, timeline, and top spikes">
      <br>
      <sub>Live token budget, cache hit rate, turn timeline, and top spikes</sub>
    </td>
    <td align="center" valign="top">
      <img src="assets/screenshots/context-depletion.jpg" alt="Token depletion breakdown, biggest drains, and workflow signals">
      <br>
      <sub>Token depletion breakdown, biggest drains, and workflow signals</sub>
    </td>
  </tr>
</table>

- Live token budget breakdown across instructions, skills, tools, and chat history
- Cache hit rate, output volume, turn timeline chart, and top context spikes
- Local codebase index status, workflow signals, and loaded instruction files (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`)

## Code, Diffs & Git Workflow

<p align="center">
  <img src="assets/screenshots/git-workflow.jpg" alt="Commit graph and Changes panel with double-row summary bar">
</p>

- **Changes Panel**: Review staged, unstaged, and conflicted files with line stats, switch branches from the two-row summary bar, stash changes, or open the **Commit Graph** to browse history.
- **Inline Diffs & LSP Navigation**: Open file and Git diffs in tabs with side-by-side or stacked image diff views and symbol navigation.
- **Embedded Terminal & Prototypes**: Run commands in the integrated terminal or open **Prototypes** from the launcher (`/prototype`) to design and preview multi-screen HTML flows inside the app. See the [Prototype Canvas Guide](src/canvas/prototype.md).

## Themes & Ambient Effects

Press **⌘K** to jump to any tab, thread, file, or command, or **⌘K ⌘T** to open the **Color Theme** picker with live hover and keyboard preview across segregated Light and Dark themes.

<table>
  <tr>
    <td align="center">
      <img src="assets/screenshots/theme-dark.png" alt="Dark theme workspace">
      <br>
      <sub>Dark theme workspace</sub>
    </td>
    <td align="center">
      <img src="assets/screenshots/theme-light.png" alt="Light theme workspace with segregated Color Theme picker">
      <br>
      <sub>Light theme workspace with segregated Color Theme picker</sub>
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
