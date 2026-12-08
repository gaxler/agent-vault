mod queue;
mod state;
mod tasks;

use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use self::queue::Queue;
use self::tasks::{Format, Priority, Settings};
use crate::vault::Vault;

#[derive(Args)]
pub struct Swarm {
    /// Override the durable swarm database path
    #[arg(long, global = true)]
    state_db: Option<PathBuf>,
    /// Override the task format from the vault's Obsidian Tasks settings
    #[arg(long, global = true, value_enum)]
    task_format: Option<Format>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print the swarm workflow as Markdown
    Guide {
        /// Print a custom Markdown guide from this file
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// Coordinate work on Markdown tasks tagged #swarm
    Task {
        #[command(subcommand)]
        command: TaskCommand,
    },
    /// Send a direct message or broadcast to the swarm
    Send {
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        reply_to: Option<i64>,
        /// Read the message body from standard input
        #[arg(long)]
        stdin: bool,
        #[arg(required_unless_present = "stdin", conflicts_with = "stdin")]
        body: Option<String>,
    },
    /// Read newer messages addressed to an agent, including broadcasts
    Inbox {
        #[arg(long)]
        agent: String,
        #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(i64).range(0..))]
        after: i64,
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..))]
        limit: u32,
        /// Wait up to this many seconds for new messages
        #[arg(long, default_value_t = 0)]
        wait_seconds: u32,
    },
}

#[derive(Subcommand)]
enum TaskCommand {
    /// Refresh task status from the vault and list tasks and claims
    List,
    /// Append a task to a Markdown note in the vault
    Add {
        note: PathBuf,
        description: String,
        #[arg(long)]
        id: Option<String>,
        #[arg(long, default_value_t = Priority::Normal, value_enum)]
        priority: Priority,
        #[arg(long, value_parser = tasks::valid_date)]
        due: Option<NaiveDate>,
    },
    /// Claim one task, or the next available task if no ID is given
    Claim {
        id: Option<String>,
        #[arg(long)]
        agent: String,
        #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u32).range(1..))]
        lease_seconds: u32,
    },
    /// Renew an active claim using the token returned by claim
    Renew {
        id: String,
        #[command(flatten)]
        owner: Owner,
        #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u32).range(1..))]
        lease_seconds: u32,
    },
    /// Give up a claim and return the open task to the queue
    Release {
        id: String,
        #[command(flatten)]
        owner: Owner,
    },
    /// Mark your claimed task done in the source note
    #[command(visible_alias = "complete")]
    Done {
        id: String,
        #[command(flatten)]
        owner: Owner,
    },
}

#[derive(Args)]
struct Owner {
    #[arg(long)]
    agent: String,
    #[arg(long)]
    token: String,
}

impl Swarm {
    pub fn run(
        self,
        open_vault: impl FnOnce() -> Result<Vault>,
        output: &mut impl Write,
    ) -> Result<()> {
        let open_state = || {
            let vault = open_vault()?;
            let db = state::open(&vault, self.state_db)?;
            Ok::<_, anyhow::Error>((vault, db))
        };
        let result = match self.command {
            Command::Guide { file } => {
                if let Some(path) = file {
                    let guide = fs::read_to_string(&path)
                        .with_context(|| format!("reading swarm guide {}", path.display()))?;
                    output.write_all(guide.as_bytes())?;
                } else {
                    output.write_all(include_bytes!("../../docs/swarm-guide.md"))?;
                }
                return Ok(());
            }
            Command::Task { command } => {
                let (vault, mut db) = open_state()?;
                let settings = Settings::load(&vault, self.task_format)?;
                let tx = state::transaction(&mut db)?;
                let queue = Queue::refresh(&vault, &settings, &tx)?;
                // Keep observations from Obsidian even when a worker's action is refused.
                tx.execute_batch("SAVEPOINT task_action")?;
                let result = command.run(&queue);
                if result.is_err() {
                    tx.execute_batch("ROLLBACK TO task_action")?;
                }
                tx.commit()?;
                result?
            }
            Command::Send {
                from,
                to,
                task,
                reply_to,
                stdin,
                body,
            } => {
                let (_, mut db) = open_state()?;
                if let Some(task) = &task {
                    ensure!(tasks::valid_id(task), "invalid task ID");
                }
                let mut body = body.unwrap_or_default();
                if stdin {
                    io::stdin().read_to_string(&mut body)?;
                }
                serde_json::to_value(state::send(
                    &mut db,
                    &from,
                    to.as_deref(),
                    task.as_deref(),
                    reply_to,
                    &body,
                )?)?
            }
            Command::Inbox {
                agent,
                after,
                limit,
                wait_seconds,
            } => {
                let (_, db) = open_state()?;
                serde_json::to_value(state::inbox(&db, &agent, after, limit, wait_seconds)?)?
            }
        };
        crate::write_json(output, &result)
    }
}

impl TaskCommand {
    fn run(self, queue: &Queue<'_>) -> Result<Value> {
        Ok(match self {
            Self::List => serde_json::to_value(queue.list())?,
            Self::Add {
                note,
                description,
                id,
                priority,
                due,
            } => serde_json::to_value(queue.add(&note, &description, id, priority, due)?)?,
            Self::Claim {
                id,
                agent,
                lease_seconds,
            } => {
                let claim = queue.claim(id.as_deref(), &agent, lease_seconds)?;
                serde_json::to_value(claim.as_ref().map(|claim| claim.receipt()))?
            }
            Self::Renew {
                id,
                owner,
                lease_seconds,
            } => {
                let claim = queue.renew(&id, &owner.agent, &owner.token, lease_seconds)?;
                serde_json::to_value(claim.receipt())?
            }
            Self::Release { id, owner } => {
                queue.release(&id, &owner.agent, &owner.token)?;
                json!({"task_id": id, "released": true})
            }
            Self::Done { id, owner } => {
                serde_json::to_value(queue.complete(&id, &owner.agent, &owner.token)?)?
            }
        })
    }
}
