use std::fs;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::Serialize;

use crate::markdown;
use crate::vault::{NotePaths, Resolution, Vault, split_target};

const APPLICATION_ID: i32 = 0x4f4e434c;
const SCHEMA_VERSION: i32 = 1;
const SCHEMA: &str = "
    CREATE TABLE vault (identity TEXT NOT NULL);
    CREATE TABLE notes (path TEXT PRIMARY KEY);
    CREATE VIRTUAL TABLE paragraphs USING fts5(
        excerpt, path UNINDEXED, headings UNINDEXED, start_line UNINDEXED, end_line UNINDEXED
    );
    CREATE TABLE links (
        source_path TEXT NOT NULL,
        line INTEGER NOT NULL,
        raw TEXT NOT NULL,
        target_path TEXT,
        fragment TEXT
    );
    CREATE INDEX backlinks ON links(target_path, fragment);
";

#[derive(Default)]
pub struct Stats {
    pub notes: usize,
    pub paragraphs: usize,
    pub links: usize,
    pub resolved_links: usize,
}

#[derive(Serialize)]
pub struct Hit {
    pub path: String,
    pub heading_path: Vec<String>,
    pub start_line: i64,
    pub end_line: i64,
    pub excerpt: String,
}

#[derive(Serialize)]
pub struct Backlink {
    pub path: String,
    pub line: i64,
    pub link: String,
    pub target_path: String,
    pub fragment: Option<String>,
}

pub fn rebuild(vault: &Vault) -> Result<Stats> {
    if let Some(parent) = vault.database.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let mut connection = Connection::open(&vault.database)
        .with_context(|| format!("opening {}", vault.database.display()))?;
    connection.busy_timeout(Duration::from_secs(10))?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;

    if application_id(&transaction)? == 0 {
        let tables: i64 =
            transaction.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?;
        ensure!(tables == 0, "database already contains unrelated data");
        transaction.execute_batch(SCHEMA)?;
        transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
        transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        transaction.execute("INSERT INTO vault VALUES (?)", [&vault.identity])?;
    }
    check_database(&transaction, vault)?;

    let paths = vault.note_paths()?;
    let resolver = NotePaths::new(paths.iter().map(String::as_str));
    transaction.execute_batch("DELETE FROM links; DELETE FROM paragraphs; DELETE FROM notes;")?;
    let mut stats = Stats {
        notes: paths.len(),
        ..Stats::default()
    };

    {
        let mut insert_note = transaction.prepare("INSERT INTO notes VALUES (?)")?;
        let mut insert_paragraph =
            transaction.prepare("INSERT INTO paragraphs VALUES (?, ?, ?, ?, ?)")?;
        let mut insert_link = transaction.prepare("INSERT INTO links VALUES (?, ?, ?, ?, ?)")?;

        for path in &paths {
            let source = fs::read_to_string(vault.root.join(path))
                .with_context(|| format!("reading note {path}"))?;
            let parsed = markdown::parse(&source);
            insert_note.execute([path])?;
            for paragraph in parsed.paragraphs {
                insert_paragraph.execute(params![
                    paragraph.excerpt,
                    path,
                    serde_json::to_string(&paragraph.headings)?,
                    i64::try_from(paragraph.start_line)?,
                    i64::try_from(paragraph.end_line)?,
                ])?;
                stats.paragraphs += 1;
            }
            for link in parsed.links {
                let (name, fragment) = split_target(&link.target);
                let target = match resolver.resolve(name, Some(path)) {
                    Resolution::Found(path) => Some(path),
                    Resolution::Missing | Resolution::Ambiguous => None,
                };
                insert_link.execute(params![
                    path,
                    i64::try_from(link.line)?,
                    link.raw,
                    target,
                    fragment
                ])?;
                stats.links += 1;
                stats.resolved_links += usize::from(target.is_some());
            }
        }
    }

    transaction.commit()?;
    Ok(stats)
}

pub fn search(vault: &Vault, query: &str, limit: u32) -> Result<Vec<Hit>> {
    let query = query
        .split_whitespace()
        .map(|word| format!("\"{}\"", word.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" AND ");
    ensure!(!query.is_empty(), "search query must contain a keyword");
    let db = open_index(vault)?;
    let mut statement = db.prepare(
        "SELECT path, headings, start_line, end_line, excerpt
         FROM paragraphs WHERE paragraphs MATCH ?
         ORDER BY rank, path, start_line, rowid LIMIT ?",
    )?;
    let mut rows = statement.query(params![query, limit])?;
    let mut hits = Vec::new();
    while let Some(row) = rows.next()? {
        let headings: String = row.get(1)?;
        hits.push(Hit {
            path: row.get(0)?,
            heading_path: serde_json::from_str(&headings)?,
            start_line: row.get(2)?,
            end_line: row.get(3)?,
            excerpt: row.get(4)?,
        });
    }
    Ok(hits)
}

pub fn backlinks(vault: &Vault, target: &str) -> Result<Vec<Backlink>> {
    let mut db = open_index(vault)?;
    let transaction = db.transaction()?;
    let paths = {
        let mut statement = transaction.prepare("SELECT path FROM notes")?;
        statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let (name, fragment) = split_target(target);
    let resolver = NotePaths::new(paths.iter().map(String::as_str));
    let path = match resolver.resolve(name, None) {
        Resolution::Found(path) => path,
        Resolution::Missing => bail!("note {name:?} was not found in the index"),
        Resolution::Ambiguous => bail!("note {name:?} is ambiguous; use its vault-relative path"),
    };
    let sql = if fragment.is_some() {
        "SELECT source_path, line, raw, target_path, fragment FROM links
         WHERE target_path = ?1 AND fragment = ?2 ORDER BY source_path, line, rowid"
    } else {
        "SELECT source_path, line, raw, target_path, fragment FROM links
         WHERE target_path = ?1 ORDER BY source_path, line, rowid"
    };
    let mut statement = transaction.prepare(sql)?;
    let mut rows = match fragment {
        Some(fragment) => statement.query(params![path, fragment])?,
        None => statement.query([path])?,
    };
    let mut results = Vec::new();
    while let Some(row) = rows.next()? {
        results.push(Backlink {
            path: row.get(0)?,
            line: row.get(1)?,
            link: row.get(2)?,
            target_path: row.get(3)?,
            fragment: row.get(4)?,
        });
    }
    Ok(results)
}

fn application_id(connection: &Connection) -> Result<i32> {
    Ok(connection.pragma_query_value(None, "application_id", |row| row.get(0))?)
}

fn check_database(connection: &Connection, vault: &Vault) -> Result<()> {
    ensure!(
        application_id(connection)? == APPLICATION_ID,
        "database is not an obsidian-cli index"
    );
    let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    ensure!(
        version == SCHEMA_VERSION,
        "unsupported index schema version {version}; choose a fresh --db path"
    );
    let identity: String =
        connection.query_row("SELECT identity FROM vault", [], |row| row.get(0))?;
    ensure!(
        identity == vault.identity,
        "index belongs to a different vault"
    );
    Ok(())
}

fn open_index(vault: &Vault) -> Result<Connection> {
    let connection = Connection::open_with_flags(&vault.database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| {
            format!(
                "opening index {}; run index first",
                vault.database.display()
            )
        })?;
    connection.busy_timeout(Duration::from_secs(10))?;
    check_database(&connection, vault)?;
    Ok(connection)
}
