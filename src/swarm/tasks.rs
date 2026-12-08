use std::fs;
use std::io::{ErrorKind, Write};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, ensure};
use chrono::{Local, NaiveDate};
use clap::ValueEnum;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::markdown::body_offset;
use crate::vault::{Vault, canonical_destination, is_markdown};

const PLUGIN_SETTINGS: &str = ".obsidian/plugins/obsidian-tasks-plugin/data.json";

#[derive(Clone, Copy, Debug, Default, Deserialize, ValueEnum)]
pub enum Format {
    #[default]
    #[serde(rename = "tasksPluginEmoji")]
    Emoji,
    #[serde(rename = "dataview")]
    Dataview,
}

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    task_format: Format,
    set_done_date: bool,
    global_filter: String,
    status_settings: Option<Statuses>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            task_format: Format::Emoji,
            set_done_date: true,
            global_filter: String::new(),
            status_settings: None,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Statuses {
    core_statuses: Vec<StatusSetting>,
    custom_statuses: Vec<StatusSetting>,
}

#[derive(Deserialize)]
struct StatusSetting {
    symbol: String,
    #[serde(rename = "type", default)]
    kind: Status,
}

impl Settings {
    pub fn load(vault: &Vault, format: Option<Format>) -> Result<Self> {
        let path = vault.root.join(PLUGIN_SETTINGS);
        let mut settings: Self = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("reading Tasks settings {}", path.display()))?,
            Err(error) if error.kind() == ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        };
        if let Some(format) = format {
            settings.task_format = format;
        }
        Ok(settings)
    }

    fn status(&self, symbol: &str) -> Status {
        if let Some(configured) = &self.status_settings
            && let Some(status) = configured
                .core_statuses
                .iter()
                .chain(&configured.custom_statuses)
                .find(|status| status.symbol == symbol)
        {
            return status.kind;
        }
        match symbol {
            " " => Status::Todo,
            "x" | "X" => Status::Done,
            "/" => Status::InProgress,
            "-" => Status::Cancelled,
            _ => Status::Unknown,
        }
    }

    pub fn new_line(
        &self,
        id: &str,
        description: &str,
        due: Option<NaiveDate>,
        priority: Priority,
    ) -> String {
        let mut line = format!("- [ ] {description}");
        let filter = self.global_filter.trim();
        if !filter.is_empty()
            && !line.contains(filter)
            && filter.starts_with('#')
            && filter
                .chars()
                .all(|ch| !ch.is_whitespace() && !ch.is_control())
        {
            line.push(' ');
            line.push_str(filter);
        }
        if !has_swarm_tag(description) {
            line.push_str(" #swarm");
        }
        match self.task_format {
            Format::Emoji => {
                if let Some(symbol) = priority.emoji() {
                    line.push_str(&format!(" {symbol}"));
                }
                if let Some(due) = due {
                    line.push_str(&format!(" 📅 {due}"));
                }
                line.push_str(&format!(" 🆔 {id}"));
            }
            Format::Dataview => {
                if priority != Priority::Normal {
                    line.push_str(&format!(" [priority:: {}]", priority.as_str()));
                }
                if let Some(due) = due {
                    line.push_str(&format!(" [due:: {due}]"));
                }
                line.push_str(&format!(" [id:: {id}]"));
            }
        }
        line
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum Status {
    #[default]
    #[serde(rename(deserialize = "TODO", serialize = "todo"))]
    Todo,
    #[serde(rename(deserialize = "IN_PROGRESS", serialize = "in_progress"))]
    InProgress,
    #[serde(rename(deserialize = "ON_HOLD", serialize = "on_hold"))]
    OnHold,
    #[serde(rename(deserialize = "DONE", serialize = "done"))]
    Done,
    #[serde(rename(deserialize = "CANCELLED", serialize = "cancelled"))]
    Cancelled,
    #[serde(rename(deserialize = "NON_TASK", serialize = "non_task"))]
    NonTask,
    #[serde(other, rename(serialize = "unknown"))]
    Unknown,
}

impl Status {
    pub fn open(self) -> bool {
        matches!(self, Self::Todo | Self::InProgress)
    }

    pub fn dependency_finished(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled | Self::NonTask)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Highest,
    High,
    Medium,
    #[default]
    Normal,
    Low,
    Lowest,
}

impl Priority {
    fn parse(value: &str) -> Self {
        match value {
            "🔺" | "highest" => Self::Highest,
            "⏫" | "high" => Self::High,
            "🔼" | "medium" => Self::Medium,
            "🔽" | "low" => Self::Low,
            "⏬" | "lowest" => Self::Lowest,
            _ => Self::Normal,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Highest => "highest",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Normal => "normal",
            Self::Low => "low",
            Self::Lowest => "lowest",
        }
    }

    fn emoji(self) -> Option<&'static str> {
        match self {
            Self::Highest => Some("🔺"),
            Self::High => Some("⏫"),
            Self::Medium => Some("🔼"),
            Self::Normal => None,
            Self::Low => Some("🔽"),
            Self::Lowest => Some("⏬"),
        }
    }
}

