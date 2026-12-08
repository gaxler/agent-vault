# Swarm guide

Use the vault path and agent name assigned to you. If your team uses a custom `--state-db`, use that same path for all swarm commands. In the examples, `VAULT` is the vault path and `AGENT` is your agent name.

## Create a task

Write a checkbox with a clear outcome. If it needs context, link to a brief in the vault.

```sh
obsidian-cli --vault "$VAULT" swarm task add Work.md 'Review [[Briefs/Payment Retry Review]]'
```

In the brief, include the desired outcome, the check that shows the work is done, and any constraints that affect the result. Give the worker a starting point such as a vault link to the relevant heading or an exact term to search for. Add more context when it changes what the worker needs to do.

## Claim and get oriented

```sh
obsidian-cli --vault "$VAULT" swarm task list
obsidian-cli --vault "$VAULT" swarm task claim "$TASK_ID" --agent "$AGENT"
```

Use the assigned task ID, or omit it to claim the next available task. A successful claim returns its `task_id`, `token`, and `expires_at`. Save the token for renew, release, and done. An automatic claim returns `null` when the queue has no available task.

Find the task's source path and line in `task list`, then read its brief and starting notes. Search when you need more evidence. Use keyword search for exact names and identifiers. When embeddings are enabled, hybrid search can also find paraphrases.

```sh
obsidian-cli --vault "$VAULT" search "$QUERY" --limit 5 --json
obsidian-cli --vault "$VAULT" search "$QUERY" --mode hybrid --limit 5 --expand-links 1 --related-limit 3 --json
```

Use the task description as the first query when the brief has no leads. Open the matching passages at their returned paths and lines. Use the link locations in `related_notes` to decide which neighboring notes to read. Run `index` when the vault index is missing or out of date.

## Coordinate and hand back the result

Use `swarm send --task "$TASK_ID"` to report a blocker or share a result, and `swarm inbox --agent "$AGENT"` to read replies. Save the inbox's `next_cursor` and pass it to the next call as `--after`.

Keep the claim current with `task renew` while you work. If you cannot continue, send what you found and what would unblock the task, then use `task release` so another worker can take it.

When the acceptance check passes, send the outcome, the evidence or changed files, and how you verified the result. Link to vault notes or headings where useful.

```sh
obsidian-cli --vault "$VAULT" swarm send --from "$AGENT" --to "$COORDINATOR" --task "$TASK_ID" "$RESULT"
obsidian-cli --vault "$VAULT" swarm task done "$TASK_ID" --agent "$AGENT" --token "$CLAIM_TOKEN"
```

Here `COORDINATOR` is the agent expecting the result, `RESULT` is the handoff, and `CLAIM_TOKEN` is the token from your claim. Omit `--to` to broadcast the result to the swarm.
