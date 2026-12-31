# Running Loft

What to do once it is open. Build it from [Building](building.md). The first launch on macOS or Windows is [First open](first-open.md).

Start a desktop build from [Building](building.md). To look at the notch UI in a browser,
with mock data and no Rust:

```bash
npm install
npm run dev      # http://localhost:1420
```

In the app: **Settings** (the gear) → download and select a chat model and an embedding
model → **Folders** tab → add a folder, choose **Try sample-docs** when it is offered, or
drop files onto the window → **Ask**. Dropped files are kept in the Loft library, which
Folders marks with a **Loft library** badge. A drop says which files were queued for
indexing, kept without indexing, already in Loft, or could not be added.
Ctrl/Cmd+Shift+Space summons the notch.

The **Brain** selector above Ask chooses Local, Codex, Claude or Grok for typed
and spoken questions. Configure connections and optional model IDs in
**Settings → Brain**. **My files** requires the local embedding model;
**Files + general knowledge** can answer without local models when using a cloud
brain. Cloud brains receive the question, recent conversation and relevant file
excerpts. See [Choosing a brain](brains.md).

On a folder, **Rebuild**, **Delete indexed data**, and **Remove** ask for confirmation.
**Stop indexing** ends a run that is in progress or still waiting. The folder then shows
**Indexing stopped** and stays that way until you rebuild it. Dropping files still copies
them into a stopped library; they are indexed when you rebuild, and the drop message says
so. Dropping a stopped folder again, or picking it again with **Add a folder**, also leaves
it stopped. **Rebuild** starts indexing again and watches the folder for later changes,
even if the folder or its drive was missing when Loft started.

Settings also holds:

- **Theme**: Midnight, Graphite, Ember or Light (remembered in the webview's local storage).
- **Window style**: *Notch* (docked at a screen edge) or *Floating* (a window of its own:
  drag it by its pill or by the top of its panel, and it stays where you leave it, on any
  display). Remembered in `selection.json`, next to the model selection.
- **Placement** (notch only): *Top* is the centre of the top edge; *Right* is the middle of the
  right edge, where the pill stands upright and the panel opens leftwards.
- **Display** (notch only): which monitor the notch is on (the main display by default). If
  the chosen display is unplugged, Loft falls back to the main one.
- **Live in the tray**: nothing stays on screen. Loft is opened and closed from its tray icon
  (the notification area on Windows, the menu bar on macOS, an app indicator on Linux) or
  with Ctrl/Cmd+Shift+Space, and works with either style. On macOS it also drops the Dock
  icon, from the next launch. Where the desktop gives Loft no tray icon the option is
  disabled, since Loft would be unreachable.
- **Performance & battery**: which engine and device run the models when plugged in and on
  battery, trying another engine (or the NPU) on the spot, and a performance test. See
  [Engines, performance and battery](engines.md).
- **Launch at login** and **Quit** (Quit is on the tray icon too).

## Uninstall

On Windows, uninstall Loft from Installed apps or with the uninstaller in `%LOCALAPPDATA%\Loft`.
The confirm page asks **Remove Loft app data: models, index, chats and settings**. Leave that
box unchecked to keep `%APPDATA%\com.loft.desktop`. Tick it only if you want that folder
removed. A silent uninstall keeps the folder.

## Icons

Every icon (app, installer, taskbar, tray) comes from `app-icon.svg`, a notch over the lines
of a file. They are checked in under `src-tauri/icons/`; after changing the design run
`npm run icons` to make them again (it leaves out Tauri's Android and iOS sets). Keep the
shapes bold: the same picture is used at 16 pixels in the tray.
