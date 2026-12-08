use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use rusqlite::{Connection, params};
use serde::Serialize;

use super::state;
use super::tasks::{self, Edit, ParsedTask, Priority, Settings, Status};
use crate::vault::Vault;

#[derive(Serialize)]
pub struct Task {
    id: String,
    path: String,
    line: usize,
    markdown: String,
    description: String,
    status: Status,
    priority: Priority,
    due: Option<String>,
    done_date: Option<String>,
    depends_on: Vec<String>,
    blocked_by: Vec<String>,
    blocked_reason: Option<&'static str>,
    #[serde(skip)]
    fingerprint: [u8; 32],
    #[serde(skip)]
    edit: Edit,
}

impl Task {
    fn from_note(id: &str, path: &str, parsed: ParsedTask<'_>, fingerprint: [u8; 32]) -> Self {
        let blocked_reason = if parsed.recurring {
            Some("recurring")
        } else if parsed.delete_on_completion {
            Some("delete_on_completion")
        } else {
            None
        };
        Self {
            id: id.to_owned(),
            path: path.to_owned(),
            line: parsed.line,
            markdown: parsed.markdown.to_owned(),
            description: parsed.description.to_owned(),
            status: parsed.status,
            priority: parsed.priority,
            due: parsed.due.map(str::to_owned),
            done_date: parsed.done.map(str::to_owned),
            depends_on: parsed.dependencies.into_iter().map(str::to_owned).collect(),
            blocked_by: Vec::new(),
            blocked_reason,
            fingerprint,
            edit: parsed.edit,
        }
    }

    fn eligible(&self) -> bool {
        self.status.open() && self.blocked_reason.is_none() && self.blocked_by.is_empty()
    }
}

#[derive(Serialize)]
struct Issue {
    path: String,
    line: usize,
    id: Option<String>,
    reason: &'static str,
}

#[derive(Serialize)]
pub struct Claim {
    task_id: String,
    agent: String,
    expires_at: i64,
    #[serde(skip)]
    token: String,
}

#[derive(Serialize)]
pub struct Receipt<'a> {
    #[serde(flatten)]
    claim: &'a Claim,
    token: &'a str,
}

impl Claim {
    pub fn receipt(&self) -> Receipt<'_> {
        Receipt {
            claim: self,
            token: &self.token,
        }
    }
}

#[derive(Serialize)]
pub struct ListedTask<'a> {
    #[serde(flatten)]
    task: &'a Task,
    available: bool,
    claim: Option<&'a Claim>,
}

#[derive(Serialize)]
pub struct Listing<'a> {
    tasks: Vec<ListedTask<'a>>,
    issues: &'a [Issue],
}

pub struct Queue<'a> {
    vault: &'a Vault,
    settings: &'a Settings,
    db: &'a Connection,
    tasks: BTreeMap<String, Task>,
    ids: HashMap<String, Option<Status>>,
    claims: HashMap<String, Claim>,
    issues: Vec<Issue>,
}

impl<'a> Queue<'a> {
    pub fn refresh(vault: &'a Vault, settings: &'a Settings, db: &'a Connection) -> Result<Self> {
        let mut ids = HashMap::new();
        let mut candidates = Vec::new();
        let mut issues = Vec::new();
        for path in vault.note_paths()? {
            let source = fs::read_to_string(vault.root.join(&path))
                .with_context(|| format!("reading task note {path}"))?;
            let parsed = tasks::parse_note(&source, settings);
            let fingerprint = parsed
                .iter()
                .any(|task| task.opted_in)
                .then(|| tasks::fingerprint(&source));
            for task in parsed {
                if let Some(id) = task.id {
                    let status = (!task.multiple_ids).then_some(task.status);
                    ids.entry(id.to_owned())
                        .and_modify(|status| *status = None)
                        .or_insert(status);
                }
                if !task.opted_in {
                    continue;
                }
                match task.id {
                    Some(id) if !task.multiple_ids => {
                        candidates.push(Task::from_note(
                            id,
                            &path,
                            task,
                            fingerprint.expect("managed task"),
                        ));
                    }
                    id => issues.push(Issue {
                        path: path.clone(),
                        line: task.line,
                        id: id.map(str::to_owned),
                        reason: if task.multiple_ids {
                            "multiple_ids"
                        } else {
                            "missing_id"
                        },
                    }),
                }
            }
        }

        let mut tasks = BTreeMap::new();
        for mut task in candidates {
            if ids.get(&task.id) == Some(&None) {
                issues.push(Issue {
                    path: task.path,
                    line: task.line,
                    id: Some(task.id),
                    reason: "duplicate_id",
                });
                continue;
            }
            task.blocked_by = task
                .depends_on
                .iter()
                .filter(|id| {
                    !ids.get(*id)
                        .and_then(|status| *status)
                        .is_some_and(Status::dependency_finished)
                })
                .cloned()
                .collect();
            tasks.insert(task.id.clone(), task);
        }
        issues.sort_unstable_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
        let claims = reconcile_claims(db, &tasks, &ids)?;
        Ok(Self {
            vault,
            settings,
            db,
            tasks,
            ids,
            claims,
            issues,
        })
    }

