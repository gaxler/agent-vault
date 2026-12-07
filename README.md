# obsidian-cli

A Rust CLI that indexes the Markdown files in an Obsidian vault and returns keyword matches and backlinks with source locations. Obsidian and the CLI can point at the same vault.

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
