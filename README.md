# obsidian-cli

A Rust CLI that indexes the Markdown files in an Obsidian vault and returns keyword matches and backlinks with source locations. Obsidian and the CLI can point at the same vault.

## Usage

Build and run with Cargo from this repository:

```sh
cargo run -- --vault /path/to/vault index
cargo run -- --vault /path/to/vault search 'retry policy' --json
cargo run -- --vault /path/to/vault backlinks 'Projects/Runner#Retries' --json
```

The vault defaults to the current directory. The index lives in the OS user cache directory under `obsidian-cli`. Use `--db /path/outside/the/vault/index.sqlite3` to choose a different location. Run `index` after editing, moving, adding, or deleting a note. Each run rebuilds the index in a single transaction.

- **Search** returns ranked Markdown paragraphs that contain all query terms. Each hit includes the vault-relative path, heading path, original excerpt, and inclusive 1-based line range. Use `--limit` to change the default of 20 results.
- **Backlinks** returns the source note, 1-based line, raw wikilink or embed, and target path. Add `#Heading` or `#^block-id` to filter by the exact fragment. Use a vault-relative path to disambiguate duplicate filenames.

The scanner reads UTF-8 Markdown and skips hidden files, hidden folders, and symlink entries. It skips YAML frontmatter when extracting paragraphs and links. The resolver supports note names, path-qualified targets, relative paths, heading and block fragments, and display text in wikilinks. It prefers a same-folder match for a short name and leaves other ambiguous or missing targets unresolved. Fragment text is preserved as written.

This first version supports keyword search and incoming wikilinks. Vector search, Markdown-link backlinks, graph traversal, and full Obsidian link-resolution parity are outside the current implementation.
