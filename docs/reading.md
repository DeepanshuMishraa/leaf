# Reading

See the [terminal document reader guide](https://leaf.dipxsy.app/terminal-document-reader) for a walkthrough of opening PDFs, Markdown and arXiv papers.

```sh
leaf open paper.pdf
leaf open notes.md
leaf open --heading install README.md
leaf open talk.pptx
leaf open https://example.com/post
leaf --type md NOTES       # read a file in a format its name doesn't show
leaf open --browser report.pdf   # open one file in `leaf browser`, with its page layout
leaf                       # pick a recent or nearby document
```

Supports PDF, EPUB, Markdown (GitHub extensions, wikilinks, Mermaid, LaTeX math) and MDX, reStructuredText, saved HTML, pictures, Word, PowerPoint, Excel/ODS and CSV/TSV, and plays audio files. Any other text file (source code, scripts, config, logs) opens as code, colored by its language. `--type` reads a file in a format its name doesn't show: `leaf --type md NOTES` reads a markdown file called `NOTES`, and `--type py` colors a script as Python. It takes `md`, `rst`, `html`, `txt` or a language name, and the file keeps the format when it reloads. Links to PDFs, arXiv papers and raw Markdown open as such; other pages go through Readability.

`--heading` opens a local Markdown file at a heading. Use the same slug as in a `leaf docs` link, without the `#`. For example, `setup` goes to the first `Setup` heading and `setup-1` to the second. If the heading is missing, leaf shows `section … not found` and keeps your place. For a file without an extension, use `leaf open --type md --heading setup NOTES`.

The reader reflows a PDF or HTML page to fit the terminal, so tables, columns and page layout change. To check how a document is laid out, open it in `leaf browser` instead: Terminal Browser (Chromium) on Linux, or the built-in WebKit browser on macOS. `leaf open --browser report.pdf` does it for one file, and `leaf open --reader report.pdf` opens one in the reader. Set `pdf = "browser"` or `html = "browser"` under `[reader]` in `config.toml` to make it the default for local PDF and HTML files. `leaf <file>`, `leaf open <file>`, the home screen and **Leaf: Open Document…** in Rex follow the setting. Web addresses still open as articles; name one with `--browser` to open it in the browser.

Pictures opened on their own, including SVGs, start fitted to the pane. Scroll over a picture to zoom and drag it to pan. Use `alt+scroll` to pan vertically or `alt+left` and `alt+right` to pan sideways. On macOS, where Option+arrow often sends `alt+b` and `alt+f`, those pan too. Press `+` or `=` to zoom in, `-` to zoom out, and `0` to reset. In Rex, `cmd++` and `cmd+-` zoom the picture along with the terminal text. The same zoom keys work on Office pages shown as designed, where scrolling moves through the page.

Leaf renders TeX math offline in Markdown. Use `$…$`, `\(…\)`, or GitHub's `` $`…`$ `` for inline math. Use `$$…$$`, `\[…\]`, or a `math`, `latex`, `tex`, or `katex` fence for a display equation. Try `leaf open examples/math.md`.

Name the language after `diff` to color a diff's code too, as in ` ```diff rust `. Changed lines and words get the same backgrounds as in `leaf diff`. A plain `diff` fence stays red and green.

- `←/→` page, `j/k` scroll, `g/G` first/last, `f` find, `?` all keys, `q` quit
- `m` marks a page or paragraph, and `'` lists bookmarks
- Drag to select and copy; `y` highlights, `d` draws, `@` asks your agent about the selection
- `a` reads aloud with Microsoft Edge's online voices; `s` picks a voice
- `<`/`>` narrow or widen the column, `i` toggles painted images

Spreadsheets and CSV files open in a grid of cells, with column letters, row numbers and the first row pinned as the header. Move with the arrows or `hjkl`, or click a cell. Drag, or hold shift, to select a range, and the bottom line shows its count, sum and average. Click a column letter or row number to select the whole column or row. `/` finds, `:` goes to a cell such as `B12`, `s` sorts by the column, `F` shows only rows whose cell in the column holds some text, `y` copies the selection as tab-separated text, `@` asks your agent about the selected cells, `[`/`]` switch sheets and `<`/`>` resize the column. The cell bar at the top shows a cell's whole text, and its formula in Excel files. Sorting and filtering change only the view.

CSV and TSV files can be edited. `e` (or `f2`) edits the cell and `enter` keeps it, `x` empties the selected cells, `o`/`O` add a row below or above, `D` deletes the selected rows, `I` adds a column and `X` deletes the selected columns. `u` undoes and `U` redoes. Nothing is written until `ctrl+s` saves, which keeps the file's delimiter, line endings and quoting; quitting with unsaved edits asks first. Excel and OpenDocument files are only read.

Images use the Kitty, iTerm2 or Sixel protocol, falling back to half blocks. Reading place, bookmarks, highlights and drawings are saved in `~/.local/share/leaf/leaf.db`. Local files reload when they change.

## Fonts

Leaf uses your terminal font by default. In Rex, choose **Leaf: Reader Font…**
from the command palette and search the installed font families. Rex opens a
Leaf picker when its palette picker is unavailable or the reader is on a
remote host. From any terminal, use the same setting:

```sh
leaf font list
leaf font select "IBM Plex Serif"
leaf font select ibm-plex-serif
leaf font reset
leaf font --pick
```

The list marks your current choice, and it is saved for documents you open later on the same machine. `leaf font --pick` searches the fonts in the terminal and shows each one in open readers as you move to it. `enter` keeps it and `esc` puts the old one back. Open readers check for changes four times a second. Custom
fonts work in the reflowable reader when the terminal supports direct Kitty
graphics, including Rex and Ghostty. If the graphics or selected font are
unavailable, Leaf uses the terminal font. Code blocks and tables use the reader
font with each character in its terminal column, so their columns still line
up. Paragraphs with inline equations and original-layout pages keep their own
layout.

## 3D models

Run `leaf open model.glb` in a Kitty graphics terminal such as Ghostty or kitty outside tmux. It works on Linux and macOS 13 or later. On macOS, the same command also works in a local Rex pane, and Rex lists models under **Leaf: Open Document…**. Drag or use the arrow keys to orbit, shift-drag to pan, and scroll or press `+` / `-` to zoom. Press `0` to fit the model, `w` to toggle wireframe, and `esc` to return to the shell.

The bundled Assimp importer reads GLB, glTF, FBX, OBJ, STL, PLY, 3MF, and [other formats](https://github.com/assimp/assimp/blob/v6.0.6/doc/Fileformats.md). Linux draws static triangle meshes with material colors and base-color textures in software. On macOS, Leaf also uses the system importers for formats such as USDZ, Alembic, and SceneKit files. Keep textures and other sidecar files with the model. Use `leaf open --model FILE` for ambiguous or extensionless files.
