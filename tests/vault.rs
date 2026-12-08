use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

struct Fixture {
    _temp: TempDir,
    vault: PathBuf,
    db: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let vault = temp.path().join("vault");
        let db = temp.path().join("cache/index.sqlite3");
        fs::create_dir(&vault).unwrap();
        Self {
            _temp: temp,
            vault,
            db,
        }
    }

    fn write(&self, path: &str, text: impl AsRef<[u8]>) {
        let path = self.vault.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_obsidian-cli"))
            .arg("--vault")
            .arg(&self.vault)
            .arg("--db")
            .arg(&self.db)
            .args(args)
            .output()
            .unwrap()
    }

    fn success(&self, args: &[&str]) -> Vec<u8> {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_slice(&self.success(args)).unwrap()
    }
}

#[test]
fn searches_paragraphs_with_source_locations_and_refreshes_after_edit() {
    let fixture = Fixture::new();
    let source = "---\r\naliases: [decoy]\r\n---\r\n# Operations\r\n## Retries\r\n\r\nRetry transient errors.\r\nRecord the attempt.\r\n\r\nFollow up later.";
    fixture.write("Jobs.md", source);
    fixture.write(".obsidian/Hidden.md", "decoy");
    fixture.success(&["index"]);
    assert_eq!(
        fs::read_to_string(fixture.vault.join("Jobs.md")).unwrap(),
        source
    );
    assert_eq!(
        fixture.json(&["search", "transient attempt", "--json"]),
        json!([{
            "path": "Jobs.md",
            "heading_path": ["Operations", "Retries"],
            "start_line": 7,
            "end_line": 8,
            "excerpt": "Retry transient errors.\r\nRecord the attempt."
        }])
    );
    assert_eq!(fixture.json(&["search", "decoy", "--json"]), json!([]));
    assert_eq!(fixture.json(&["search", "\"", "--json"]), json!([]));

    fixture.write("Jobs.md", "# Retries\n\nEscalate permanent errors.");
    fixture.success(&["index"]);
    assert_eq!(fixture.json(&["search", "transient", "--json"]), json!([]));
    assert_eq!(
        fixture.json(&["search", "permanent", "--json"])[0]["path"],
        "Jobs.md"
    );

    fixture.write("Invalid.md", [0xff]);
    assert!(!fixture.run(&["index"]).status.success());
    assert_eq!(
        fixture.json(&["search", "permanent", "--json"])[0]["path"],
        "Jobs.md"
    );
}

#[test]
fn expands_search_hits_to_distinct_related_notes_with_link_locations() {
    let fixture = Fixture::new();
    fixture.write(
        "Payments.md",
        "# Billing\n\nretryseed\n\nretryseed why\n\n[[Decision#Policy]] [[Decision]] [[Payments]] [[Z Seed]] [[Missing]] ![[Runbook]]",
    );
    fixture.write("Decision.md", "# Policy\n\n[[Payments]] [[Two Away]]");
    fixture.write("Runbook.md", "# Runner");
    fixture.write("Incidents/Outage.md", "\n\n[[Payments#Billing]]");
    fixture.write("Z Seed.md", "retryseed\n\n[[Decision]]");
    fixture.write("Two Away.md", "# Follow-up");
    fixture.success(&["index"]);

    let hits = fixture.json(&["search", "retryseed", "--json"]);
    let first_payment = hits
        .as_array()
        .unwrap()
        .iter()
        .position(|hit| hit["path"] == "Payments.md")
        .unwrap();
    assert_eq!(first_payment, 0);
    assert_eq!(hits.as_array().unwrap().len(), 3);

    let related = json!([
        {
            "path": "Decision.md",
            "seed_hit": first_payment,
            "direction": "outgoing",
            "source_path": "Payments.md",
            "line": 7,
            "link": "[[Decision#Policy]]",
            "fragment": "Policy"
        },
        {
            "path": "Runbook.md",
            "seed_hit": first_payment,
            "direction": "outgoing",
            "source_path": "Payments.md",
            "line": 7,
            "link": "![[Runbook]]",
            "fragment": null
        },
        {
            "path": "Incidents/Outage.md",
            "seed_hit": first_payment,
            "direction": "incoming",
            "source_path": "Incidents/Outage.md",
            "line": 3,
            "link": "[[Payments#Billing]]",
            "fragment": "Billing"
        }
    ]);
    assert_eq!(
        fixture.json(&["search", "retryseed", "--expand-links", "1", "--json"]),
        json!({ "hits": hits, "related_notes": related })
    );
    assert_eq!(
        fixture.json(&[
            "search",
            "retryseed",
            "--expand-links",
            "1",
            "--related-limit",
            "1",
            "--json",
        ]),
        json!({ "hits": hits, "related_notes": [related[0]] })
    );
    assert_eq!(
        fixture.json(&["search", "notfound", "--expand-links", "1", "--json"]),
        json!({ "hits": [], "related_notes": [] })
    );
    let text = fixture.success(&["search", "retryseed", "--expand-links", "1"]);
    assert!(String::from_utf8_lossy(&text).contains(
        "Incidents/Outage.md (incoming from Payments.md:3, link at Incidents/Outage.md:3 [[Payments#Billing]])"
    ));
}

