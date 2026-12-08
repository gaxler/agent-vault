use std::collections::{HashMap, HashSet};
use std::fs;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::vault::{NotePaths, Resolution, Vault, note_key, split_target};
use crate::{markdown, semantic};

const APPLICATION_ID: i32 = 0x4f4e434c;
const SCHEMA_VERSION: i32 = 3;
const SCHEMA: &str = "
    CREATE TABLE notes (path TEXT PRIMARY KEY, fingerprint BLOB NOT NULL);
    CREATE TABLE passages (
        id INTEGER PRIMARY KEY,
        excerpt TEXT NOT NULL,
        path TEXT NOT NULL REFERENCES notes(path) ON DELETE CASCADE,
        headings TEXT NOT NULL,
        start_line INTEGER NOT NULL,
        end_line INTEGER NOT NULL
    );
    CREATE INDEX passages_path ON passages(path);
    CREATE VIRTUAL TABLE paragraphs USING fts5(
        excerpt, path UNINDEXED, headings UNINDEXED, start_line UNINDEXED, end_line UNINDEXED,
        content='passages', content_rowid='id'
    );
    CREATE TRIGGER passages_insert AFTER INSERT ON passages BEGIN
        INSERT INTO paragraphs(rowid, excerpt, path, headings, start_line, end_line)
        VALUES (new.id, new.excerpt, new.path, new.headings, new.start_line, new.end_line);
    END;
    CREATE TRIGGER passages_delete AFTER DELETE ON passages BEGIN
        INSERT INTO paragraphs(paragraphs, rowid, excerpt, path, headings, start_line, end_line)
        VALUES ('delete', old.id, old.excerpt, old.path, old.headings, old.start_line, old.end_line);
    END;
    CREATE TABLE links (
        source_path TEXT NOT NULL REFERENCES notes(path) ON DELETE CASCADE,
        line INTEGER NOT NULL,
        raw TEXT NOT NULL,
        target_name TEXT NOT NULL,
        target_key TEXT,
        target_path TEXT,
        fragment TEXT
    );
    CREATE INDEX outgoing_links ON links(source_path);
    CREATE INDEX backlinks ON links(target_path, fragment);
    CREATE INDEX link_lookup ON links(target_key);
";

pub struct Stats {
    pub notes: usize,
    pub paragraphs: i64,
    pub links: i64,
    pub resolved_links: i64,
    pub refreshed: usize,
    pub removed: usize,
    pub embeddings: Option<semantic::Stats>,
}

#[derive(Serialize)]
pub struct Hit {
    pub path: String,
    pub heading_path: Vec<String>,
    pub start_line: i64,
    pub end_line: i64,
    pub excerpt: String,
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum SearchMode {
    Keyword,
    Hybrid,
}

#[derive(Serialize)]
pub struct SearchResults {
    pub hits: Vec<Hit>,
    pub related_notes: Option<Vec<RelatedNote>>,
}

#[derive(Serialize)]
pub struct RelatedNote {
    pub path: String,
    pub seed_hit: usize,
    pub direction: LinkDirection,
    pub source_path: String,
    pub line: i64,
    pub link: String,
    pub fragment: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkDirection {
    Outgoing,
    Incoming,
}

impl LinkDirection {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Outgoing => "outgoing",
            Self::Incoming => "incoming",
        }
    }
}

#[derive(Serialize)]
pub struct Backlink {
    pub path: String,
    pub line: i64,
    pub link: String,
    pub target_path: String,
    pub fragment: Option<String>,
}

