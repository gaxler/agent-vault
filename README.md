# obsidian-cli

A Rust CLI that indexes the Markdown files in an Obsidian vault and returns keyword and semantic matches and backlinks with source locations. Obsidian and the CLI can point at the same vault.

## Usage

Build and run with Cargo from this repository:

```sh
cargo run -- --vault /path/to/vault index
cargo run -- --vault /path/to/vault search 'retry policy' --json
cargo run -- --vault /path/to/vault backlinks 'Projects/Runner#Retries' --json
```

The vault defaults to the current directory. The index lives in the OS user cache directory under `obsidian-cli`. Use `--db /path/outside/the/vault/index.sqlite3` to choose a different location. Run `index` after editing, moving, adding, or deleting a note. Each refresh scans and hashes the Markdown files, reparses new and edited notes, and removes entries for deleted notes in a single transaction. Adding, moving, or deleting a note also rechecks outgoing links with a matching target name. The first refresh upgrades indexes created by the previous version.

- **Search** returns ranked Markdown paragraphs that contain all query terms. Each hit includes the vault-relative path, heading path, original excerpt, and inclusive 1-based line range. Use `--limit` to change the default of 20 results.
- **Backlinks** returns the source note, 1-based line, raw wikilink or embed, and target path. Add `#Heading` or `#^block-id` to filter by the exact fragment. Use a vault-relative path to disambiguate duplicate filenames.

The scanner reads UTF-8 Markdown and skips hidden files, hidden folders, and symlink entries. It skips YAML frontmatter when extracting paragraphs and links. The resolver supports note names, path-qualified targets, relative paths, heading and block fragments, and display text in wikilinks. It tries a vault-relative match first. For duplicate short names and partial paths, it prefers nearby folders and uses natural path order to break ties. A relative link starting with `./` or `../` resolves from the source folder. If a backlink query uses an ambiguous short name, supply its full vault-relative path. Fragment text is preserved as written.

Link resolution has been checked against the Obsidian 1.15.1 desktop app on a fixture vault with duplicate note names, relative paths, and heading and block references. The Rust integration tests cover representative cases from that comparison.

## Follow links from search results

```sh
cargo run -- --vault /path/to/vault search 'retry policy' --expand-links 1 --related-limit 5 --json
```

With `--expand-links 1`, JSON returns an object with `hits` and `related_notes` arrays. Each related note includes its `path`, the zero-based `seed_hit` index into `hits`, the link `direction` relative to that hit, and the link's `source_path`, 1-based `line`, original `link` text, and optional `fragment`.

Expansion checks all resolved wikilinks and embeds in and out of each matched note. It skips notes already in `hits` and returns each related path once. The first connection wins in hit order, with outgoing links first for each hit, then path and line order. `--related-limit` caps the total related notes across all hits and defaults to 10. `--limit` controls the number of paragraph hits separately. The feature works with keyword and hybrid search.

## Hybrid search

```sh
cargo run --release -- --vault /path/to/vault index --embeddings
cargo run --release -- --vault /path/to/vault search --mode hybrid 'why did we stop retrying payments?' --json
```

The first command enables embeddings for this vault. Later runs of `index` keep them up to date. The CLI embeds each paragraph with its note title and heading path, and reuses embeddings when that text stays the same. The model reads up to 512 tokens per input. Keyword search covers the full paragraph. JSON results use the same fields as keyword search.

The CLI downloads the English BGE small v1.5 model on first use and caches its files beside the database, outside the vault. Embeddings and queries run locally on the CPU. Once the model files are cached, hybrid search works offline. Each hybrid query combines SQLite keyword ranking with an exact vector scan, so query cost grows with the number of indexed passages. Linux source builds require the OpenSSL development headers.

To run the integration test that downloads and exercises the real model:

```sh
cargo test --release --test vault hybrid_search_with_bge -- --ignored
```

## Use Codex as a knowledge manager

Install the CLI from a checkout of this repository.

```sh
cargo install --locked --path .
```

Open `examples/knowledge-manager` as a local Codex project and give the agent the absolute path to your Obsidian vault. In the Codex CLI, run this from the repository root with your actual vault path.

```sh
export OBSIDIAN_VAULT="$HOME/Notes"
codex -C examples/knowledge-manager --add-dir "$OBSIDIAN_VAULT"
```