#[test]
fn resolves_wikilinks_and_embeds_with_fragments() {
    let fixture = Fixture::new();
    fixture.write("A/Plan.md", "# Retries\n\nDecide later. ^decision");
    fixture.write("B/Plan.md", "# Retries\n\nOther plan.");
    fixture.write(
        "A/Source.md",
        "[[Plan#Retries|read]]\n\n![[Plan#^decision]]\n\n`[[Plan]]`",
    );
    fixture.write("Root.md", "[[Plan]]\n\n[[B/Plan]]\n\n[[Missing]]");
    fixture.success(&["index"]);
    assert_eq!(
        fixture.json(&["backlinks", "A/Plan#Retries", "--json"]),
        json!([{
            "path": "A/Source.md",
            "line": 1,
            "link": "[[Plan#Retries|read]]",
            "target_path": "A/Plan.md",
            "fragment": "Retries"
        }])
    );
    let all = fixture.json(&["backlinks", "A/Plan", "--json"]);
    assert_eq!(all.as_array().unwrap().len(), 3);
    assert_eq!(all[1]["link"], "![[Plan#^decision]]");
    assert_eq!(all[1]["fragment"], "^decision");
    assert_eq!(all[2]["path"], "Root.md");
    assert_eq!(
        fixture.json(&["backlinks", "B/Plan", "--json"])[0]["path"],
        "Root.md"
    );
    assert!(
        !fixture
            .run(&["backlinks", "Plan", "--json"])
            .status
            .success()
    );

    fixture.write("Missing.md", "# Newly added");
    fixture.success(&["index"]);
    assert_eq!(
        fixture.json(&["backlinks", "Missing", "--json"])[0]["path"],
        "Root.md"
    );
}

#[test]
fn rejects_database_inside_vault_before_creating_directories() {
    let mut fixture = Fixture::new();
    fixture.db = fixture.vault.join("cache/index.sqlite3");
    assert!(!fixture.run(&["index"]).status.success());
    assert!(!fixture.vault.join("cache").exists());
}

#[test]
fn resolves_duplicate_names_like_the_obsidian_fixture() {
    // Targets observed in the Obsidian 1.15.1 desktop metadata cache.
    let fixture = Fixture::new();
    for path in [
        "A/Plan.md",
        "A/Nested/Plan.md",
        "AA/Nested/Plan.md",
        "B/Plan.md",
        "Folder 2/Numbered.md",
        "Folder 10/Numbered.md",
    ] {
        fixture.write(path, "# Retries");
    }
    fixture.write(
        "A/Source.md",
        "[[Nested/Plan]]\n\n[[../B/Plan]]\n\n[[./Plan]]",
    );
    fixture.write("AA/Source.md", "[[Plan]]");
    fixture.write("Root.md", "[[Plan]]\n\n[[Numbered]]");
    fixture.success(&["index"]);

    for (target, source, raw) in [
        ("A/Nested/Plan", "A/Source.md", "[[Nested/Plan]]"),
        ("B/Plan", "A/Source.md", "[[../B/Plan]]"),
        ("A/Plan", "A/Source.md", "[[./Plan]]"),
        ("A/Plan", "Root.md", "[[Plan]]"),
        ("AA/Nested/Plan", "AA/Source.md", "[[Plan]]"),
        ("Folder 2/Numbered", "Root.md", "[[Numbered]]"),
    ] {
        let hits = fixture.json(&["backlinks", target, "--json"]);
        assert!(
            hits.as_array()
                .unwrap()
                .iter()
                .any(|hit| hit["path"] == source && hit["link"] == raw),
            "expected {source} {raw} to resolve to {target}"
        );
    }
    assert_eq!(
        fixture.json(&["backlinks", "Folder 10/Numbered", "--json"]),
        json!([])
    );
}

