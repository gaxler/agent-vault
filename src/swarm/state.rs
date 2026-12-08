use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;

use crate::vault::{Vault, canonical_destination};

const APPLICATION_ID: i32 = 0x4f4e5357;
const SCHEMA: &str = "
    CREATE TABLE vault (identity TEXT NOT NULL);
    CREATE TABLE claims (
        task_id TEXT PRIMARY KEY NOT NULL,
        agent TEXT NOT NULL,
        token TEXT NOT NULL UNIQUE,
        expires_at INTEGER NOT NULL
    );
    CREATE TABLE messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        sender TEXT NOT NULL,
        recipient TEXT,
        task_id TEXT,
        reply_to INTEGER REFERENCES messages(id),
        body TEXT NOT NULL,
        sent_at INTEGER NOT NULL
    );
";

pub fn open(vault: &Vault, path: Option<PathBuf>) -> Result<Connection> {
    let path = match path {
        Some(path) => path,
        None => dirs::data_local_dir()
            .context("no local data directory available; specify --state-db")?
            .join("obsidian-cli")
            .join("swarm")
            .join(format!("{}.sqlite3", vault.identity)),
    };
    let path = canonical_destination(&std::path::absolute(path)?)?;
    ensure!(
        !path.starts_with(&vault.root),
        "swarm state must be outside the vault"
    );
    ensure!(
        path != vault.database,
        "swarm state needs a separate database from the search index"
    );
    open_database(&path, &vault.identity)
}

fn open_database(path: &Path, identity: &str) -> Result<Connection> {
    fs::create_dir_all(path.parent().context("missing swarm state directory")?)?;
    let mut db = Connection::open(path)
        .with_context(|| format!("opening swarm state {}", path.display()))?;
    db.busy_timeout(Duration::from_secs(10))?;
    db.pragma_update(None, "foreign_keys", true)?;

    if application_id(&db)? == 0 {
        let tx = transaction(&mut db)?;
        if application_id(&tx)? == 0 {
            let tables: i64 =
                tx.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?;
            ensure!(tables == 0, "database already contains unrelated data");
            tx.execute_batch(SCHEMA)?;
            tx.execute("INSERT INTO vault VALUES (?)", [identity])?;
            tx.pragma_update(None, "application_id", APPLICATION_ID)?;
            tx.pragma_update(None, "user_version", 1)?;
        }
        tx.commit()?;
    }
    ensure!(
        application_id(&db)? == APPLICATION_ID,
        "database is not obsidian-cli swarm state"
    );
    let version: i32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    ensure!(
        version == 1,
        "unsupported swarm state schema version {version}"
    );
    let saved: String = db.query_row("SELECT identity FROM vault", [], |row| row.get(0))?;
    ensure!(
        saved == identity,
        "swarm state belongs to a different vault"
    );
    Ok(db)
}

fn application_id(db: &Connection) -> Result<i32> {
    Ok(db.pragma_query_value(None, "application_id", |row| row.get(0))?)
}

pub fn transaction(db: &mut Connection) -> Result<Transaction<'_>> {
    Ok(db.transaction_with_behavior(TransactionBehavior::Immediate)?)
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub fn validate_agent(agent: &str) -> Result<()> {
    ensure!(
        !agent.trim().is_empty() && !agent.chars().any(char::is_control),
        "agent name must be nonempty and contain no control characters"
    );
    Ok(())
}

#[derive(Serialize)]
pub struct Message {
    id: i64,
    sender: String,
    recipient: Option<String>,
    task_id: Option<String>,
    reply_to: Option<i64>,
    body: String,
    sent_at: i64,
}

#[derive(Serialize)]
pub struct Inbox {
    messages: Vec<Message>,
    next_cursor: i64,
}

pub fn send(
    db: &mut Connection,
    sender: &str,
    recipient: Option<&str>,
    task_id: Option<&str>,
    reply_to: Option<i64>,
    body: &str,
) -> Result<Message> {
    validate_agent(sender)?;
    if let Some(recipient) = recipient {
        validate_agent(recipient)?;
    }
    ensure!(!body.trim().is_empty(), "message body must be nonempty");

    let tx = transaction(db)?;
    let mut recipient = recipient.map(str::to_owned);
    let mut task_id = task_id.map(str::to_owned);
    if let Some(reply_to) = reply_to {
        let (parent_sender, parent_recipient, parent_task) = tx
            .query_row(
                "SELECT sender, recipient, task_id FROM messages WHERE id = ?",
                [reply_to],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()?
            .context("reply target does not exist")?;
        if let Some(parent_recipient) = parent_recipient {
            ensure!(
                sender == parent_sender || sender == parent_recipient,
                "reply target is addressed to another agent"
            );
            let counterpart = if sender == parent_sender {
                parent_recipient
            } else {
                parent_sender
            };
            if let Some(recipient) = &recipient {
                ensure!(
                    *recipient == counterpart,
                    "reply recipient must match the conversation"
                );
            }
            recipient = Some(counterpart);
        }
        if let Some(parent_task) = parent_task {
            if let Some(task_id) = &task_id {
                ensure!(
                    *task_id == parent_task,
                    "reply task ID must match the conversation"
                );
            }
            task_id = Some(parent_task);
        }
    }

    let sent_at = now();
    let id = tx.query_row(
        "INSERT INTO messages (sender, recipient, task_id, reply_to, body, sent_at)
         VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
        params![sender, recipient, task_id, reply_to, body, sent_at],
        |row| row.get(0),
    )?;
    tx.commit()?;
    Ok(Message {
        id,
        sender: sender.to_owned(),
        recipient,
        task_id,
        reply_to,
        body: body.to_owned(),
        sent_at,
    })
}

pub fn inbox(
    db: &Connection,
    agent: &str,
    after: i64,
    limit: u32,
    wait_seconds: u32,
) -> Result<Inbox> {
    validate_agent(agent)?;
    let start = Instant::now();
    let duration = Duration::from_secs(wait_seconds.into());
    let mut statement = db.prepare(
        "SELECT id, sender, recipient, task_id, reply_to, body, sent_at
         FROM messages WHERE id > ?1 AND (recipient IS NULL OR recipient = ?2)
         ORDER BY id LIMIT ?3",
    )?;
    loop {
        let messages = statement
            .query_map(params![after, agent, limit], |row| {
                Ok(Message {
                    id: row.get(0)?,
                    sender: row.get(1)?,
                    recipient: row.get(2)?,
                    task_id: row.get(3)?,
                    reply_to: row.get(4)?,
                    body: row.get(5)?,
                    sent_at: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let remaining = duration.saturating_sub(start.elapsed());
        if !messages.is_empty() || remaining.is_zero() {
            let next_cursor = messages.last().map_or(after, |message| message.id);
            return Ok(Inbox {
                messages,
                next_cursor,
            });
        }
        std::thread::sleep(remaining.min(Duration::from_millis(150)));
    }
}
