use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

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
    assert_eq!(all.as_array().unwrap().len(), 2);
    assert_eq!(all[1]["link"], "![[Plan#^decision]]");
    assert_eq!(all[1]["fragment"], "^decision");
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
