//! A persistent PostgreSQL session for the database viewer. Browse requests
//! fetch a bounded batch, and custom SQL uses a cursor inside a read-only
//! transaction so the server only sends the rows Leaf can show.

use std::ffi::OsString;
use std::pin::pin;
use std::time::{Duration, Instant};

use futures_util::TryStreamExt;
use rustls::pki_types::{CertificateDer, pem::PemObject};
use rustls::{ClientConfig, RootCertStore};
use tokio_postgres::config::SslMode;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, Config, SimpleQueryMessage};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::database::{self, Failed, PAGE, ResultGrid, Snapshot, Table, View};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const BEGIN: &str = "BEGIN READ ONLY; SET LOCAL statement_timeout = '5s';";

pub fn recognizes(target: &str) -> bool {
    target.starts_with("postgresql://") || target.starts_with("postgres://")
}

pub struct Target {
    config: Config,
    root: Option<OsString>,
}

impl Target {
    pub fn parse(uri: &str) -> Result<Self, Failed> {
        Self::parse_with_env(
            uri,
            std::env::var_os("PGPASSWORD"),
            std::env::var("PGSSLMODE").ok().as_deref(),
            std::env::var_os("PGSSLROOTCERT"),
        )
    }

    fn parse_with_env(
        uri: &str,
        password: Option<OsString>,
        ssl_mode: Option<&str>,
        mut root: Option<OsString>,
    ) -> Result<Self, Failed> {
        let mut url = url::Url::parse(uri).map_err(|_| Failed::PostgresUrl)?;
        if !recognizes(uri) || url.fragment().is_some() {
            return Err(Failed::PostgresUrl);
        }
        let mut ssl = ssl_mode.unwrap_or("require").to_owned();
        let options = url
            .query()
            .unwrap_or_default()
            .split('&')
            .filter(|part| {
                let Some((key, value)) = url::form_urlencoded::parse(part.as_bytes()).next() else {
                    return false;
                };
                match key.as_ref() {
                    "sslmode" => {
                        ssl = value.into_owned();
                        false
                    }
                    "sslrootcert" => {
                        root = Some(value.into_owned().into());
                        false
                    }
                    _ => true,
                }
            })
            .collect::<Vec<_>>()
            .join("&");
        url.set_query((!options.is_empty()).then_some(&options));
        let mut config: Config = url.as_str().parse().map_err(|_| Failed::PostgresUrl)?;
        if config.get_password().is_none()
            && let Some(password) = password
        {
            config.password(password.as_encoded_bytes());
        }
        config.ssl_mode(match ssl.as_str() {
            "disable" => SslMode::Disable,
            "prefer" | "require" | "verify-ca" | "verify-full" => SslMode::Require,
            _ => return Err(Failed::PostgresTlsMode),
        });
        if config.get_connect_timeout().is_none() {
            config.connect_timeout(CONNECT_TIMEOUT);
        }
        config.application_name("leaf");
        Ok(Self { config, root })
    }

    pub fn title(&self) -> String {
        self.config.get_dbname().unwrap_or("PostgreSQL").to_owned()
    }

    fn tls(&self) -> Result<MakeRustlsConnect, Failed> {
        let mut roots = RootCertStore::empty();
        if self.config.get_ssl_mode() != SslMode::Disable {
            if let Some(path) = self.root.as_deref().filter(|path| *path != "system") {
                let certs =
                    CertificateDer::pem_file_iter(path).map_err(|_| Failed::PostgresCertificate)?;
                let mut added = false;
                for cert in certs {
                    roots
                        .add(cert.map_err(|_| Failed::PostgresCertificate)?)
                        .map_err(|_| Failed::PostgresCertificate)?;
                    added = true;
                }
                if !added {
                    return Err(Failed::PostgresCertificate);
                }
            } else {
                roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
            }
        }
        let tls =
            ClientConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
                .with_safe_default_protocol_versions()
                .map_err(|_| Failed::PostgresCertificate)?
                .with_root_certificates(roots)
                .with_no_client_auth();
        Ok(MakeRustlsConnect::new(tls))
    }
}

struct Relation {
    table: Table,
    oid: u32,
    order: Vec<String>,
}

pub struct Session {
    runtime: tokio::runtime::Runtime,
    target: Target,
    client: Option<Client>,
    relations: Vec<Relation>,
}

