# Whiteboard

```sh
leaf board [file.excalidraw]
```

An Excalidraw-compatible board in the terminal. `@` asks your agent, which draws by editing the file; its changes appear live. `E` exports SVG and PNG. In Rex, **Leaf: Open Whiteboard** in the command palette starts one in the pane's folder.

If the file changes on disk while you edit, leaf keeps that file and switches to a separate `.excalidraw` draft beside it. The footer names the draft, and leaf prints its path when you quit. If the draft can't be written, make the board's folder writable and press `q` to retry and quit.
