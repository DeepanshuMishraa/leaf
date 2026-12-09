# leaf design: a canvas for agent-made designs

`leaf design <dir>` opens a pane with an infinite canvas of HTML/CSS artboards. The agent writes the designs. The person pans, zooms, inspects layers and comments. Comments go back to the agent. There are no drawing tools.

## Research

- Paper (paper.design): an HTML/CSS canvas. Agents read and write it over a local MCP server that runs with Paper Desktop. The selected frame is the agent's context. It has no Linux app.
- Pencil (pencil.dev): a canvas with a two-way local MCP server. Designs live in the repo as `.pen` JSON.
- Figma: its MCP server is read-only for agents.
- Sheet: a web document model (element and text nodes, stylesheets, variables as CSS custom properties) plus about 60 MCP tools. The ones that matter here are `writeHtml`, `getTreeSummary`, `getComputedStyles`, `getWebScreenshot`, `getSelection`, `setVariables`, the comment tools (`waitForComments`, `getCommentContext`, `resolveComment`) and drafts (branches).
- What they share: the design is real HTML/CSS, tokens are CSS variables, frames sit on a canvas, and the agent gets a structured outline plus a screenshot to check its work.
- What leaf already has:
  - The WebKit helper renders off screen, and `browserview.rs` streams it into the pane over Kitty graphics. It works in Rex, on a phone and in any Kitty terminal.
  - React Grab picks elements, a composer takes the question, and `browser::answer` with `agent.rs` delivers it to the agent pane.
  - `boardview.rs` has a file watcher that reloads when an agent edits the file.
  - Margin (`margin.rs`, `review.rs`) turns notes into one numbered review with a verdict.

## Decisions

- The design is plain files, not a database or an MCP server. The agent edits them with its own tools, the way it edits `.excalidraw` boards. This fits leaf and works with every agent.
- The canvas UI is an HTML/JS app. leaf embeds it and loads it in the existing WebKit helper, so pan, zoom, selection and the layer panels come from the DOM for free.
- Each artboard renders in its own same-origin iframe. Styles stay isolated, and the canvas can still read the artboard's DOM for layers and computed styles.
- Comments are collected and sent as one review, like Margin. A single comment can also go right away, like the browser's ask.
- The feature is macOS only for now, because it rides the WebKit helper. On Linux, `leaf design` says so, and the file and CLI parts (`tree`, `check`) still work.

## File format

- A design is a folder, such as `designs/landing/`.
- `design.toml` lists the artboards. Each has an `id`, `name`, `file`, `width`, `height`, an optional `x` and `y`, and an optional `group`, for example "Iteration 2".
- `tokens.css` holds `:root { --color-bg: …; --space-2: …; }` and is injected into every artboard first.
- `artboards/<id>.html` is one HTML fragment or full page per artboard. `data-name` attributes name its layers.
- `comments.json` holds the threads: id, artboard, layer path, `data-name`, note, state. leaf writes it and the agent reads it.
- With no `x` and `y`, leaf lays artboards out in rows by `group`, so "three iterations" become three rows side by side.

## Phase 1: tracer bullet, view only

- Add `src/design.rs`: parse and validate the folder into a `Design` type, with a `thiserror` enum for a missing manifest, a missing file, a duplicate id or a bad size.
- Add `leaf design <dir>` to the dispatch in `main.rs`. It opens the canvas page in the WebKit pane, reusing `browserview.rs`.
- Embed the canvas app as `src/design/canvas.html` (plain JS, no build step) and serve the artboard files to it through a custom URL scheme.
- Make the canvas pan and zoom with the trackpad, mouse and keys, with fit-all and fit-artboard, and show artboard names above each frame.
- Watch the folder and reload only the artboard that changed, keeping the camera where it is.
- Add `leaf design new <dir>`, which writes a starter `design.toml`, `tokens.css` and one artboard.
- Test the manifest parsing, the auto layout and the error messages.

## Phase 2: layers and inspector

- Add a layers panel on the left: the artboard's DOM tree, labelled by `data-name`, then tag and class, collapsible.
- Clicking on the canvas selects the deepest element and shows its box. Shift-click selects the parent. Hovering outlines the element.
- Add an inspector on the right: size and position, box model, typography, colors, layout (flex or grid), and computed styles.
- Show the token behind each value: `var(--color-bg)` next to `#0b0b0c`.
- Add a tokens panel that lists `tokens.css` and highlights the layers that use a token.
- Add key bindings to the view's `actions!` table, so `leaf config keys` and the help screen pick them up.

## Phase 3: comments to the agent

- Select a layer, press `c` and write a note. It pins to the layer on the canvas.
- Each comment records the artboard, a stable layer path, `data-name`, an outerHTML snippet capped like `ELEMENT_LIMIT`, and the computed styles.
- Send all comments as one numbered review with a verdict through `agent.rs`, reusing the `review.rs` format.
- Add `leaf design <dir> --wait`, which prints the review to stdout, as `leaf plan --wait` does.
- Save the threads to `comments.json`. Mark one resolved when the agent changes the layer it is pinned to, or when the agent runs `leaf design resolve <id>`.

## Phase 4: agent tools and skill

- `leaf design tree <dir> [artboard]`: a short outline, one line per layer (tag, `data-name`, size, layout), like Sheet's `getTreeSummary`.
- `leaf design shot <dir> <artboard> -o out.png`: renders with the WebKit helper, so the agent can check its work.
- `leaf design check <dir>`: validates the manifest, tokens that are used but undefined, and missing files.
- Write `skills/leaf-design/SKILL.md` covering the file format, "make N iterations" as groups, use tokens and `data-name`, run `shot` to verify, open the design and end the turn.
- List the skill in `SKILLS` in `src/skills.rs` and in `src/hook.rs`.
- Add a Rex palette action in `lua/leaf/init.lua`.

## Phase 5: polish, later

- Viewport presets per artboard (phone, tablet, desktop) and a responsive preview that resizes one artboard.
- Hover and interactive states: an artboard can opt into running its scripts.
- Export one artboard as a standalone HTML page or a PNG.
- Compare two iterations side by side, with the differing layers highlighted.

## Shipping

- Add the subcommand to both completion files, the README and a CHANGELOG entry.
- Run `cargo fmt`, `cargo clippy --all-targets`, `cargo test` and the `swiftc` typecheck for any Swift change.

## Open questions

1. Use a folder of files, or one `.design.html` file with every artboard inside it? The folder is easier for agents to edit in pieces.
2. Should artboards run their own JavaScript, or stay static HTML/CSS for now?
3. Should comments go as one review (Margin style), go one at a time (browser-ask style), or both?
4. Use plain files plus CLI only, or also expose an MCP server like Paper and Sheet? Files work with every agent and need no server.
5. Is macOS only acceptable for the viewer, given that the WebKit pane is macOS only today?
