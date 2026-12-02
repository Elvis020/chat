<p align="center">
  <img src="assets/icon/AppIcon-painting.png" width="128" alt="Chat icon">
</p>

# Chat

A better vibecoding IDE.

Run `cargo run` for a dev build. To install on your Mac, `./scripts/install-app.sh`.

> The app is signed with a code-signing certificate from your keychain so macOS keeps its permission grants across updates. If you have more than one, run `./scripts/install-app.sh --choose-identity` once to pick which to use; the choice is saved to `.signing-identity` (gitignored). `CHAT_SIGN_IDENTITY` overrides it for a single build.

Use the iPhone companion to read chats and reply while Chat is open on your Mac. [iPhone companion setup and pairing](mobile/README.md)

Press **⌘K** to find a tab, recent chat, project, or command. Drop files anywhere in the chat column to attach them to the active draft.

Between turns, use the agent picker to hand off an existing chat. Chat confirms the switch and includes a brief with your next message to the new agent.

Add your Chat checkout as a project to get a status-bar button for local build, install, and restart. Chat waits for active chats and drafts to clear before restarting.

Open **Prototypes** from the launcher. Use `/prototype` to ask an agent to design a new flow or inspect an existing app's screens and routes and map a flow from what it finds. Prototype files live under `.chat/canvases/` and can be versioned with the project. For sign-in flows, use sample accounts and roles in the prototype and open the development app in your browser to test real sign-in. [Canvas format and workflow](src/canvas/prototype.md)

![Chat screenshot](assets/screenshot.png)
