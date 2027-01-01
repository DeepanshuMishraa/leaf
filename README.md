<div align="center">

<img src="site/public/apple-touch-icon.png" alt="leaf" width="112" height="112">

# leaf

<a href="https://neon.com"><img src="https://img.shields.io/badge/Sponsored_by_Neon-000000?style=for-the-badge&logo=data:image/svg%2Bxml;base64,PHN2ZyB3aWR0aD0iNjQiIGhlaWdodD0iNjQiIHZpZXdCb3g9IjAgMCA2NCA2NCIgZmlsbD0ibm9uZSIgeG1sbnM9Imh0dHA6Ly93d3cudzMub3JnLzIwMDAvc3ZnIj4KPHBhdGggZD0iTTYzIDAuMDE3NzkwOVY2My41NTI2TDM4LjQxNzggNDIuMjUwMVY2My41NTI2SDBWMEw2MyAwLjAxNzc5MDlaTTcuNzIyNTEgNTUuODM4OUgzMC42OTUzVjI1LjMyMzhMNTUuMjc3OSA0Ny4wNDc2VjcuNzI5MjJMNy43MjI1MSA3LjcxNTU5VjU1LjgzODlaIiBmaWxsPSIjMzRENTlBIi8%2BCjwvc3ZnPgo%3D" alt="Sponsored by Neon"></a>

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
leaf rex install             # add Leaf blocks and palette actions to Rex
leaf browser                 # a browser in a pane
leaf open --browser doc.pdf  # a PDF or HTML file with its page layout, in the browser
leaf sim open                # an iOS or Android simulator in a pane (macOS)
```

Press `?` in any view to see its keys. Run `leaf --help` for every command.

## Connect a Neon database to Leaf

Leaf opens a [Neon](https://neon.com) database in the same viewer as other PostgreSQL databases. It needs the `postgres` extension, which the Standard install includes. On a Reader or Custom install, run `leaf extension install postgres` first.

1. In the Neon Console, open your project and click **Connect**. Pick the branch, database and role, then copy the connection string. It looks like this, with your own role, password and host:

   ```
   postgresql://alex:AbC123dEf@ep-cool-darkness-a1b2c3d4-pooler.us-east-2.aws.neon.tech/neondb?sslmode=require&channel_binding=require
   ```

2. Put the string in `DATABASE_URL` and open it. `read -rs` reads what you paste without showing it, so the password stays out of your shell history and the process list:

   ```sh
   read -rs DATABASE_URL && export DATABASE_URL   # paste the string, then press Enter
   leaf open --database-url
   ```

   `leaf open 'postgresql://…'` also works, but it saves the password in your shell history.

3. The viewer opens with your database name at the top of the sidebar and your tables under Tables. Pick a table to see its rows. Press `x` to open the SQL drawer with a query for that table, and `ctrl+r` to run it. Queries run read-only.

Keep `sslmode=require` and `channel_binding=require` as Neon gives them. Neon accepts only encrypted connections, so don't use `sslmode=disable`. Leaf always checks Neon's certificate and hostname against your system's trusted certificates, so you don't need `sslrootcert`.

If Leaf says `Could not connect to PostgreSQL`, check the host and your network. If it says `PostgreSQL refused authentication`, copy the string from Neon again.

The connection string holds your password. Don't commit it, paste it into issues or chat, or share screenshots of it. If it leaks, reset the role's password in Neon. See [Databases](docs/databases.md) for the viewer's keys.

## Documentation

- [Install](docs/install.md) and [Extensions](docs/extensions.md)
- [Reading](docs/reading.md), [Documentation](docs/documentation.md), [Audio](docs/audio.md) and [Databases](docs/databases.md)
- [Git workspace](docs/git.md), [Diffs](docs/diffs.md) and [Pull requests and issues](docs/pull-requests.md)
- [Whiteboard](docs/whiteboard.md) and [Design canvas](docs/design.md)
- [Agents](docs/agents.md): choose an agent and review its plans and changes
- [Rex](docs/rex.md), [Browser](docs/browser.md) and [Simulator](docs/simulator.md)
- [Configuration](docs/configuration.md)
- [Development](docs/development.md)