impl Session {
    pub fn new(target: Target) -> Result<Self, Failed> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(Failed::Worker)?;
        Ok(Self {
            runtime,
            target,
            client: None,
            relations: Vec::new(),
        })
    }

    pub fn load(&mut self, view: View, refresh: bool) -> Result<Snapshot, Failed> {
        let request = async {
            if self.client.as_ref().is_none_or(Client::is_closed) {
                let (client, connection) = self
                    .target
                    .config
                    .connect(self.target.tls()?)
                    .await
                    .map_err(connect_error)?;
                tokio::spawn(async move {
                    let _ = connection.await;
                });
                self.client = Some(client);
                self.relations.clear();
            }
            // The cached catalog keeps page changes and table navigation to
            // one request. Refresh and reconnect also reload the table list.
            let client = self.client.as_ref().ok_or(Failed::PostgresConnection)?;
            if refresh || self.relations.is_empty() {
                self.relations = catalog(client).await.map_err(query_error)?;
            }
            read(client, &self.relations, view).await
        };
        let result = self
            .runtime
            .block_on(async { tokio::time::timeout(REQUEST_TIMEOUT, request).await });
        match result {
            Ok(result) => result,
            Err(_) => {
                self.client = None;
                Err(Failed::PostgresTimeout)
            }
        }
    }
}

async fn catalog(client: &Client) -> Result<Vec<Relation>, tokio_postgres::Error> {
    let rows = client.query_typed(
        "SELECT c.oid, n.nspname::text, c.relname::text, c.relkind IN ('v', 'm'),
                ARRAY(SELECT a.attname::text
                      FROM pg_catalog.pg_index i
                      CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k(attnum, position)
                      JOIN pg_catalog.pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum
                      WHERE i.indrelid = c.oid AND i.indisprimary AND k.position <= i.indnkeyatts
                      ORDER BY k.position)
         FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE c.relkind IN ('r', 'p', 'f', 'v', 'm')
           AND n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
           AND pg_catalog.has_schema_privilege(n.oid, 'USAGE')
           AND pg_catalog.has_table_privilege(c.oid, 'SELECT')
         ORDER BY c.relkind IN ('v', 'm'), n.nspname, c.relname",
        &[],
    ).await?;
    rows.into_iter()
        .map(|row| {
            Ok(Relation {
                oid: row.try_get(0)?,
                table: Table {
                    schema: Some(row.try_get(1)?),
                    name: row.try_get(2)?,
                    view: row.try_get(3)?,
                },
                order: row.try_get(4)?,
            })
        })
        .collect()
}

async fn read(client: &Client, relations: &[Relation], mut view: View) -> Result<Snapshot, Failed> {
    let tables: Vec<_> = relations
        .iter()
        .map(|relation| relation.table.clone())
        .collect();
    view.resolve(&tables);
    let relation = view.table().and_then(|key| {
        relations
            .iter()
            .find(|relation| relation.table.key() == key)
    });
    let grid = match (&mut view, relation) {
        (View::Rows { page, .. }, Some(relation)) => {
            let batch = rows(client, relation, *page).await;
            match batch {
                Ok(grid) if *page > 0 && grid.sheet.rows.len() == 1 => {
                    *page = 0;
                    rows(client, relation, 0).await.map(Some)
                }
                other => other.map(Some),
            }
        }
        (View::Columns(_), Some(relation)) => columns(client, relation.oid).await.map(Some),
        (View::Sql(sql), _) => custom(client, sql).await.map(Some),
        _ => Ok(None),
    };
    Ok(Snapshot { tables, view, grid })
}

async fn rows(client: &Client, relation: &Relation, page: usize) -> Result<ResultGrid, Failed> {
    let reference = relation.table.reference();
    let order = if relation.order.is_empty() {
        String::new()
    } else {
        let keys = relation
            .order
            .iter()
            .map(|column| database::identifier(column))
            .collect::<Vec<_>>();
        format!(" ORDER BY {}", keys.join(", "))
    };
    let offset = page.saturating_mul(PAGE);
    let count = PAGE + 1;
    let sql = format!("SELECT * FROM {reference}{order} LIMIT {count} OFFSET {offset}");
    fetch_transaction(client, &sql, offset, PAGE).await
}

async fn columns(client: &Client, oid: u32) -> Result<ResultGrid, Failed> {
    let sql = format!(
        "SELECT a.attname AS column_name, pg_catalog.format_type(a.atttypid, a.atttypmod) AS declared_type,
                a.attnotnull AS not_null,
                pg_catalog.pg_get_expr(d.adbin, d.adrelid) AS default_value,
                (SELECT k.position FROM pg_catalog.pg_index i
                 CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k(attnum, position)
                 WHERE i.indrelid = a.attrelid AND i.indisprimary AND k.attnum = a.attnum
                   AND k.position <= i.indnkeyatts) AS primary_key_order,
                CASE a.attgenerated WHEN 's' THEN 'stored' WHEN 'v' THEN 'virtual'
                     ELSE NULL END AS generated
         FROM pg_catalog.pg_attribute a
         LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
         WHERE a.attrelid = {oid} AND a.attnum > 0 AND NOT a.attisdropped
         ORDER BY a.attnum"
    );
    fetch_transaction(client, &sql, 0, 2000).await
}

