# Mesa UI

How the WebView UI (`crates/mesa-ui`) is organised and the rules later changes
must keep. The redesign plan is the "Mesa UI redesign plan" doc; this file
records what stayed true after it shipped.

## Shell

Four bottom tabs: **Chat**, **Files**, **Terminal**, **Menu**. All four panes
stay mounted and are hidden with the `hidden` class, so the xterm host is
attached once and the Files and Chat scroll positions survive tab switches.
The bottom `dock` (toast slot, composer or key bar, tab bar) is the only
element that adds the keyboard inset (`--ime`). The tab bar hides while the
keyboard is open (`html[data-ime="open"]`).

`ui/shell/nav.rs` owns the navigation signals (`Nav`): the selected tab, the
Menu page stack, the open popover, the long-press action target and the
message shown in the Summary sheet. Components read it with
`use_context::<Nav>()`. Android Back is handled in `ui/shell/app.rs` in this
order: minimise a permission prompt, close an action sheet, close a popover,
close a sheet, pop a Menu page, close the open file / go up a Files folder,
otherwise exit.

## Layout of `src`

| Folder | Holds |
| --- | --- |
| `model/` | `AppModel` (one struct) and its feature `impl` blocks: chat, composer, selection, files, orchestrator, table, permissions, pilot, integrations, usage, `ui_draft`. Tests in `model/tests.rs` and `model/ui_draft.rs`. |
| `ui/shell/` | `app`, `tab_bar`, `header`, `nav`, `layers` (popovers and action sheets), `overlay` |
| `ui/kit/` | `mod.rs` (popover, action sheet, rows, chips, long press, toasts), `parts` (field labels, soft groups, rows, switches, steppers, segmented control, effort dots), `icons`, `sheet` |
| `ui/chat/` | chat pane, message, step lines and Summary sheet, composer (including the `+` menu **Draft UI** row and active `Draft UI · <project>` chip), orchestrator run rows, table run rows |
| `ui/files/` | file browser and code viewer (`⋯` menu includes **Draft UI** and **Local preview**) |
| `ui/terminal/` | terminal view and key bar |
| `ui/menu/` | Menu home (project action sheet includes **Draft UI**), Settings pages, updates, diagnostics and the Spike 1/2 views |
| `ui/sheets/` | `model_picker/` (Single, Orchestrator and Table in one sheet with pushed pages), Git, Diff, Preview, Draft UI (`ui_draft_sheet.rs`), New project, Skills, MCP, Dev tools, CI, Backup and the permission approval sheet |

## Finding tools and settings

- Choose **View all** beside **Projects** to search names and branches.
  Use the overflow button
  beside a project for files, Draft UI, Git and removal. **Recents** offers
  the same button for chat actions. Long presses still work.
- **Tools** in the Menu header contains Skills Hub, MCP servers, Developer
  tools, CI Watcher and Backup & Restore. The chat **+** menu is for photos,
  files, live screenshots and drafting a UI for the active project.
  In Skills Hub, try switching between Discover, Installed and Add while
  drafting a skill. The draft lasts until the sheet closes.
- The sliders icon in the Menu header opens **Settings**. Search category
  names and descriptions, including subpages
  such as Whisper and GGUF. Each parent page owns a scroll container so its
  query and position survive Back. Tapping the active Menu tab goes home.
- **Providers & Models** lists providers and CLIs with setup status. Open one
  to edit it. Local models has On device, Download and Tuning tabs. Voice
  separates input and output. Agent groups caching, history and commit controls.
- **Usage** switches among today, seven days and total figures. The provider
  and harness breakdowns always show all-time totals.

## Mesa Assistant

Open **Mesa Assistant** at the top of **Menu** or from the actions menu in an
existing chat. Both open the same sheet. Closing the sheet leaves the session
running. **Stop** ends it. Android Back leaves a picker before closing the sheet.

- Choose **Guide** for directions, **Dry run** to preview steps or **Act** to
  control the phone. Engine and screen capture each have a choice list. The
  Planner model page lets you browse one provider or search across all
  providers. You can also follow the active chat. **Voice & safety** holds
  spoken replies, confirmations and approved providers. Configure voice input,
  speech output and phone control separately in **Settings**.
