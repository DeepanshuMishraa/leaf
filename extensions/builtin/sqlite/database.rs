//! The table, view and result types shared by the database viewer. SQLite
//! reads a fresh snapshot on each load so it can follow external commits.

use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::config::DbConfig;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::limits::Limit;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, Params};

use crate::sheet::Sheet;

pub const PAGE: usize = 200;
pub const SQL_BYTES: usize = 32 * 1024;
const TIMEOUT: Duration = Duration::from_secs(3);

pub fn has_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "db" | "db3" | "sqlite" | "sqlite3"
            )
        })
}

pub fn recognizes(path: &Path) -> bool {
    has_extension(path)
        || path.is_file() && {
            let mut header = [0; 16];
            File::open(path)
                .and_then(|mut file| file.read_exact(&mut header))
                .is_ok()
                && &header == b"SQLite format 3\0"
        }
}

#[derive(Debug, thiserror::Error)]
pub enum Failed {
    #[error("SQLite interrupted the query after {0} seconds.")]
    Timeout(u64),
    #[error("Enter one read-only SQL statement that returns rows.")]
    NoRows,
    #[error("Use one read-only SQL statement. SQLite refused this operation.")]
    ReadOnly,
    #[error("SQLite needs a value for each SQL parameter. Use literal values in this query.")]
    Parameters,
    #[error("Use a PostgreSQL URL such as postgres://user@host/database.")]
    PostgresUrl,
    #[error(
        "Unsupported PostgreSQL sslmode. Use require or verify-full for TLS, or disable for a trusted local connection."
    )]
    PostgresTlsMode,
    #[error("Could not load the PostgreSQL CA certificate. Check sslrootcert or PGSSLROOTCERT.")]
    PostgresCertificate,
    #[error("Could not connect to PostgreSQL. Check the host, port and TLS certificate.")]
    PostgresConnection,
    #[error(
        "PostgreSQL refused authentication. Check the user and the password in the URL or PGPASSWORD."
    )]
    PostgresAuthentication,
    #[error("PostgreSQL could not find the database named in the URL.")]
    PostgresDatabase,
    #[error("The PostgreSQL request timed out.")]
    PostgresTimeout,
    #[error("{0}")]
    PostgresQuery(String),
    #[error("Could not start the database worker ({0}).")]
    Worker(std::io::Error),
    #[error("{0}")]
    Sqlite(#[from] rusqlite::Error),
}

impl Failed {
    pub fn busy(&self) -> bool {
        matches!(
            self,
            Self::Sqlite(error)
            if matches!(error.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked))
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    pub schema: Option<String>,
    pub name: String,
    pub view: bool,
}

impl Table {
    pub fn key(&self) -> String {
        if self.schema.is_some() {
            self.reference()
        } else {
            self.name.clone()
        }
    }

    pub fn reference(&self) -> String {
        let name = identifier(&self.name);
        match &self.schema {
            Some(schema) => format!("{}.{name}", identifier(schema)),
            None => name,
        }
    }

