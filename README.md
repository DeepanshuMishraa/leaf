<div align="center">

<img src="site/public/apple-touch-icon.png" alt="leaf" width="112" height="112">

# leaf

Read PDFs, Markdown, office files and web articles in the terminal, review diffs and pull requests, sketch on a whiteboard, and review your coding agent's plans.

<a href="https://leaf.dipxsy.app/sponsor"><img src="https://img.shields.io/badge/Sponsor-%E2%9D%A4-db61a2?style=for-the-badge&logo=githubsponsors&logoColor=white" alt="Sponsor"></a>
<a href="https://leaf.dipxsy.app"><img src="https://img.shields.io/badge/Website-leaf.dipxsy.app-2f7d4f?style=for-the-badge&logo=googlechrome&logoColor=white" alt="Website"></a>
<a href="https://x.com/dipxsyy"><img src="https://img.shields.io/badge/@dipxsyy-000000?style=for-the-badge&logo=x&logoColor=white" alt="@dipxsyy on X"></a>

</div>

## Install

```sh
curl -fsSL https://leaf.dipxsy.app | sh          # macOS or Linux
brew install deepanshumishraa/tap/leaf           # Homebrew
irm https://leaf.dipxsy.app/install.ps1 | iex    # Windows, in PowerShell
cargo install leaf-reader --locked --git https://github.com/DeepanshuMishraa/leaf  # from source
```

`leaf upgrade` updates in place. See [Install](docs/install.md) for requirements, install profiles and building on Windows.

## What it does

```sh
leaf open paper.pdf          # PDF, EPUB, Markdown, Office files, pictures, CSV, web pages
leaf docs neovim keymaps     # a library or tool's manual
leaf play song.mp3           # audio files, or words to search YouTube Music
leaf open data.db            # SQLite files and PostgreSQL URLs
leaf git                     # a Git workspace with staging, history and rebases
leaf diff --branch           # review a diff and send comments to your agent
leaf pr 12                   # pull requests and issues on GitHub, GitLab and Forgejo
leaf board                   # an Excalidraw-compatible whiteboard
leaf design hero.leaf        # a canvas for your agent's HTML designs (macOS)
leaf plan plan.md            # review your agent's plan
leaf rex install             # add leaf to Rex's command palette
leaf browser                 # a browser in a pane
leaf open --browser doc.pdf  # a PDF or HTML file with its page layout, in the browser
leaf sim open                # an iOS or Android simulator in a pane (macOS)
```

Press `?` in any view to see its keys. Run `leaf --help` for every command.

## Documentation

- [Install](docs/install.md) and [Extensions](docs/extensions.md)
- [Reading](docs/reading.md), [Documentation](docs/documentation.md), [Audio](docs/audio.md) and [Databases](docs/databases.md)
- [Git workspace](docs/git.md), [Diffs](docs/diffs.md) and [Pull requests and issues](docs/pull-requests.md)
- [Whiteboard](docs/whiteboard.md) and [Design canvas](docs/design.md)
- [Agents](docs/agents.md): choose an agent and review its plans and changes
- [Rex](docs/rex.md), [Browser](docs/browser.md) and [Simulator](docs/simulator.md)
- [Configuration](docs/configuration.md)
- [Development](docs/development.md)