- For quick on-device control, choose **Act → Planner** and select a local
  GGUF model explicitly. **Back**, **Scroll down** and **Scroll up** use the
  same command path as typed requests. They leave an unsent draft alone.
  A text-only model needs readable screen text for more complex tasks.
- Review access for the selected provider before starting. Changing the active
  chat can change which provider needs consent. A local model still requires
  the first-use disclosure.
- During a run the microphone and task input follow the daemon. A review
  takes priority over other pages. Answering from the dock or the sheet
  retires the same request. Expired requests are denied.
- **Recent activity** searches the last 50 entries by text or type. During
  a session with input available, selecting **Use as draft** copies one of
  your requests into an empty composer without sending it. **Workflows**
  lets you explicitly save a task, review its steps, rename it or confirm
  deletion. Opening a workflow never triggers replay.

### Local models and voices

1. Go to **Settings → Providers & Models → Local models**. Import a GGUF
   or choose **Download**. Previously saved files appear under **On device**.
2. Choose **Start** to warm the model. The header shows **CPU** or
   **GPU + CPU** once the worker is ready. Under **Tuning**, **Auto** tries
   GPU acceleration where available. Choose **CPU only** for compatibility,
   then stop and start the model. A failed reply has an expandable log.
3. For offline speech, finish Ubuntu setup in Terminal and open
   **Settings → Voice → Speech output**. Download a voice, preview it and
   select the neural engine. The first voice requires about 29 MB extra for
   the engine. Voice input has a separate setting for local Whisper.

### Live English in Planner

1. In **Mesa Assistant**, choose **Planner**. Open **Voice & safety** and
   select **Download English** (464 MB). After installation, the optional
   **Download NPU pack** (473 MB) enables Qualcomm acceleration on supported
   phones. Keep the English pack installed for CPU fallback.
2. Start a session and turn on the microphone. Look for **English · CPU**
   or **English · NPU**. Words appear as you speak. Only the finished
   sentence goes to Planner. Speech recognition stays on the phone.
   Choose a local GGUF to keep planning on the phone too.
3. Say **wait** to pause, **continue** to resume or **faster** to reduce
   the delay between actions. Begin a correction with **actually** to
   replace the pending instructions. **Stop** ends the entire run.
   Completed actions stay in effect. Confirmations require a tap.
4. For a fully local test, download the files first and enable airplane
   mode. A cloud model still needs a connection. The chat composer keeps
   its own voice input setting.

### Phone verification

1. Try both entry points in Paper and Ink. Open Planner model, choose a
   provider and press Back twice quickly. Check the sheet stays open on setup.
   Open Workflows, inspect an item and return. The parent page should come
   forward. Drag the sheet down to close.
2. Follow a chat with a new provider. Check that Start waits for consent.
   Try the same flow with a local model and with no active chat.
3. Type a task, close and reopen the sheet, rotate with the keyboard visible,
   and send once using the keyboard. Check the microphone from both surfaces.
4. Drag the floating button to each corner. Check that a prompt stays on
   screen and that tapping between its buttons leaves the microphone alone.
   On a test device, deny a prompt, then verify expiry and Stop in separate runs.

5. Check that mode hints fit at large font sizes and buttons below stay put.
   Filter activity, reuse a request and verify an existing draft is preserved.
6. Swipe each way, immediately reverse and try both ends of the tab bar. Scroll
   Settings, open a provider, return and check the same search and scroll offset.
7. Try the model picker with a narrow screen and keyboard. Verify the selected
   run mode changes only after tapping **Use**. Cancel a skill removal and a
   restore confirmation with Android Back.
8. Verify the Menu header shows Tools and a single Settings icon. Check that
   **View all** opens Projects. Enable **Settings → Appearance → Reduce motion**,
   repeat the Assistant and Settings steps and verify the movement stops.
9. On a Snapdragon 8 Elite device, try Llama 3.2 1B Q4_K_M at 4K with
   airplane mode enabled after download. Send two messages and check the
   reported backend. Stop mid-reply, then start a new chat and verify no
   text from the first one appears. Repeat with CPU only.
10. In Act with the local Planner selected, try Back and scrolling on a test
    page before warming the model. Compare with a text request. Test a
    cancelled confirmation and ensure the action never runs.
11. Interrupt a voice download and retry. Preview Kareem and an English
    voice with the network disabled. Check permission and storage failures
    leave a readable message and an available retry.