    pub fn list(&self) -> Listing<'_> {
        let mut tasks: Vec<_> = self.tasks.values().collect();
        tasks.sort_unstable_by(compare_tasks);
        Listing {
            tasks: tasks
                .into_iter()
                .map(|task| {
                    let claim = self.claims.get(&task.id);
                    ListedTask {
                        task,
                        available: task.eligible() && claim.is_none(),
                        claim,
                    }
                })
                .collect(),
            issues: &self.issues,
        }
    }

    pub fn claim(&self, id: Option<&str>, agent: &str, seconds: u32) -> Result<Option<Claim>> {
        state::validate_agent(agent)?;
        let task = match id {
            Some(id) => {
                let task = self.task(id)?;
                ensure!(task.eligible(), "task {id} is closed or blocked");
                ensure!(
                    !self.claims.contains_key(id),
                    "task {id} is already claimed"
                );
                task
            }
            None => {
                let next = self
                    .tasks
                    .values()
                    .filter(|task| task.eligible() && !self.claims.contains_key(&task.id))
                    .min_by(compare_tasks);
                let Some(task) = next else {
                    return Ok(None);
                };
                task
            }
        };
        let claim = Claim {
            task_id: task.id.clone(),
            agent: agent.to_owned(),
            expires_at: state::now() + i64::from(seconds),
            token: self
                .db
                .query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?,
        };
        self.db.execute(
            "INSERT INTO claims (task_id, agent, token, expires_at) VALUES (?, ?, ?, ?)",
            params![claim.task_id, claim.agent, claim.token, claim.expires_at],
        )?;
        Ok(Some(claim))
    }

    pub fn renew(&self, id: &str, agent: &str, token: &str, seconds: u32) -> Result<Claim> {
        ensure!(self.task(id)?.eligible(), "task {id} is closed or blocked");
        let lease = self.owned_claim(id, agent, token)?;
        let claim = Claim {
            task_id: lease.task_id.clone(),
            agent: lease.agent.clone(),
            token: lease.token.clone(),
            expires_at: state::now() + i64::from(seconds),
        };
        self.db.execute(
            "UPDATE claims SET expires_at = ? WHERE task_id = ?",
            params![claim.expires_at, id],
        )?;
        Ok(claim)
    }

    pub fn release(&self, id: &str, agent: &str, token: &str) -> Result<()> {
        self.owned_claim(id, agent, token)?;
        self.db
            .execute("DELETE FROM claims WHERE task_id = ?", [id])?;
        Ok(())
    }

    pub fn complete(&self, id: &str, agent: &str, token: &str) -> Result<Task> {
        let task = self.task(id)?;
        ensure!(task.eligible(), "task {id} is closed or blocked");
        self.owned_claim(id, agent, token)?;
        let path = Path::new(&task.path);
        let dest = tasks::source_path(self.vault, path)?;
        let source =
            fs::read_to_string(&dest).with_context(|| format!("reading {}", dest.display()))?;
        ensure!(
            tasks::fingerprint(&source) == task.fingerprint,
            "task note changed during the update; retry after refreshing"
        );
        let updated = task.edit.complete(&source, self.settings);
        let parsed = task_in_note(&updated, self.settings, id)?;
        ensure!(
            parsed.status == Status::Done,
            "Obsidian Tasks settings must recognize [x] as done"
        );
        let completed = Task::from_note(id, &task.path, parsed, tasks::fingerprint(&updated));
        tasks::write_note(self.vault, path, Some(&source), &updated)?;
        self.db
            .execute("DELETE FROM claims WHERE task_id = ?", [id])?;
        Ok(completed)
    }

    pub fn add(
        &self,
        path: &Path,
        description: &str,
        id: Option<String>,
        priority: Priority,
        due: Option<NaiveDate>,
    ) -> Result<Task> {
        let description = description.trim();
        ensure!(
            !description.is_empty() && !description.contains(['\r', '\n', '\0']),
            "task description must be one nonempty line"
        );
        let dest = tasks::source_path(self.vault, path)?;
        let path_name = path
            .iter()
            .map(|part| part.to_str().context("note paths must be UTF-8"))
            .collect::<Result<Vec<_>>>()?
            .join("/");
        let id = match id {
            Some(id) => id,
            None => {
                self.db
                    .query_row("SELECT 'swarm-' || lower(hex(randomblob(8)))", [], |row| {
                        row.get(0)
                    })?
            }
        };
        ensure!(
            tasks::valid_id(&id),
            "task ID may contain letters, digits, underscores, and hyphens"
        );
        ensure!(
            !self.ids.contains_key(&id),
            "task ID {id} already exists in the vault"
        );
        let original = match fs::read_to_string(&dest) {
            Ok(source) => Some(source),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error).with_context(|| format!("reading {}", dest.display())),
        };
        let line = self.settings.new_line(&id, description, due, priority);
        let mut updated = original.clone().unwrap_or_default();
        let newline = if updated
            .find('\n')
            .is_some_and(|offset| updated[..offset].ends_with('\r'))
        {
            "\r\n"
        } else {
            "\n"
        };
        if !updated.is_empty() {
            if !updated.ends_with('\n') {
                updated.push_str(newline);
            }
            updated.push_str(newline);
        }
        updated.push_str(&line);
        updated.push_str(newline);
        let parsed = task_in_note(&updated, self.settings, &id)?;
        ensure!(
            parsed.status.open(),
            "Obsidian Tasks settings must recognize [ ] as open"
        );
        let added = Task::from_note(&id, &path_name, parsed, tasks::fingerprint(&updated));
        tasks::write_note(self.vault, path, original.as_deref(), &updated)?;
        Ok(added)
    }

    fn task(&self, id: &str) -> Result<&Task> {
        self.tasks
            .get(id)
            .with_context(|| format!("no unique #swarm task with ID {id:?}"))
    }

    fn owned_claim(&self, id: &str, agent: &str, token: &str) -> Result<&Claim> {
        state::validate_agent(agent)?;
        let claim = self
            .claims
            .get(id)
            .with_context(|| format!("task {id} has no active claim"))?;
        ensure!(
            claim.agent == agent && claim.token == token && claim.expires_at > state::now(),
            "claim for task {id} is expired or belongs to another worker"
        );
        Ok(claim)
    }
}

