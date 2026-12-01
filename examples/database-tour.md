# Try Leaf's database viewer

Both databases contain fictional data. Open them from the repository root.

```sh
leaf open examples/bookshop.db
leaf open examples/transit.sqlite3
```

If you built Leaf in this checkout, use `cargo run -- open examples/bookshop.db`.

| File | Tables | Views to try |
| --- | --- | --- |
| `bookshop.db` | 960 books, 84 authors, 1,200 orders and 3,000 order items | `low_stock`, `daily_sales` |
| `transit.sqlite3` | 16 routes, 96 stops, 1,536 trips and 10,752 stop times | `delayed_stops`, `route_daily_ridership` |

## Browse first

- Press `]` once after opening either file to land on its big table, `books` or `stop_times`. Use `+` and `-` for the next and previous 200 rows. Click a table or press `Tab` to focus the sidebar, move with the arrow keys, and press `Enter`. Use `t` to collapse or reopen the sidebar. In a narrow pane, `t` opens a full-width list.
- Move right across the columns. The top line above the headers shows the selected value. Try `description` in `books`, which includes long and multiline text. Use `/` to find text in the current batch and `n` to repeat.
- Press `i` for column types, defaults and primary keys. In `stop_times`, look for the composite primary key and the stored generated column `delay_seconds`. Press `i` again to return to the rows.
- Hold `Shift` with the arrow keys to select a range, then press `y` to copy it as TSV. Press `?` for the full key list.

## Run a query

Press `X` to start a fresh draft. It starts with a query for the current table. To try the queries below, clear the draft with `Ctrl+U`, paste one query, and press `Ctrl+R`. Press `x` to reopen the last draft or `Esc` to return to the table from the results.

In the bookshop database, join the catalog to authors and look for books that need restocking.

```sql
SELECT b.title, a.name AS author, b.genre, b.stock,
       ROUND(b.price_cents / 100.0, 2) AS price
FROM books AS b
JOIN authors AS a ON a.id = b.author_id
WHERE b.stock < 5
ORDER BY b.stock, b.title
LIMIT 25;
```

In the transit database, compare delay frequency across routes using a view.

```sql
SELECT route, COUNT(*) AS delayed_arrivals,
       ROUND(AVG(delay_seconds) / 60.0, 1) AS avg_minutes,
       SUM(boardings) AS boardings
FROM delayed_stops
GROUP BY route
ORDER BY delayed_arrivals DESC, route;
```

To see the result cap, run `SELECT * FROM stop_times ORDER BY trip_id, stop_sequence;`. Leaf shows the first 200 rows and marks the count as `200+`.

## Watch a database change

Make a copy so you can repeat the demo. Open `books` in the copy with Leaf. Run the SQLite command from a second terminal and look at the first row and its `stock` column. Use `L` to pause or resume, and `r` to refresh on demand.

```sh
demo="$(mktemp -d)/bookshop.db"
cp examples/bookshop.db "$demo"
echo "$demo"
```

Use the printed path in both terminals.

```sh
leaf open /path/to/bookshop.db
sqlite3 /path/to/bookshop.db 'UPDATE books SET stock = stock + 100 WHERE id = 1;'
```
