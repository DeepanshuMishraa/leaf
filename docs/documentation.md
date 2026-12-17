# Documentation

```sh
leaf docs neovim
leaf docs neovim keymaps
leaf docs axum http handler
leaf docs react useEffect
leaf docs https://neovim.io/doc/user/lua-guide/#lua-guide-mappings
```

`leaf docs` works from any folder, including `~`. It opens the publisher's page in Leaf's reader. In Rex, tmux and Herdr, it opens a pane on the right. Run `leaf docs --here neovim` to stay in this pane. Without a terminal, `--here` prints the matching source links. If several projects share a name, use `↑` and `↓` to choose one, `enter` to open it or `esc` to cancel.

In Rex, press `cmd+shift+p` (`ctrl+shift+p` on Windows) and choose **Leaf: Open Docs…**. Type `neovim`, `axum http handler` or a URL and press `enter`. If Rex can't show the prompt, Leaf asks in the new pane.

Press `F` to search the manual's topics, or `f` to find text on the open page. Click a link on the same site to read it in Leaf. `H` and `L` go back and forward. Drag over a passage and press `@`. Type a question such as “Why would I use `vim.keymap.set` here?” and press `enter`. Your agent gets the selection, the surrounding lines and the source link. Run `leaf agents` to choose the agent.

Leaf looks up names in the [DevDocs](https://devdocs.io/) catalog, npm, PyPI, crates.io, Debian's command manuals and GitHub. You can name a repository as `owner/repo`. Leaf doesn't read your project's dependencies or choose a version from them. Topic coverage depends on the manual's index and links. If a name isn't listed, pass an HTTP or HTTPS link to the page, Markdown file or PDF. Pages that require JavaScript or a login may need `leaf browser <url>` instead.