    pub fn label(&self) -> String {
        match &self.schema {
            Some(schema) => format!("{schema}.{}", self.name),
            None => self.name.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    Rows { table: Option<String>, page: usize },
    Columns(String),
    Sql(String),
}

impl View {
    pub fn rows(table: Option<String>) -> Self {
        Self::Rows { table, page: 0 }
    }

    pub fn resolve(&mut self, tables: &[Table]) {
        if matches!(self, View::Rows { table: None, .. })
            || self
                .table()
                .is_some_and(|key| !tables.iter().any(|table| table.key() == key))
        {
            *self = View::rows(tables.first().map(Table::key));
        }
    }

    pub fn table(&self) -> Option<&str> {
        match self {
            Self::Rows { table, .. } => table.as_deref(),
            Self::Columns(table) => Some(table),
            Self::Sql(_) => None,
        }
    }
}

pub struct ResultGrid {
    pub sheet: Sheet,
    pub more: bool,
    pub elapsed: Duration,
}

impl ResultGrid {
    pub fn new(rows: Vec<Vec<String>>, offset: usize, more: bool, elapsed: Duration) -> Self {
        Self {
            sheet: Sheet {
                name: String::new(),
                origin: (offset, 0),
                rows,
                formulas: Default::default(),
            },
            more,
            elapsed,
        }
    }
}

pub struct Snapshot {
    pub tables: Vec<Table>,
    pub view: View,
    pub grid: Result<Option<ResultGrid>, Failed>,
}

pub fn identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub fn load(path: &Path, mut view: View) -> Result<Snapshot, Failed> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_millis(300))?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER, false)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)?;
    db.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, SQL_BYTES as i32)?;
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, 16 * 1024 * 1024)?;
    // Keep the table list and displayed rows on the same version of the file.
    let snapshot = db.unchecked_transaction()?;
    let start = Instant::now();
    db.progress_handler(2_000, Some(move || start.elapsed() >= TIMEOUT))?;
    let tables = catalog(&db).map_err(translate)?;
    view.resolve(&tables);

    let grid = match &mut view {
        View::Rows { table: Some(table), page } => {
            let sql = format!("SELECT * FROM main.{} LIMIT ?1 OFFSET ?2", identifier(table));
            let run = |page: usize| {
                let offset = page.saturating_mul(PAGE);
                query(&db, &sql, [(PAGE + 1) as i64, offset as i64], offset, PAGE)
            };
            match run(*page) {
                Ok(grid) if *page > 0 && grid.sheet.rows.len() == 1 => {
                    *page = 0;
                    run(0).map(Some)
                }
                other => other.map(Some),
            }
        }
        View::Rows { table: None, .. } => Ok(None),
        View::Columns(table) => query(
            &db,
            "SELECT name AS column_name, type AS declared_type, \"notnull\" AS not_null,
                    dflt_value AS default_value, pk AS primary_key_order,
                    CASE hidden WHEN 1 THEN 'hidden' WHEN 2 THEN 'virtual' WHEN 3 THEN 'stored' ELSE '' END AS generated
             FROM pragma_table_xinfo(?1, 'main')",
            [table.as_str()],
            0,
            2000,
        ).map(Some),
        View::Sql(sql) => {
            db.authorizer(Some(authorize))?;
            let grid = query(&db, sql, [], 0, PAGE);
            db.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)?;
            grid.map(Some)
        }
    };
    drop(snapshot);
    Ok(Snapshot { tables, view, grid })
}

fn catalog(db: &Connection) -> rusqlite::Result<Vec<Table>> {
    let mut statement = db.prepare(
        "SELECT name, type FROM pragma_table_list
         WHERE schema = 'main' AND type IN ('table', 'view', 'virtual')
           AND name NOT GLOB 'sqlite_*'
         ORDER BY type = 'view', name COLLATE NOCASE, name",
    )?;
    statement
        .query_map([], |row| {
            Ok(Table {
                schema: None,
                name: row.get(0)?,
                view: row.get_ref(1)?.as_str()? == "view",
            })
        })?
        .collect()
}

fn authorize(context: AuthContext<'_>) -> Authorization {
    match context.action {
        AuthAction::Select | AuthAction::Recursive | AuthAction::Read { .. } => {
            Authorization::Allow
        }
        AuthAction::Function { function_name }
            if !["load_extension", "readfile", "writefile", "fts3_tokenizer"]
                .iter()
                .any(|name| function_name.eq_ignore_ascii_case(name)) =>
        {
            Authorization::Allow
        }
        _ => Authorization::Deny,
    }
}

fn translate(error: rusqlite::Error) -> Failed {
    match error.sqlite_error_code() {
        Some(rusqlite::ErrorCode::OperationInterrupted) => Failed::Timeout(TIMEOUT.as_secs()),
        Some(
            rusqlite::ErrorCode::AuthorizationForStatementDenied | rusqlite::ErrorCode::ReadOnly,
        ) => Failed::ReadOnly,
        _ => Failed::Sqlite(error),
    }
}

