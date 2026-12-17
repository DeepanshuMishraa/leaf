# Design canvas

```sh
leaf design new hero.leaf     # tokens and two starter artboards
leaf design hero.leaf         # open the canvas (macOS)
```

Your agent writes designs as `.leaf` files: plain HTML and CSS, with design tokens in `<style data-leaf-tokens>` and each screen in a `<leaf-artboard id="…" width="…">`. Artboards with the same `group` sit in one row, so several takes line up side by side. `leaf design` opens them on a canvas pane, beside the agent when the agent runs it. The canvas reloads when the file changes.

Scroll to zoom at the pointer, drag to pan, `+` and `-` to zoom, `0` to fit everything and `]` to step through artboards. Click a layer to inspect its size, spacing, colors and the tokens behind them; `i` shows its CSS rules. `esc` selects the parent, `enter` the first child and `tab` the next sibling. `c` opens a comment box on the selected layer: `enter` saves, `shift+enter` or `alt+enter` starts a new line and `esc` cancels. `S` sends every new comment to the agent in one message, with each layer's selector, HTML and styles. `?` lists every key.

The title, zoom, layer details, comment box and messages are terminal text, in your terminal's font and theme. The canvas is see-through: the terminal's own background shows behind the artboards.

`leaf design check` lists artboards, tokens and problems, `leaf design tree` outlines an artboard's layers, `leaf design comments` prints the comments, and `leaf design shot` saves artboards as PNG (macOS). Scripts in a design don't run.
