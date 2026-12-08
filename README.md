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