#[derive(Default)]
struct Fields<'a> {
    id: Option<&'a str>,
    multiple_ids: bool,
    priority: Priority,
    due: Option<&'a str>,
    done: Option<&'a str>,
    done_span: Option<Range<usize>>,
    dependencies: Vec<&'a str>,
    recurring: bool,
    delete_on_completion: bool,
}

pub struct ParsedTask<'a> {
    pub id: Option<&'a str>,
    pub multiple_ids: bool,
    pub status: Status,
    pub opted_in: bool,
    pub line: usize,
    pub description: &'a str,
    pub markdown: &'a str,
    pub due: Option<&'a str>,
    pub done: Option<&'a str>,
    pub priority: Priority,
    pub dependencies: Vec<&'a str>,
    pub recurring: bool,
    pub delete_on_completion: bool,
    pub edit: Edit,
}

pub struct Edit {
    checkbox: Range<usize>,
    metadata_end: usize,
    done_span: Option<Range<usize>>,
}

static CHECKBOX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[ \t>]*(?:[-*+]|[0-9]+[.)])[ \t]+\[(?P<status>[^\]])\][ \t]*").unwrap()
});
static BLOCK_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]+\^[A-Za-z0-9-]+$").unwrap());
static TRAILING_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[ \t])#[\p{L}\p{N}_/-]+$").unwrap());

static EMOJI_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:^|[ \t])(?:",
        r"(?P<priority>🔺|⏫|🔼|🔽|⏬)|",
        r"(?P<date_key>📅|📆|🗓|✅|⏳|⌛|🛫|➕|❌) *(?P<date>[0-9]{4}-[0-9]{2}-[0-9]{2})|",
        r"(?P<id_key>🆔|⛔) *(?P<id>[A-Za-z0-9_-]+(?: *, *[A-Za-z0-9_-]+)*)|",
        r"(?P<policy_key>🔁|🏁) *(?P<policy>[a-zA-Z0-9, !]+)",
        r")$"
    ))
    .unwrap()
});
static DATAVIEW_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?P<open>\[|\()(?P<key>id|priority|due|completion|dependsOn|repeat|onCompletion|",
        r"scheduled|start|created|cancelled):: *(?P<value>[^\[\]()]+)(?P<close>\]|\))$"
    ))
    .unwrap()
});

pub fn parse_note<'a>(source: &'a str, settings: &Settings) -> Vec<ParsedTask<'a>> {
    let start = body_offset(source);
    let mut line_starts = vec![0];
    line_starts.extend(source.match_indices('\n').map(|(offset, _)| offset + 1));

    Parser::new_ext(&source[start..], Options::ENABLE_TASKLISTS)
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            Event::Start(Tag::Item) => {
                let offset = start + range.start;
                let line = line_starts.partition_point(|&line_start| line_start <= offset);
                let rest = &source[offset..];
                let raw = rest.split('\n').next()?.trim_end_matches('\r');
                parse_line(raw, offset, line, settings)
            }
            _ => None,
        })
        .collect()
}

fn parse_line<'a>(
    raw: &'a str,
    offset: usize,
    line: usize,
    settings: &Settings,
) -> Option<ParsedTask<'a>> {
    let checkbox = CHECKBOX.captures(raw)?;
    let status = checkbox.name("status")?;
    let content_start = checkbox.get(0)?.end();
    let content = raw.get(content_start..)?.trim_end();
    let content = BLOCK_ID
        .find(content)
        .map_or(content, |block| &content[..block.start()]);
    let mut rest = content;
    let mut fields = Fields::default();
    while !rest.is_empty() {
        if let Some(tag) = TRAILING_TAG.find(rest) {
            rest = rest[..tag.start()].trim_end();
            continue;
        }
        let Some((start, key, value, span)) = field(rest, settings.task_format) else {
            break;
        };
        match key {
            "id" => {
                fields.multiple_ids |= fields.id.is_some();
                fields.id.get_or_insert(value);
            }
            "priority" => fields.priority = Priority::parse(value),
            "due" if valid_date(value).is_ok() => {
                fields.due.get_or_insert(value);
            }
            "done" if valid_date(value).is_ok() && fields.done.is_none() => {
                fields.done = Some(value);
                fields.done_span =
                    Some(offset + content_start + span.start..offset + content_start + span.end);
            }
            "depends" => fields.dependencies.extend(value.split(',').map(str::trim)),
            "repeat" => fields.recurring = true,
            "policy" => fields.delete_on_completion |= value.eq_ignore_ascii_case("delete"),
            _ => {}
        }
        rest = rest[..start].trim_end();
    }
    Some(ParsedTask {
        id: fields.id,
        multiple_ids: fields.multiple_ids,
        status: settings.status(status.as_str()),
        opted_in: has_swarm_tag(content),
        line,
        description: rest.trim(),
        markdown: raw,
        due: fields.due,
        done: fields.done,
        priority: fields.priority,
        dependencies: fields.dependencies,
        recurring: fields.recurring,
        delete_on_completion: fields.delete_on_completion,
        edit: Edit {
            checkbox: offset + status.start()..offset + status.end(),
            metadata_end: offset + content_start + content.len(),
            done_span: fields.done_span,
        },
    })
}

