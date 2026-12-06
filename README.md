<p align="center">
  <img src="assets/icon/AppIcon-painting.png" width="128" alt="Chat icon">
</p>

# Chat

A better vibecoding IDE.

Run `cargo run` for a dev build. To install on your Mac, `./scripts/install-app.sh`.

> The app is signed with a code-signing certificate from your keychain so macOS keeps its permission grants across updates. If you have more than one, run `./scripts/install-app.sh --choose-identity` once to pick which to use; the choice is saved to `.signing-identity` (gitignored). `CHAT_SIGN_IDENTITY` overrides it for a single build.

Use the iPhone companion to read chats and reply while Chat is open on your Mac. [iPhone companion setup and pairing](mobile/README.md)

Press **⌘K** to find a tab, recent chat, project, or command. Drop files anywhere in the chat column to attach them to the active draft.

In **Changes**, click the branch name to switch branches or the commit-graph icon to browse history; the Push bar shows the current push phase.

Messages you send while the agent works wait in a tray on top of the composer. Click one to edit it in place (Enter saves, Escape cancels), drag it to reorder, use Steer to send it into the running turn, or use its ⋯ menu to move or delete it.

Use the agent picker to hand off an existing chat. The switch happens at once, and the divider it leaves offers Undo until you send your next message. Pick an agent during a turn and the switch waits for the turn to end; messages you queue meanwhile go to the new agent. Your next message carries a brief of the chat to the new agent, which opens on the model, effort, and mode you last picked for it. Choose **Hand off with a note** to have the current agent write that brief itself. Click the divider to see what was sent. Hand a chat back to an agent that had it before, and that agent resumes its own session and only hears what happened since it left.

Use the down arrow at the bottom right to rebuild, install, and restart Chat from its trusted local checkout. It also falls back to a visible Chat checkout added as a project. Chat waits for active chats and drafts to clear before restarting.

Open **Prototypes** from the launcher. Use `/prototype` to ask an agent to design a new flow or inspect an existing app's screens and routes and map a flow from what it finds. Prototype files live under `.chat/canvases/` and can be versioned with the project. For sign-in flows, use sample accounts and roles in the prototype and open the development app in your browser to test real sign-in. [Canvas format and workflow](src/canvas/prototype.md)

![Chat screenshot](assets/screenshot.png)
