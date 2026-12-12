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
| `model/` | `AppModel` (one struct) and its feature `impl` blocks: chat, composer, selection, files, orchestrator, table, permissions, pilot, integrations, usage. Tests in `model/tests.rs`. |
| `ui/shell/` | `app`, `tab_bar`, `header`, `nav`, `layers` (popovers and action sheets), `overlay` |
| `ui/kit/` | `mod.rs` (popover, action sheet, rows, chips, long press, toasts), `parts` (field labels, soft groups, rows, switches, steppers, segmented control, effort dots), `icons`, `sheet` |
| `ui/chat/` | chat pane, message, step lines and Summary sheet, composer, orchestrator run rows, table run rows |
| `ui/files/` | file browser and code viewer |
| `ui/terminal/` | terminal view and key bar |
| `ui/menu/` | Menu home, Settings pages, updates, diagnostics and the Spike 1/2 views |
| `ui/sheets/` | `model_picker/` (Single, Orchestrator and Table in one sheet with pushed pages), Add to chat, Git, Diff, Preview, New project, Skills, MCP, Dev tools, CI, Backup and the permission approval sheet |

## Model picker and runs

One sheet, `ui/sheets/model_picker`, holds the model choice and the run
settings. A segmented control at the top switches Single, Orchestrator and
Table. Single shows a short model list, the effort row and "More models";
Orchestrator shows the pipeline, optional per-role models and the behaviour
switches; Table shows seats, chair and the two switches. Deeper choices are
pages pushed inside the same sheet (back arrow, no nested sheets). Every
setting saves as soon as it changes, so there is no confirm button.

Orchestrator and Table runs are chat cards, not sheets. The Orchestrator card
carries Approve, Cancel, Edit step, Drop step and the merge-conflict actions;
the Table card shows one collapsible card per seat plus the Chair synthesis
with Send to chat and Build with Orchestrator.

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