fn field(text: &str, format: Format) -> Option<(usize, &str, &str, Range<usize>)> {
    let captures = match format {
        Format::Emoji => EMOJI_FIELD.captures(text)?,
        Format::Dataview => DATAVIEW_FIELD.captures(text)?,
    };
    let start = captures.get(0)?.start();
    let (key, value) = match format {
        Format::Emoji => {
            if let Some(priority) = captures.name("priority") {
                ("priority", priority)
            } else if let Some(date) = captures.name("date_key") {
                (
                    match date.as_str() {
                        "📅" | "📆" | "🗓" => "due",
                        "✅" => "done",
                        _ => "other",
                    },
                    captures.name("date")?,
                )
            } else if let Some(id) = captures.name("id_key") {
                (
                    if id.as_str() == "🆔" {
                        "id"
                    } else {
                        "depends"
                    },
                    captures.name("id")?,
                )
            } else {
                (
                    if captures.name("policy_key")?.as_str() == "🔁" {
                        "repeat"
                    } else {
                        "policy"
                    },
                    captures.name("policy")?,
                )
            }
        }
        Format::Dataview => {
            let open = captures.name("open")?.as_str();
            let close = captures.name("close")?.as_str();
            if (open == "[") != (close == "]") {
                return None;
            }
            let key = match captures.name("key")?.as_str() {
                "completion" => "done",
                "dependsOn" => "depends",
                "onCompletion" => "policy",
                key => key,
            };
            (key, captures.name("value")?)
        }
    };
    let trimmed = value.as_str().trim_end();
    match key {
        "id" if !valid_id(trimmed) => return None,
        "depends" if !trimmed.split(',').map(str::trim).all(valid_id) => return None,
        _ => {}
    }
    Some((
        start,
        key,
        trimmed,
        value.start()..value.start() + trimmed.len(),
    ))
}

fn has_swarm_tag(text: &str) -> bool {
    let mut in_link = 0;
    for (event, range) in Parser::new_ext(text, Options::ENABLE_WIKILINKS).into_offset_iter() {
        match event {
            Event::Start(Tag::Link { .. } | Tag::Image { .. }) => in_link += 1,
            Event::End(TagEnd::Link | TagEnd::Image) => in_link -= 1,
            Event::Text(_)
                if in_link == 0
                    && text[range]
                        .split_whitespace()
                        .any(|word| word.eq_ignore_ascii_case("#swarm")) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-'))
}

pub fn valid_date(value: &str) -> Result<NaiveDate> {
    let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").context("date must use YYYY-MM-DD")?;
    ensure!(
        value.len() == 10 && date.to_string() == value,
        "date must use YYYY-MM-DD"
    );
    Ok(date)
}

pub fn source_path(vault: &Vault, path: &Path) -> Result<PathBuf> {
    ensure!(is_markdown(path)
        && path.components().all(|part| matches!(part, Component::Normal(name) if !name.to_string_lossy().starts_with('.'))),
        "use a visible vault-relative Markdown path"
    );
    let dest = vault.root.join(path);
    ensure!(
        canonical_destination(&dest)? == dest,
        "task note must be inside the vault and cannot use a symlink"
    );
    Ok(dest)
}

impl Edit {
    pub fn complete(&self, source: &str, settings: &Settings) -> String {
        let mut updated = source.to_owned();
        if settings.set_done_date {
            let date = Local::now().date_naive().to_string();
            if let Some(span) = &self.done_span {
                updated.replace_range(span.clone(), &date);
            } else {
                let field = match settings.task_format {
                    Format::Emoji => format!(" ✅ {date}"),
                    Format::Dataview => format!(" [completion:: {date}]"),
                };
                updated.insert_str(self.metadata_end, &field);
            }
        }
        updated.replace_range(self.checkbox.clone(), "x");
        updated
    }
}

pub fn fingerprint(source: &str) -> [u8; 32] {
    Sha256::digest(source.as_bytes()).into()
}

pub fn write_note(vault: &Vault, path: &Path, original: Option<&str>, updated: &str) -> Result<()> {
    let dest = source_path(vault, path)?;
    let parent = dest.parent().context("missing task note directory")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(updated.as_bytes())?;
    if let Some(original) = original {
        let permissions = fs::metadata(&dest)?.permissions();
        ensure!(!permissions.readonly(), "task note is read-only");
        temp.as_file().set_permissions(permissions)?;
        ensure!(
            fs::read(&dest)? == original.as_bytes(),
            "task note changed during the update; retry after refreshing"
        );
        temp.persist(&dest)
            .with_context(|| format!("updating {}", dest.display()))?;
    } else {
        temp.persist_noclobber(&dest)
            .with_context(|| format!("creating {}", dest.display()))?;
    }
    Ok(())
}