#[test]
fn refreshes_unchanged_links_when_a_target_is_added_moved_or_removed() {
    let fixture = Fixture::new();
    fixture.write("A/Plan.md", "Alpha content.");
    fixture.write("B/Plan.md", "Bravo content.");
    fixture.write("B/Source.md", "Searchable paragraph. [[Plan]]");
    fixture.success(&["index"]);
    assert_eq!(
        fixture.json(&["backlinks", "B/Plan", "--json"])[0]["path"],
        "B/Source.md"
    );

    fixture.write("Plan.md", "Root content.");
    let refreshed = fixture.success(&["index"]);
    assert!(String::from_utf8_lossy(&refreshed).contains("Refreshed 1 notes and removed 0."));
    assert_eq!(fixture.json(&["backlinks", "B/Plan", "--json"]), json!([]));
    assert_eq!(
        fixture.json(&["backlinks", "Plan.md", "--json"])[0]["path"],
        "B/Source.md"
    );

    fs::rename(
        fixture.vault.join("Plan.md"),
        fixture.vault.join("Archive.md"),
    )
    .unwrap();
    let refreshed = fixture.success(&["index"]);
    assert!(String::from_utf8_lossy(&refreshed).contains("Refreshed 1 notes and removed 1."));
    assert_eq!(
        fixture.json(&["search", "Root content", "--json"])[0]["path"],
        "Archive.md"
    );
    assert_eq!(
        fixture.json(&["backlinks", "B/Plan", "--json"])[0]["path"],
        "B/Source.md"
    );

    fs::remove_file(fixture.vault.join("B/Plan.md")).unwrap();
    fixture.success(&["index"]);
    assert_eq!(
        fixture.json(&["backlinks", "A/Plan", "--json"])[0]["path"],
        "B/Source.md"
    );
    assert_eq!(fixture.json(&["search", "Bravo", "--json"]), json!([]));

    let unchanged = fixture.success(&["index"]);
    assert!(String::from_utf8_lossy(&unchanged).contains("Refreshed 0 notes and removed 0."));
    assert_eq!(
        fixture.json(&["search", "searchable", "--json"])[0]["path"],
        "B/Source.md"
    );
}

