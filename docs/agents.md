# Agents

## Choose an agent for questions

Run `leaf agents` or **Leaf: Choose Agent…** in Rex. **Any agent pane**
finds an open agent automatically, including Antigravity (`agy`).

Add other CLIs by executable name in `~/.config/leaf/config.toml`. For example,
add this if `fx` on your machine is the coding agent.

```toml
[[agents]]
name = "fx"
start = ["fx", "{prompt}"]
```

Leaf detects configured agents in open Rex, tmux and Herdr panes. The picker
looks up the executable in `start` when configured and uses `name` for entries
without `start`. In Rex, if a selected agent has no open pane, Leaf can run
its `start` command in a new split. The first item is the
executable. Leaf replaces `{prompt}` in the remaining arguments with the
question and its context, keeping each argument intact. Leave out `start`
to send only to an open pane for a custom agent. A built-in such as `agy`
keeps its launch command unless you supply a new `start` command.

## Margin: review your agent's plans and changes

The [coding agent review guide](https://leaf.dipxsy.app/review-coding-agent-plans) walks through setting up plan hooks, sending a verdict and reviewing the resulting Git diff.

```sh
leaf agent setup           # install skills and plan hooks for agents found here
leaf plan plan.md
leaf review --branch
```

Your agent hands you a plan or a diff, you leave notes on lines, blocks or files, and `S` sends one review back as its next message. In `leaf plan`, Mermaid diagrams are drawn in place: `c` on a diagram comments on its source lines, `m` switches them to their source to comment on single lines, and `o` opens one in the reader to zoom. Hooks are installed for Claude Code, Codex, Cursor, Grok Build, Antigravity and Pi; OpenCode uses the skills. When an agent opens a review it appears in a pane beside it (needs Rex, tmux or Herdr).