fn query(
    db: &Connection,
    sql: &str,
    parameters: impl Params,
    offset: usize,
    limit: usize,
) -> Result<ResultGrid, Failed> {
    let start = Instant::now();
    let mut statement = db.prepare(sql).map_err(translate)?;
    if !statement.readonly() {
        return Err(Failed::ReadOnly);
    }
    let columns = statement.column_count();
    if columns == 0 {
        return Err(Failed::NoRows);
    }
    let names: Vec<_> = statement
        .column_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    // Bound the text retained even for unusually wide projections.
    let cell_bytes = cell_budget(columns);
    let mut records = statement.query(parameters).map_err(|error| {
        if matches!(error, rusqlite::Error::InvalidParameterCount(..)) {
            Failed::Parameters
        } else {
            translate(error)
        }
    })?;
    let mut rows = vec![names];
    while rows.len() <= limit {
        let Some(record) = records.next().map_err(translate)? else {
            break;
        };
        rows.push(
            (0..columns)
                .map(|column| record.get_ref(column).map(|value| text(value, cell_bytes)))
                .collect::<rusqlite::Result<_>>()?,
        );
    }
    let more = rows.len() > limit && records.next().map_err(translate)?.is_some();
    Ok(ResultGrid::new(rows, offset, more, start.elapsed()))
}

pub fn cell_budget(columns: usize) -> usize {
    (32_768 / columns.max(1)).clamp(16, 4096)
}

pub fn preview(bytes: &[u8], limit: usize) -> String {
    let end = bytes.len().min(limit);
    let end = if end == bytes.len() {
        end
    } else {
        (0..=end)
            .rev()
            .take(4)
            .find(|&i| bytes[i] & 0xc0 != 0x80)
            .unwrap_or(end)
    };
    let mut output = String::from_utf8_lossy(&bytes[..end]).into_owned();
    if end < bytes.len() {
        output.push('…');
    }
    output
}