12. Interrupt and resume the English download. With local Planner selected,
    check that the preview changes as you speak and each final sentence
    appears once. Pause and resume an action, then interrupt a new task
    with “Actually, go home”. Verify the old task cannot act again.
13. Compare the CPU and optional NPU packs with the same recording. Record
    the time from voice onset to first visible text, from the end of speech
    to final text, and from final text to the first verified action. Check
    first use and warm runs separately. Verify a failed NPU start offers
    CPU recognition and a request to repeat.

## Model picker and runs

One sheet, `ui/sheets/model_picker`, holds the model choice and the run
settings. A segmented control at the top switches Single, Orchestrator and
Table. Single lists connected providers and effort. Provider lists with
more than six models have a search field. Orchestrator shows the pipeline,
optional per-role models and behaviour switches. Table shows seats, chair and
the two switches. Subpages have separate Back and Close buttons. Browsing
a different mode reveals a pinned **Use** action. Individual settings save
as soon as they change.

Orchestrator and Table runs are chat cards, not sheets. The Orchestrator card
carries Approve, Cancel, Edit step, Drop step and the merge-conflict actions;
the Table card shows one collapsible card per seat plus the Chair synthesis
with Send to chat and Build with Orchestrator.

## Paper and Ink style

- **Themes.** Paper (light) is the default and the only design target; Ink
  keeps working through a fallback token map but gets no new design. Paper
  tokens (`--paper` page `#FBF9F4`, `--sheet` white paper, `--base`,
  `--ink*`, and sage / clay / butter / sky / lilac in soft, mid and deep
  steps) live in the "Phase 39" block of `static/mesa.css`, with the lift
  shadows `--lift-1`, `--lift-2`, `--lift-up` and `--dim`. Sage leads; red
  (`--danger`) is only for live, stop and destructive actions.
- **Shape and depth.** Square papers, no outlines, soft lift shadows, slight
  tilts (0.3 to 1.5 degrees; never on text inputs). Tilts on animated
  elements use the CSS `rotate` property so they compose with keyframes.
