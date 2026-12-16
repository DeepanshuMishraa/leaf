# Databases

## SQLite

Open a local SQLite file with `leaf data.db` or `leaf open data.sqlite3`. The sidebar groups regular tables under Tables and saved queries under Views. Press `t` or click **Hide sidebar** to collapse it. Press `Tab` to switch focus between the sidebar and grid. In a narrow pane, `t` opens a full-width list. Use `[` and `]` to switch tables, and `i` to inspect column types, defaults and primary keys. Browse 200 rows at a time with `-` and `+`. Use `/` to find text in the current batch and `y` to copy the selected cells.

Press `x` to open the SQL drawer. The first draft starts with a query for the current table, and `X` starts a fresh one. `ctrl+o` inserts the selected grid column's name. As you type, the drawer suggests SQL keywords, table names after `FROM` and `JOIN`, and the columns of tables you have opened. Press `tab` or `enter` to insert a suggestion, `up` and `down` to pick another, and `esc` to close the list. `ctrl+r` runs one read-only SQL statement and shows up to 200 result rows in the same grid. `esc` returns to the table. The current view refreshes as other programs commit changes. Press `L` to pause live refresh or `r` to refresh on demand. Rebind viewer actions and grid navigation under `[keys.db]`. Rebind text controls such as Enter and Backspace under `[keys.db_input]`. Run `leaf config keys` to see the defaults, or press `?` in the viewer to see your active bindings.

Try [bookshop.db](../examples/bookshop.db) or [transit.sqlite3](../examples/transit.sqlite3). The [database tour](../examples/database-tour.md) has keys to try, join and aggregation queries, and a live refresh demo.

## PostgreSQL

Open a PostgreSQL URL with `leaf open 'postgresql://reader@db.example.com/catalog'`. Use `postgres://` or `postgresql://`. A password in the URL takes precedence over `PGPASSWORD`. Percent-encode characters such as `@` in a URL password. To keep the entire URL out of command arguments, set `DATABASE_URL` and run `leaf open --database-url`.

The connection verifies the TLS certificate and hostname by default. Use `sslrootcert=/path/to/ca.pem` in the URL or set `PGSSLROOTCERT` for a private CA. Use `sslmode=disable` for a trusted local connection. Use a read-only database role for shared or production databases.

PostgreSQL uses the same grid and SQL drawer. Leaf reuses the connection as you switch tables or move between 200-row batches. Press `r` to refresh the schema and active view, or `L` to turn on polling every five seconds. Remote polling starts paused.