fn text(value: ValueRef<'_>, limit: usize) -> String {
    match value {
        ValueRef::Null => "NULL".into(),
        ValueRef::Integer(number) => number.to_string(),
        ValueRef::Real(number) => number.to_string(),
        ValueRef::Blob(bytes) => format!("‹{} B blob›", bytes.len()),
        ValueRef::Text(bytes) => preview(bytes, limit),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    database: Option<FileStamp>,
    wal: Option<FileStamp>,
}

impl Stamp {
    pub fn read(path: &Path) -> Self {
        let resolved = path.canonicalize().ok();
        let mut suffix = OsString::from(resolved.as_deref().unwrap_or(path));
        suffix.push("-wal");
        Self {
            database: FileStamp::read(path),
            wal: FileStamp::read(&PathBuf::from(suffix)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    inode: u64,
    size: u64,
    modified: std::time::SystemTime,
}

impl FileStamp {
    fn read(path: &Path) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;

        let meta = path.metadata().ok()?;
        Some(Self {
            #[cfg(unix)]
            inode: meta.ino(),
            #[cfg(not(unix))]
            inode: 0,
            size: meta.len(),
            modified: meta.modified().ok()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> (Self, Connection) {
            let path = std::env::temp_dir().join(format!("leaf-db-{name}-{}", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let db = Connection::open(&path).unwrap();
            (Self(path), db)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn recognizes_sqlite_by_header_and_lists_tables_and_views() {
        let (file, db) = Fixture::new("catalog");
        db.execute_batch(
            r#"
            CREATE TABLE "a""b" (id INTEGER PRIMARY KEY, name TEXT DEFAULT 'leaf');
            INSERT INTO "a""b" VALUES (1, 'one'), (2, NULL);
            CREATE VIEW sample AS SELECT * FROM "a""b";
            "#,
        )
        .unwrap();

        assert!(recognizes(&file.0));
        assert!(has_extension(Path::new("data.DB3")));
        assert!(!has_extension(Path::new("data.duckdb")));
        let rows = load(&file.0, View::rows(None)).unwrap();
        assert_eq!(
            rows.tables
                .iter()
                .map(|t| (&*t.name, t.view))
                .collect::<Vec<_>>(),
            [("a\"b", false), ("sample", true)]
        );
        assert_eq!(rows.grid.unwrap().unwrap().sheet.rows[2], ["2", "NULL"]);
        let columns = load(&file.0, View::Columns("a\"b".into()))
            .unwrap()
            .grid
            .unwrap()
            .unwrap()
            .sheet
            .rows;
        assert_eq!(&columns[1][..2], ["id", "INTEGER"]);
        assert_eq!(columns[2][3], "'leaf'");
    }

    #[test]
    fn row_batches_and_query_limits_have_an_extra_row_only_as_a_signal() {
        let (file, db) = Fixture::new("pages");
        db.execute_batch(
            "CREATE TABLE items(id INTEGER PRIMARY KEY);
             WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n < 205)
             INSERT INTO items SELECT n FROM seq;",
        )
        .unwrap();
        let first = load(&file.0, View::rows(None))
            .unwrap()
            .grid
            .unwrap()
            .unwrap();
        assert_eq!(first.sheet.rows.len(), PAGE + 1);
        assert!(first.more);
        let second = load(
            &file.0,
            View::Rows {
                table: Some("items".into()),
                page: 1,
            },
        )
        .unwrap()
        .grid
        .unwrap()
        .unwrap();
        assert_eq!(second.sheet.origin.0, PAGE);
        assert_eq!(second.sheet.rows[1], ["201"]);
        assert!(!second.more);
        let query = load(
            &file.0,
            View::Sql("SELECT * FROM items ORDER BY id DESC; -- latest first".into()),
        )
        .unwrap()
        .grid
        .unwrap()
        .unwrap();
        assert!(query.more);
        assert_eq!(query.sheet.rows[1], ["205"]);
    }

    #[test]
    fn the_query_drawer_only_runs_single_read_only_statements() {
        let (file, db) = Fixture::new("read-only");
        db.execute_batch("CREATE TABLE items(id); INSERT INTO items VALUES (1);")
            .unwrap();
        for sql in [
            "UPDATE items SET id = 2 RETURNING id",
            "ATTACH ':memory:' AS other",
            "PRAGMA writable_schema = ON",
            "SELECT load_extension('anything')",
            "SELECT 1; SELECT 2",
            "SELECT ?1",
        ] {
            assert!(
                load(&file.0, View::Sql(sql.into())).unwrap().grid.is_err(),
                "{sql}"
            );
        }
        let query = load(
            &file.0,
            View::Sql("WITH items AS (SELECT 1 AS id) SELECT * FROM items".into()),
        )
        .unwrap()
        .grid
        .unwrap()
        .unwrap();
        assert_eq!(query.sheet.rows[1], ["1"]);
        assert_eq!(
            db.query_row("SELECT id FROM items", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn a_wal_commit_changes_the_stamp_and_the_next_read_sees_it() {
        let (file, db) = Fixture::new("wal");
        db.execute_batch(
            "PRAGMA journal_mode = WAL; CREATE TABLE items(id); INSERT INTO items VALUES (1);",
        )
        .unwrap();
        let stamp = Stamp::read(&file.0);
        db.execute_batch("INSERT INTO items VALUES (2);").unwrap();
        assert_ne!(Stamp::read(&file.0), stamp);
        let rows = load(&file.0, View::rows(None))
            .unwrap()
            .grid
            .unwrap()
            .unwrap()
            .sheet
            .rows;
        assert_eq!(rows[2], ["2"]);
    }
}