async fn fetch_transaction(
    client: &Client,
    sql: &str,
    offset: usize,
    limit: usize,
) -> Result<ResultGrid, Failed> {
    // Generated SQL has quoted identifiers and numeric arguments only.
    let result = fetch(client, &format!("{BEGIN} {sql}; ROLLBACK;"), offset, limit).await;
    if result.is_err() {
        let _ = client.batch_execute("ROLLBACK;").await;
    }
    result
}

async fn custom(client: &Client, sql: &str) -> Result<ResultGrid, Failed> {
    if sql.trim().is_empty() || sql.len() > database::SQL_BYTES || sql.contains('\0') {
        return Err(Failed::NoRows);
    }
    let start = Instant::now();
    client.batch_execute(BEGIN).await.map_err(query_error)?;
    // The extended protocol accepts a single statement. The cursor requires
    // a row-producing SELECT and keeps even unbounded queries off the wire.
    let declared = client
        .execute_typed(
            &format!("DECLARE leaf_rows NO SCROLL CURSOR FOR {sql}"),
            &[],
        )
        .await;
    let result = match declared {
        Ok(_) => {
            fetch(
                client,
                &format!("FETCH FORWARD {} FROM leaf_rows; ROLLBACK;", PAGE + 1),
                0,
                PAGE,
            )
            .await
        }
        Err(error) => Err(query_error(error)),
    };
    if result.is_err() {
        let _ = client.batch_execute("ROLLBACK;").await;
    }
    result.map(|mut grid| {
        grid.elapsed = start.elapsed();
        grid
    })
}

async fn fetch(
    client: &Client,
    sql: &str,
    offset: usize,
    limit: usize,
) -> Result<ResultGrid, Failed> {
    let start = Instant::now();
    let mut stream = pin!(client.simple_query_raw(sql).await.map_err(query_error)?);
    let mut rows = Vec::new();
    let mut more = false;
    let mut budget = 4096;
    while let Some(message) = stream.try_next().await.map_err(query_error)? {
        match message {
            SimpleQueryMessage::RowDescription(columns) => {
                budget = database::cell_budget(columns.len());
                rows.push(columns.iter().map(|col| col.name().to_owned()).collect());
            }
            SimpleQueryMessage::Row(row) if rows.len() <= limit => {
                rows.push(
                    (0..row.len())
                        .map(|col| {
                            let value = row.try_get(col)?.unwrap_or("NULL");
                            Ok(database::preview(value.as_bytes(), budget))
                        })
                        .collect::<Result<_, tokio_postgres::Error>>()
                        .map_err(query_error)?,
                );
            }
            SimpleQueryMessage::Row(_) => more = true,
            _ => {}
        }
    }
    if rows.is_empty() {
        return Err(Failed::NoRows);
    }
    Ok(ResultGrid::new(rows, offset, more, start.elapsed()))
}

fn connect_error(error: tokio_postgres::Error) -> Failed {
    match error.code() {
        Some(&SqlState::INVALID_PASSWORD | &SqlState::INVALID_AUTHORIZATION_SPECIFICATION) => {
            Failed::PostgresAuthentication
        }
        Some(&SqlState::INVALID_CATALOG_NAME) => Failed::PostgresDatabase,
        _ => Failed::PostgresConnection,
    }
}

fn query_error(error: tokio_postgres::Error) -> Failed {
    if let Some(db) = error.as_db_error() {
        if db.code() == &SqlState::QUERY_CANCELED {
            return Failed::PostgresTimeout;
        }
        return Failed::PostgresQuery(db.message().to_owned());
    }
    Failed::PostgresConnection
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_passwords_override_the_environment_and_decode_escaped_characters() {
        let target = Target::parse_with_env(
            "postgresql://reader:embedded%40password@example.test/library?sslmode=verify-full",
            Some("fallback".into()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(target.title(), "library");
        assert_eq!(
            target.config.get_password(),
            Some(&b"embedded@password"[..])
        );
        assert_eq!(target.config.get_ssl_mode(), SslMode::Require);
    }

    #[test]
    fn passwordless_urls_use_pgpassword_and_require_tls_by_default() {
        let target = Target::parse_with_env(
            "postgres://reader@example.test/library",
            Some("fallback".into()),
            None,
            None,
        )
        .unwrap();
        assert_eq!(target.config.get_password(), Some(&b"fallback"[..]));
        assert_eq!(target.config.get_ssl_mode(), SslMode::Require);
        let error = Target::parse_with_env(
            "postgres://reader:secret@example.test/library?sslmode=no",
            None,
            None,
            None,
        );
        let Err(error) = error else {
            panic!("invalid sslmode was accepted")
        };
        assert!(!error.to_string().contains("secret"));
    }
}
