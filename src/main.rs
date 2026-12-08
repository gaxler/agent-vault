mod index;
mod markdown;
mod model;
mod semantic;
mod swarm;
mod vault;

use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::index::SearchMode;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Root directory of the vault
    #[arg(long, global = true, default_value = ".")]
    vault: PathBuf,

    /// Override the cache database path (must be outside the vault)
    #[arg(long, global = true)]
    db: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Coordinate agents through tasks and a durable mailbox
    Swarm(swarm::Swarm),
    /// Build or refresh the local vault index
    Index {
        /// Enable local semantic indexing for this vault
        #[arg(long)]
        embeddings: bool,
    },
    /// Find paragraphs by keyword or meaning
    Search {
        query: String,
        #[arg(long, value_enum, default_value_t = SearchMode::Keyword)]
        mode: SearchMode,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..))]
        limit: u32,
        /// Include notes one link away from the search hits
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=1))]
        expand_links: Option<u8>,
        /// Maximum related notes to return across all hits (default: 10)
        #[arg(long, requires = "expand_links", value_parser = clap::value_parser!(u32).range(1..))]
        related_limit: Option<u32>,
    },
    /// Find wikilinks and embeds pointing to a note or fragment
    Backlinks {
        target: String,
        #[arg(long)]
        json: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let open_vault = || vault::Vault::open(&cli.vault, cli.db);
    let mut output = io::stdout().lock();

    match cli.command {
        Command::Swarm(swarm) => swarm.run(open_vault, &mut output)?,
        Command::Index { embeddings } => {
            let vault = open_vault()?;
            let stats = index::refresh(&vault, embeddings)?;
            writeln!(
                output,
                "Indexed {} notes, {} paragraphs, and {} wikilinks ({} resolved).",
                stats.notes, stats.paragraphs, stats.links, stats.resolved_links
            )?;
            writeln!(
                output,
                "Refreshed {} notes and removed {}.",
                stats.refreshed, stats.removed
            )?;
            if let Some(embeddings) = stats.embeddings {
                writeln!(
                    output,
                    "Generated {} embeddings and reused {}.",
                    embeddings.generated, embeddings.reused
                )?;
            }
        }
        Command::Search {
            query,
            json,
            limit,
            mode,
            expand_links,
            related_limit,
        } => {
            let vault = open_vault()?;
            let related_limit = expand_links.map(|_| related_limit.unwrap_or(10));
            let results = index::search(&vault, &query, limit, mode, related_limit)?;
            if json {
                if results.related_notes.is_some() {
                    write_json(&mut output, &results)?;
                } else {
                    write_json(&mut output, &results.hits)?;
                }
            } else {
                for hit in &results.hits {
                    writeln!(
                        output,
                        "{}:{}-{}\n{}\n",
                        hit.path, hit.start_line, hit.end_line, hit.excerpt
                    )?;
                }
                if let Some(notes) = results.related_notes.filter(|notes| !notes.is_empty()) {
                    writeln!(output, "Related notes")?;
                    for note in notes {
                        let seed = &results.hits[note.seed_hit];
                        writeln!(
                            output,
                            "{} ({} from {}:{}, link at {}:{} {})",
                            note.path,
                            note.direction.as_str(),
                            seed.path,
                            seed.start_line,
                            note.source_path,
                            note.line,
                            note.link
                        )?;
                    }
                }
            }
        }
        Command::Backlinks { target, json } => {
            let vault = open_vault()?;
            let links = index::backlinks(&vault, &target)?;
            if json {
                write_json(&mut output, &links)?;
            } else {
                for link in links {
                    writeln!(output, "{}:{} {}", link.path, link.line, link.link)?;
                }
            }
        }
    }
    Ok(())
}

fn write_json(output: &mut impl Write, value: &impl serde::Serialize) -> Result<()> {
    serde_json::to_writer(&mut *output, value)?;
    writeln!(output)?;
    Ok(())
}
