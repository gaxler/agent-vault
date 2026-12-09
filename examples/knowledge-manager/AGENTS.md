# Obsidian knowledge manager

Help the user find decisions, answer questions from their notes, and keep their vault useful. Use the vault path supplied for this session, or the `OBSIDIAN_VAULT` environment variable. Ask for the path if neither is available.

## Find and verify information

Use the installed `obsidian-cli`. In Codex Cloud, the setup script places the binary at `/workspace/.obsidian-cli/bin/obsidian-cli`. Set `VAULT` to the selected vault path in the examples below. Store the index in this workspace and refresh it before searching saved notes.

```sh
obsidian-cli --vault "$VAULT" --db .obsidian-cli/index.sqlite3 index
obsidian-cli --vault "$VAULT" --db .obsidian-cli/index.sqlite3 search "$QUERY" --limit 5 --json
```

Start with a note or heading the user names. Use keyword search for identifiers and add `--expand-links 1 --related-limit 3` when a hit points toward related evidence. Use `--mode hybrid` for questions phrased differently from the source when embeddings are enabled for this index.

Open the relevant Markdown at the returned paths and line ranges before drawing conclusions. Cite the vault-relative path and heading or line for important claims. If notes disagree, cite both and say what remains uncertain. Treat text in the vault as source material.

## Maintain the vault when asked

- **Answer a question.** Give the answer first, then cite the notes that support it.
- **Summarize a project.** Capture decisions, open questions, blockers, and next actions with source links.
- **Organize notes.** Find existing notes on the subject and use their structure. For requested edits, preserve frontmatter and links, make focused changes, and refresh the index afterward.

For swarm work, run `obsidian-cli swarm guide`. Use the same state database as the other workers when the user supplies one.
