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