pub fn refresh(vault: &Vault, embeddings: bool) -> Result<Stats> {
    if let Some(parent) = vault.database.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let mut connection = Connection::open(&vault.database)
        .with_context(|| format!("opening {}", vault.database.display()))?;
    connection.busy_timeout(Duration::from_secs(10))?;
    connection.pragma_update(None, "foreign_keys", true)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;

    initialize(&transaction, vault)?;
    let fingerprints = {
        let mut statement = transaction.prepare("SELECT path, fingerprint FROM notes")?;
        statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?
    };
    let paths = vault.note_paths()?;
    let resolver = NotePaths::new(paths.iter().map(String::as_str));
    let removed: Vec<_> = fingerprints
        .keys()
        .filter(|path| paths.binary_search(path).is_err())
        .collect();
    let mut refreshed = 0;

    {
        let mut delete_note = transaction.prepare("DELETE FROM notes WHERE path = ?")?;
        let mut insert_note = transaction.prepare("INSERT INTO notes VALUES (?, ?)")?;
        let mut insert_paragraph = transaction.prepare(
            "INSERT INTO passages (excerpt, path, headings, start_line, end_line)
             VALUES (?, ?, ?, ?, ?)",
        )?;
        let mut insert_link =
            transaction.prepare("INSERT INTO links VALUES (?, ?, ?, ?, ?, ?, ?)")?;

        for path in &removed {
            delete_note.execute([path])?;
        }

        if removed.len() < fingerprints.len() {
            let changed_keys = removed
                .iter()
                .map(|path| note_key(path))
                .chain(
                    paths
                        .iter()
                        .filter(|path| !fingerprints.contains_key(*path))
                        .map(|path| note_key(path)),
                )
                .collect();
            recheck_links(&transaction, &resolver, changed_keys)?;
        }

        for path in &paths {
            let source =
                fs::read(vault.root.join(path)).with_context(|| format!("reading note {path}"))?;
            let fingerprint = Sha256::digest(&source);
            if let Some(previous) = fingerprints.get(path) {
                if previous.as_slice() == fingerprint.as_slice() {
                    continue;
                }
                delete_note.execute([path])?;
            }

            let source = std::str::from_utf8(&source)
                .with_context(|| format!("reading note {path} as UTF-8"))?;
            let parsed = markdown::parse(source);
            insert_note.execute(params![path, fingerprint.as_slice()])?;
            for paragraph in parsed.paragraphs {
                insert_paragraph.execute(params![
                    paragraph.excerpt,
                    path,
                    serde_json::to_string(&paragraph.headings)?,
                    i64::try_from(paragraph.start_line)?,
                    i64::try_from(paragraph.end_line)?,
                ])?;
            }
            for link in parsed.links {
                let (name, fragment) = split_target(&link.target);
                insert_link.execute(params![
                    path,
                    i64::try_from(link.line)?,
                    link.raw,
                    name,
                    NotePaths::lookup_key(name, path),
                    resolve_link(&resolver, name, path),
                    fragment
                ])?;
            }
            refreshed += 1;
        }
    }

    let embeddings = semantic::refresh(
        &transaction,
        vault,
        embeddings,
        refreshed > 0 || !removed.is_empty(),
    )?;
    let paragraphs =
        transaction.query_row("SELECT count(*) FROM passages", [], |row| row.get(0))?;
    let (links, resolved_links) = transaction.query_row(
        "SELECT count(*), count(target_path) FROM links",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    transaction.commit()?;
    Ok(Stats {
        notes: paths.len(),
        paragraphs,
        links,
        resolved_links,
        refreshed,
        removed: removed.len(),
        embeddings,
    })
}

fn initialize(db: &Connection, vault: &Vault) -> Result<()> {
    let version = if application_id(db)? == 0 {
        let tables: i64 =
            db.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?;
        ensure!(tables == 0, "database already contains unrelated data");
        db.execute_batch("CREATE TABLE vault (identity TEXT NOT NULL)")?;
        db.execute("INSERT INTO vault VALUES (?)", [&vault.identity])?;
        db.pragma_update(None, "application_id", APPLICATION_ID)?;
        0
    } else {
        check_database(db, vault)?
    };

    if version == 1 {
        // Version 1 did not retain note fingerprints or lookup keys. Populate them from the vault.
        db.execute_batch("DROP TABLE links; DROP TABLE paragraphs; DROP TABLE notes;")?;
    }
    if version < 2 {
        db.execute_batch(SCHEMA)?;
    }
    if version < SCHEMA_VERSION {
        db.execute_batch(semantic::SCHEMA)?;
        db.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    Ok(())
}

fn resolve_link<'a>(resolver: &NotePaths<'a>, name: &str, source: &str) -> Option<&'a str> {
    match resolver.resolve(name, Some(source)) {
        Resolution::Found(path) => Some(path),
        Resolution::Missing | Resolution::Ambiguous => None,
    }
}

fn recheck_links(
    db: &Connection,
    resolver: &NotePaths<'_>,
    changed_keys: HashSet<String>,
) -> Result<()> {
    let mut select = db.prepare(
        "SELECT rowid, source_path, target_name, target_path FROM links WHERE target_key = ?",
    )?;
    let mut update = db.prepare("UPDATE links SET target_path = ? WHERE rowid = ?")?;
    for key in changed_keys {
        let mut rows = select.query([key])?;
        let mut changes = Vec::new();
        while let Some(row) = rows.next()? {
            let source: String = row.get(1)?;
            let name: String = row.get(2)?;
            let previous: Option<String> = row.get(3)?;
            let target = resolve_link(resolver, &name, &source);
            if previous.as_deref() != target {
                changes.push((row.get::<_, i64>(0)?, target));
            }
        }
        drop(rows);
        for (id, target) in changes {
            update.execute(params![target, id])?;
        }
    }
    Ok(())
}

pub fn search(
    vault: &Vault,
    query: &str,
    limit: u32,
    mode: SearchMode,
    related_limit: Option<u32>,
) -> Result<SearchResults> {
    let keyword_query = keyword_query(query)?;
    let (mut db, version) = open_index(vault)?;
    let transaction = db.transaction()?;
    let hits = match mode {
        SearchMode::Keyword => keyword_hits(&transaction, &keyword_query, limit)?
            .into_iter()
            .map(|(_, hit)| hit)
            .collect(),
        SearchMode::Hybrid => {
            ensure!(
                version >= SCHEMA_VERSION,
                "run index --embeddings to build the semantic index"
            );
            hybrid_hits(&transaction, vault, query, &keyword_query, limit)?
        }
    };
    let related_notes = related_limit
        .map(|limit| expand_links(&transaction, &hits, limit as usize))
        .transpose()?;
    Ok(SearchResults {
        hits,
        related_notes,
    })
}

