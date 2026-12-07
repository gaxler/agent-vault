mod index;
mod markdown;
mod vault;

use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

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
    /// Build or refresh the local vault index
    Index,
    /// Find paragraphs by keyword
    Search {
        query: String,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..))]
        limit: u32,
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
    let vault = vault::Vault::open(&cli.vault, cli.db)?;
    let mut output = io::stdout().lock();

    match cli.command {
        Command::Index => {
            let stats = index::refresh(&vault)?;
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
        }
        Command::Search { query, json, limit } => {
            let hits = index::search(&vault, &query, limit)?;
            if json {
                write_json(&mut output, &hits)?;
            } else {
                for hit in hits {
                    writeln!(
                        output,
                        "{}:{}-{}\n{}\n",
                        hit.path, hit.start_line, hit.end_line, hit.excerpt
                    )?;
                }
            }
        }
        Command::Backlinks { target, json } => {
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