- **Type.** Headlines use the bundled slab (`static/mesa-slab.woff`, "Mesa
  Slab", a subset of Bitter) through `--font-slab` / `--t-greeting`. Set
  `font: var(--t-greeting)`, never `font-size: var(--t-…)` with a shorthand
  token (it computes to invalid and the element inherits its size).
- **Patterns.** `ui/kit/pattern.rs` draws a seeded SVG (sun, hills, waves,
  stripes) from a name: the empty chat, Orchestrator and Table headers, and
  each project card. Same seed, same picture.
- **Colour cards.** `--card-sage/-clay/-sand` (+ `-fg`) back run cards, seat
  cards and project cards; the tone repeats sage, clay, sand.
- **Motion.** Menu, Assistant and model picker pages share the stack in
  `ui/kit/stack.rs`. Projects lifts from the card rail, Tools unfolds from
  the header and Settings turns in from the side. The Assistant moves forward
  in depth. History enters from the left and Workflows from the lower right.
  Back reverses the destination's motion. Only the front page accepts input.
  Tabs move together over 350 ms. Sheets open in 430 ms and close in 330 ms.
  `mesa-bridge.js` animates an inert copy during dismissal. It also watches
  `data-nav-depth` on single views such as Files, so filtering a list or
  streaming a reply leaves the view still. Mesa's **Reduce motion** preference
  (`data-motion="reduced"`) controls these transitions independently of Android.
- **Touch.** Every pointer-down leaves a `.touch-wash` colour bloom under the
  finger; only a long press buzzes (`Press` calls `MesaHaptics.tick("long")`
  through `HapticBridge.kt`). Cards and rows press down.
- **Gestures.** Swiping the page sideways switches tabs (no wrap; the page
  follows the finger via `translate`, `mesa-bridge.js` calls
  `window.onMesaSwipe(±1)`). It never starts inside `pre`, inputs,
  `.term-host`, `.keybar`, `.projects-row`, `.media-row`, `.attachment-strip`,
  `.files-crumbs`, `.table-wrap`, any sideways scroller, or while a sheet or
  pop-up is open. Dragging a sheet's handle down closes it. No edge-swipe
  back, no swipe-to-delete.
- **Icons.** Outline only (stroke, no fill, no tile) and only where there is
  no text: tab bar (26 px, with a sliding sage strip), header buttons,
  composer + and mic (24 px). Lists, menus, settings rows and pop-ups have
  none (`ListRow`, `ActionRow` and `Row` take no icon).
- **Pop-ups.** `Popover` takes `tone`, `back`, `band` and `title`: a coloured
  front paper with a patterned title band over a second sheet; action sheets
  use the same two papers. Sheets (`SheetFrame`) show two coloured edges
  above a white paper drawn on `::before`; the model sheet is one too, with
  a fixed mode switch and grouped rows. A scrim dims the page. Pop-ups grow from the corner nearest their button (`top-left`
  `0 0`, `top-right` `100% 0` mirrored with its back sheet on the left,
  `above-dock` `0 100%`).
- **Photos.** The long-press row is one sideways-scrolling row, about 3½
  thumbnails wide (12 items, then All). Photos and Files pick several
  documents at once (up to 10); the daemon keeps the pending pick for the
  whole selection.
- **Links.** Bare `http(s)://` URLs in replies become links (`autolink` in
  `chat/blocks.rs`; code blocks and existing links are left alone).
- **Bottom paper.** The dock is one white paper (composer plus tab bar) with
  a sage edge behind it; the composer itself is clean.
- **Text.** Replies are white papers; headings use the slab, inline code sits
  on butter, fenced code is tokenised (`chat/blocks.rs` with
  `ui/files/code_view::tokenize`) and coloured by `tok-*` classes.
- **Terminal.** White paper always; palette fixed in `termTheme()`; the
  keyboard opens only when the terminal is tapped.
- **Back.** Android Back closes layers, pops Menu pages and Files folders,
  then returns to the previous tab (`Nav::history`), then leaves an open
  chat for the new-chat home.
- **Icon.** Adaptive icon in `res/mipmap-anydpi-v26` (sage strip plus paper
  strip with a hard offset shadow); Android 12+ gets the animated splash in
  `res/values-v31`.

## Projects, git and Orchestrator in chats

- A chat belongs to one project for life. `AppModel::switch_project`
  selects the project and clears the active chat; the project shows as a tag
  under the chat title and as a chip on the empty chat. Menu → Projects are
  colour cards. Long-press a project to browse files, open Draft UI, access Git or remove it.
- Orchestrator with no project runs **text only**: the daemon prepares a
  hidden scratch repository (`.mesa-text-only` in the workspace) and forces
  the run read-only, so nothing is merged and no project file is touched.
- Files header: **Commit and push**, **Tag and release**, **Get code**
  (`ui/sheets/repo_sheets.rs`). They use `GitOp::{CommitAll, CommitPush,
  Tag, Tags, Pull, Clone}`; the daemon validates tag names. Pushing a `v*`
  tag starts the release build on GitHub.

## Rules

- **Tokens, not colours.** Every colour, radius and type size comes from the
  CSS variables at the top of `static/mesa.css` (`--bg`, `--surface`,
  `--accent`, `--r-pill`, `--t-body`, ...). No hex colour in any `.rs` file.
- **One home per feature.** A sheet is mounted in exactly one place (the
  overlay match in `ui/shell/app.rs`); everything else only sets the overlay.
- **Use the kit.** New popovers, rows, chips and toasts come from `ui/kit`.
  A new look is a kit variant, not a one-off class.
- **Voice vs controls.** Serif (`--font-serif`) is for the assistant's prose,
  the greeting and the step timeline. Sans is for controls.
- **Render loop.** Keep the single coalescing loop in `ui/shell/app.rs` and
  its `peek()` / `read()` choices as they are.
- **Draft.** The composer draft lives on `AppModel.draft`; only Send, Queue
  and Steer clear it.
- **Secrets.** API keys never reach the UI (only `has_api_key`). The GitHub
  token is never shown or logged.
- **Dead CSS.** Delete a class from `mesa.css` when the last `.rs` / `.js`
  user is gone. Audit:

```
cd crates/mesa-ui
for c in $(grep -oE '^\.[a-zA-Z0-9_-]+' static/mesa.css | sort -u | cut -c2-); do
  grep -rq -- "$c" src static/mesa-bridge.js || echo "unused: $c"
done
```