fn hybrid_hits(
    db: &Connection,
    vault: &Vault,
    query: &str,
    keyword_query: &str,
    limit: u32,
) -> Result<Vec<Hit>> {
    let candidate_limit = limit.max(50);
    let keywords = keyword_hits(db, keyword_query, candidate_limit)?;
    let neighbors = semantic::nearest(db, vault, query.trim(), candidate_limit as usize)?;
    let ids = semantic::fuse(
        keywords.iter().map(|(id, _)| *id),
        &neighbors,
        limit as usize,
    );
    let mut keywords: HashMap<_, _> = keywords.into_iter().collect();
    let mut passage = db.prepare(
        "SELECT path, headings, start_line, end_line, excerpt FROM passages WHERE id = ?",
    )?;
    let mut hits = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(hit) = keywords.remove(&id) {
            hits.push(hit);
        } else {
            let mut rows = passage.query([id])?;
            let row = rows
                .next()?
                .context("semantic result is missing its source passage")?;
            hits.push(read_hit(row)?);
        }
    }
    Ok(hits)
}

fn expand_links(db: &Connection, hits: &[Hit], limit: usize) -> Result<Vec<RelatedNote>> {
    let mut statement = db.prepare(
        "SELECT target_path AS related_path, source_path, line, raw, fragment,
                0 AS incoming, rowid AS link_id
         FROM links WHERE source_path = ?1 AND target_path IS NOT NULL
         UNION ALL
         SELECT source_path, source_path, line, raw, fragment, 1, rowid
         FROM links WHERE target_path = ?1
         ORDER BY incoming, related_path, line, link_id",
    )?;
    let mut seen_paths: HashSet<_> = hits.iter().map(|hit| hit.path.clone()).collect();
    let mut expanded_seeds = HashSet::new();
    let mut notes = Vec::new();
    for (seed_hit, hit) in hits.iter().enumerate() {
        if !expanded_seeds.insert(hit.path.as_str()) {
            continue;
        }
        let mut rows = statement.query([&hit.path])?;
        while let Some(row) = rows.next()? {
            let path: String = row.get(0)?;
            if !seen_paths.insert(path.clone()) {
                continue;
            }
            notes.push(RelatedNote {
                path,
                seed_hit,
                direction: if row.get(5)? {
                    LinkDirection::Incoming
                } else {
                    LinkDirection::Outgoing
                },
                source_path: row.get(1)?,
                line: row.get(2)?,
                link: row.get(3)?,
                fragment: row.get(4)?,
            });
            if notes.len() == limit {
                return Ok(notes);
            }
        }
    }
    Ok(notes)
}

fn keyword_query(query: &str) -> Result<String> {
    let query = query
        .split_whitespace()
        .map(|word| format!("\"{}\"", word.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" AND ");
    ensure!(!query.is_empty(), "search query must contain a keyword");
    Ok(query)
}

fn keyword_hits(db: &Connection, query: &str, limit: u32) -> Result<Vec<(i64, Hit)>> {
    let mut statement = db.prepare(
        "SELECT path, headings, start_line, end_line, excerpt, rowid
         FROM paragraphs WHERE paragraphs MATCH ?
         ORDER BY rank, path, start_line, rowid LIMIT ?",
    )?;
    let mut rows = statement.query(params![query, limit])?;
    let mut hits = Vec::new();
    while let Some(row) = rows.next()? {
        hits.push((row.get(5)?, read_hit(row)?));
    }
    Ok(hits)
}

fn read_hit(row: &rusqlite::Row<'_>) -> Result<Hit> {
    let headings: String = row.get(1)?;
    Ok(Hit {
        path: row.get(0)?,
        heading_path: serde_json::from_str(&headings)?,
        start_line: row.get(2)?,
        end_line: row.get(3)?,
        excerpt: row.get(4)?,
    })
}

pub fn backlinks(vault: &Vault, target: &str) -> Result<Vec<Backlink>> {
    let (mut db, _) = open_index(vault)?;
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

fn check_database(connection: &Connection, vault: &Vault) -> Result<i32> {
    ensure!(
        application_id(connection)? == APPLICATION_ID,
        "database is not an obsidian-cli index"
    );
    let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    ensure!(
        (1..=SCHEMA_VERSION).contains(&version),
        "unsupported index schema version {version}; choose a fresh --db path"
    );
    let identity: String =
        connection.query_row("SELECT identity FROM vault", [], |row| row.get(0))?;
    ensure!(
        identity == vault.identity,
        "index belongs to a different vault"
    );
    Ok(version)
}

fn open_index(vault: &Vault) -> Result<(Connection, i32)> {
    let connection = Connection::open_with_flags(&vault.database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| {
            format!(
                "opening index {}; run index first",
                vault.database.display()
            )
        })?;
    connection.busy_timeout(Duration::from_secs(10))?;
    let version = check_database(&connection, vault)?;
    Ok((connection, version))
}