#[test]
fn migrates_the_previous_cache_on_refresh() {
    let fixture = Fixture::new();
    fixture.write("Old.md", "New paragraph.");
    fs::create_dir_all(fixture.db.parent().unwrap()).unwrap();
    let db = Connection::open(&fixture.db).unwrap();
    let identity = format!("{:x}", {
        use sha2::{Digest, Sha256};
        Sha256::digest(
            fixture
                .vault
                .canonicalize()
                .unwrap()
                .as_os_str()
                .as_encoded_bytes(),
        )
    });
    db.execute_batch("
        PRAGMA application_id = 0x4f4e434c;
        PRAGMA user_version = 1;
        CREATE TABLE vault (identity TEXT NOT NULL);
        CREATE TABLE notes (path TEXT PRIMARY KEY);
        CREATE VIRTUAL TABLE paragraphs USING fts5(
            excerpt, path UNINDEXED, headings UNINDEXED, start_line UNINDEXED, end_line UNINDEXED
        );
        CREATE TABLE links (source_path TEXT, line INTEGER, raw TEXT, target_path TEXT, fragment TEXT);
        INSERT INTO notes VALUES ('Old.md');
        INSERT INTO paragraphs VALUES ('Old paragraph.', 'Old.md', '[]', 1, 1);
    ").unwrap();
    db.execute("INSERT INTO vault VALUES (?)", [&identity])
        .unwrap();
    drop(db);

    assert_eq!(
        fixture.json(&["search", "Old", "--json"])[0]["path"],
        "Old.md"
    );
    fixture.write("Bad.md", [0xff]);
    assert!(!fixture.run(&["index"]).status.success());
    assert_eq!(
        fixture.json(&["search", "Old", "--json"])[0]["path"],
        "Old.md"
    );

    fs::remove_file(fixture.vault.join("Bad.md")).unwrap();
    fixture.success(&["index"]);
    assert_eq!(
        fixture.json(&["search", "New", "--json"])[0]["path"],
        "Old.md"
    );
    assert_eq!(fixture.json(&["search", "Old", "--json"]), json!([]));
}

#[test]
fn hybrid_search_requires_opt_in_and_handles_empty_vaults() {
    let fixture = Fixture::new();
    fixture.success(&["index"]);

    let disabled = fixture.run(&["search", "example", "--mode", "hybrid", "--json"]);
    assert!(!disabled.status.success());
    assert!(String::from_utf8_lossy(&disabled.stderr).contains("index --embeddings"));
    assert!(
        !fixture
            .db
            .parent()
            .unwrap()
            .join("obsidian-cli-models")
            .exists()
    );

    fixture.success(&["index", "--embeddings"]);
    assert_eq!(
        fixture.json(&["search", "example", "--mode", "hybrid", "--json"]),
        json!([])
    );
    assert!(
        !fixture
            .db
            .parent()
            .unwrap()
            .join("obsidian-cli-models")
            .exists()
    );
}

#[test]
fn upgrades_version_two_without_reparsing_unchanged_notes() {
    let fixture = Fixture::new();
    fixture.write("Old.md", "Original paragraph.");
    fixture.success(&["index"]);
    let db = Connection::open(&fixture.db).unwrap();
    db.execute_batch(
        "
        DROP INDEX passage_embeddings;
        ALTER TABLE passages DROP COLUMN embedding_key;
        ALTER TABLE vault DROP COLUMN embedding_model;
        DROP TABLE embeddings;
        PRAGMA user_version = 2;
    ",
    )
    .unwrap();
    drop(db);

    assert_eq!(
        fixture.json(&["search", "original", "--json"])[0]["path"],
        "Old.md"
    );
    let output = fixture.success(&["index"]);
    assert!(String::from_utf8_lossy(&output).contains("Refreshed 0 notes and removed 0."));
    assert_eq!(
        fixture.json(&["search", "original", "--json"])[0]["path"],
        "Old.md"
    );
}

#[test]
#[ignore = "downloads and runs the BGE model"]
fn hybrid_search_with_bge() {
    let fixture = Fixture::new();
    let billing = "# Operations\n## Billing\n\nAutomatic retries were disabled after some customers were charged twice.\n\nTrack the receipt number before escalating.\n\n## [[Queues]]";
    fixture.write("Payments.md", billing);
    fixture.write(
        "Queues.md",
        "# Workers\n\nWorker job retry intervals back off after infrastructure errors.",
    );
    fixture.write(
        "Invoices.md",
        "# Accounting\n\nReview monthly subscription invoices and payment statements.",
    );
    fixture.write(
        "Config.md",
        "# Configuration\n\nPAYOUT_RECONCILER_V3 selects the settlement worker.",
    );
    fixture.success(&["index"]);
    let built = fixture.success(&["index", "--embeddings"]);
    assert!(String::from_utf8_lossy(&built).contains("Generated 5 embeddings and reused 0."));

    let paraphrase = "Why did we stop reattempting declined transactions?";
    assert_eq!(fixture.json(&["search", paraphrase, "--json"]), json!([]));
    let hits = fixture.json(&[
        "search", paraphrase, "--mode", "hybrid", "--json", "--limit", "1",
    ]);
    assert_eq!(
        hits,
        json!([{
            "path": "Payments.md",
            "heading_path": ["Operations", "Billing"],
            "start_line": 4,
            "end_line": 4,
            "excerpt": "Automatic retries were disabled after some customers were charged twice."
        }])
    );
    let expanded = fixture.json(&[
        "search",
        paraphrase,
        "--mode",
        "hybrid",
        "--json",
        "--limit",
        "1",
        "--expand-links",
        "1",
    ]);
    assert_eq!(
        expanded,
        json!({
            "hits": hits,
            "related_notes": [{
                "path": "Queues.md",
                "seed_hit": 0,
                "direction": "outgoing",
                "source_path": "Payments.md",
                "line": 8,
                "link": "[[Queues]]",
                "fragment": null
            }]
        })
    );
    let exact = fixture.json(&[
        "search",
        "PAYOUT_RECONCILER_V3",
        "--mode",
        "hybrid",
        "--json",
        "--limit",
        "1",
    ]);
    assert_eq!(exact[0]["path"], "Config.md");

    fixture.write("Payments.md", format!("\n\n{billing}"));
    let shifted = fixture.success(&["index"]);
    assert!(String::from_utf8_lossy(&shifted).contains("Generated 0 embeddings and reused 2."));
    let shifted_hit = fixture.json(&[
        "search", paraphrase, "--mode", "hybrid", "--json", "--limit", "1",
    ]);
    assert_eq!(shifted_hit[0]["start_line"], 6);

    fixture.write(
        "Payments.md",
        format!(
            "\n\n{}",
            billing.replace(
                "Track the receipt number before escalating.",
                "Confirm the invoice identifier before escalating.",
            )
        ),
    );
    let edited = fixture.success(&["index"]);
    assert!(String::from_utf8_lossy(&edited).contains("Generated 1 embeddings and reused 1."));

    fs::remove_file(fixture.vault.join("Payments.md")).unwrap();
    fixture.success(&["index"]);
    let after_delete = fixture.json(&["search", paraphrase, "--mode", "hybrid", "--json"]);
    assert!(
        after_delete
            .as_array()
            .unwrap()
            .iter()
            .all(|hit| hit["path"] != "Payments.md")
    );
    let db = Connection::open(&fixture.db).unwrap();
    let remaining: i64 = db
        .query_row("SELECT count(*) FROM embeddings", [], |row| row.get(0))
        .unwrap();
    assert_eq!(remaining, 3);
}