The project instructions give Codex a workflow for answering questions with citations, summarizing projects, and maintaining notes when asked. The search index stays in the knowledge-manager workspace under `.obsidian-cli/`. Start with a prompt such as “Summarize the decisions about payment retries and link to the source notes.” [Knowledge manager instructions](examples/knowledge-manager/AGENTS.md)

### Set up a reusable Codex Cloud environment

In Codex, choose **Work in → Cloud → Select environment → Create environment** and attach this repository. Name the environment **Obsidian Knowledge Manager**. Run the setup script from the repository root during environment setup.

```sh
bash scripts/setup-codex-cloud.sh
```

The script uses Cargo or installs a minimal Rust toolchain when Cargo is unavailable. Linux source builds require a C compiler, `pkg-config`, and the OpenSSL development headers. The default binary path works from any directory in the cloud workspace.

```sh
/workspace/.obsidian-cli/bin/obsidian-cli --version
/workspace/.obsidian-cli/bin/obsidian-cli swarm guide
```

Publish the environment once setup succeeds. For a knowledge-manager chat, give Codex the path of a vault directory available in that environment and ask it to follow `examples/knowledge-manager/AGENTS.md`. You can attach a separate private repository containing a vault copy you choose to use in Cloud.

## Swarm onboarding

Give each agent the vault path and tell it to run `obsidian-cli swarm guide`. The command prints Markdown to stdout and works before the agent has selected a vault.

Edit the bundled guide in [`docs/swarm-guide.md`](docs/swarm-guide.md). Try changes with an existing binary by passing the edited file.

```sh
obsidian-cli swarm guide --file docs/swarm-guide.md
```

## Swarm tasks in Obsidian

Add a checkbox with an Obsidian Tasks ID and the `#swarm` tag to a vault note.

```markdown
- [ ] Review [[Projects/Payments#Retries]] #task #swarm ⏫ 📅 2026-12-15 🆔 swarm-retry-01
```

Use a Tasks query to track the work in Obsidian.

```tasks
not done
tags include #swarm
sort by due
```

The CLI uses the Tasks plugin's selected emoji or Dataview format and completion-date setting. In Dataview format, the example uses `[priority:: high] [due:: 2026-12-15] [id:: swarm-retry-01]`. The `--task-format` flag overrides format detection. Keep any tag your Tasks global filter requires. The CLI reports missing or duplicate IDs in `task list` so you can fix them in the source note.

```sh
obsidian-cli --vault ~/Notes swarm task list
obsidian-cli --vault ~/Notes swarm task add Work.md 'Check [[Incident Report]]' --priority high
obsidian-cli --vault ~/Notes swarm task claim swarm-retry-01 --agent reviewer
obsidian-cli --vault ~/Notes swarm task done swarm-retry-01 --agent reviewer --token "$CLAIM_TOKEN"
```

Swarm task and message commands print JSON. Save the token returned by `task claim` and pass it to `task renew`, `task release`, or `task done`. A claim lasts five minutes by default. Use `--lease-seconds` to adjust the duration. Omitting the task ID from `task claim` selects the next available task by priority, due date, and source location, or returns `null` when none are available.

Task commands refresh directly from Markdown. Completing a task in a Tasks query clears its claim on the next refresh. Completing it through the CLI updates the source checkbox. The CLI follows the ID when a task moves and checks the file for intervening edits before replacing it. Dependencies use Tasks IDs, and a task becomes available after its dependencies finish. Complete recurring or delete-on-completion tasks in Obsidian to apply the plugin's completion behavior.

## Swarm messages

```sh
obsidian-cli --vault ~/Notes swarm send --from planner --to reviewer --task swarm-retry-01 'Check the incident report'
obsidian-cli --vault ~/Notes swarm inbox --agent reviewer --after 0 --wait-seconds 30
obsidian-cli --vault ~/Notes swarm send --from reviewer --reply-to 1 'Found the decision in [[Payment Incident#Outcome]]'
```

Omit `--to` to broadcast. Use `--stdin` for a multiline message. Inbox results include `next_cursor`, which you can pass back as `--after` to resume reading. Direct replies inherit the recipient and task context from the original message.

Workers on the same machine share one durable SQLite database per vault. The default location is `obsidian-cli/swarm` under the OS user data directory, outside the vault and the rebuildable search cache. If you set `--state-db`, use the same path for every worker in the queue.