fn reconcile_claims(
    db: &Connection,
    tasks: &BTreeMap<String, Task>,
    ids: &HashMap<String, Option<Status>>,
) -> Result<HashMap<String, Claim>> {
    db.execute("DELETE FROM claims WHERE expires_at <= ?", [state::now()])?;
    let claims = {
        let mut statement = db.prepare("SELECT task_id, agent, token, expires_at FROM claims")?;
        statement
            .query_map([], |row| {
                Ok(Claim {
                    task_id: row.get(0)?,
                    agent: row.get(1)?,
                    token: row.get(2)?,
                    expires_at: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut valid = HashMap::new();
    let mut remove = db.prepare("DELETE FROM claims WHERE task_id = ?")?;
    for claim in claims {
        let closed = ids
            .get(&claim.task_id)
            .and_then(|status| *status)
            .is_some_and(|status| !status.open());
        let blocked = tasks
            .get(&claim.task_id)
            .is_some_and(|task| !task.eligible());
        // A missing or ambiguous task may be in the middle of an Obsidian move.
        // Its lease protects the ID until it expires or its owner releases it.
        if closed || blocked {
            remove.execute([claim.task_id])?;
        } else {
            valid.insert(claim.task_id.clone(), claim);
        }
    }
    Ok(valid)
}

fn compare_tasks(a: &&Task, b: &&Task) -> std::cmp::Ordering {
    (a.priority, a.due.is_none(), &a.due, &a.path, a.line).cmp(&(
        b.priority,
        b.due.is_none(),
        &b.due,
        &b.path,
        b.line,
    ))
}

fn task_in_note<'a>(source: &'a str, settings: &Settings, id: &str) -> Result<ParsedTask<'a>> {
    let mut matching = tasks::parse_note(source, settings)
        .into_iter()
        .filter(|task| task.id == Some(id) && task.opted_in && !task.multiple_ids);
    let task = matching
        .next()
        .context("task would be unreadable after the note update")?;
    ensure!(
        matching.next().is_none(),
        "task ID would be duplicated after the note update"
    );
    Ok(task)
}
