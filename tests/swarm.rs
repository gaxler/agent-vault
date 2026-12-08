use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

struct Fixture {
    temp: TempDir,
    vault: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let vault = temp.path().join("vault");
        fs::create_dir(&vault).unwrap();
        let state = temp.path().join("state/swarm.sqlite3");
        Self { temp, vault, state }
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.vault.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_obsidian-cli"));
        command
            .arg("--vault")
            .arg(&self.vault)
            .arg("--db")
            .arg(self.temp.path().join("cache/index.sqlite3"))
            .args(["swarm", "--state-db"])
            .arg(&self.state)
            .args(args);
        command
    }

    fn json(&self, args: &[&str]) -> Value {
        success(self.command(args).output().unwrap())
    }

    fn rejected(&self, args: &[&str]) {
        let output = self.command(args).output().unwrap();
        assert!(
            !output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    fn claim(&self, id: &str, agent: &str) -> Value {
        self.json(&["task", "claim", id, "--agent", agent])
    }
}

fn success(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn completes_the_same_task_after_its_note_moves() {
    let f = Fixture::new();
    let before = "\u{feff}---\r\nstatus: draft\r\n---\r\n# Inbox\r\n\r\n- [ ] Review [[Payment#Retries]] #task #swarm ⏫ 📅 2026-12-15 🆔 retry-01 ^anchor  \r\n\r\nUser notes.\r\n";
    f.write("Work.md", before);
    let task = &f.json(&["task", "list"])["tasks"][0];
    assert_eq!(task["id"], "retry-01");
    assert_eq!(task["path"], "Work.md");
    assert_eq!(task["line"], 6);
    assert_eq!(task["due"], "2026-12-15");
    assert_eq!(task["priority"], "high");
    assert_eq!(task["available"], true);

    let claim = f.claim("retry-01", "worker");
    let token = claim["token"].as_str().unwrap();
    fs::rename(f.vault.join("Work.md"), f.vault.join("Moved.md")).unwrap();
    f.write(
        "Moved.md",
        &before.replace("User notes.", "Updated by Obsidian."),
    );
    let listed = f.json(&["task", "list"]);
    assert_eq!(listed["tasks"][0]["path"], "Moved.md");
    assert_eq!(listed["tasks"][0]["claim"]["agent"], "worker");
    assert!(listed["tasks"][0]["claim"].get("token").is_none());
    let renewed = f.json(&[
        "task",
        "renew",
        "retry-01",
        "--agent",
        "worker",
        "--token",
        token,
        "--lease-seconds",
        "600",
    ]);
    assert_eq!(renewed["token"], token);
    assert!(renewed["expires_at"].as_i64() > claim["expires_at"].as_i64());

    let done = f.json(&[
        "task", "done", "retry-01", "--agent", "worker", "--token", token,
    ]);
    let date = done["done_date"].as_str().unwrap();
    assert_eq!(done["status"], "done");
    assert_eq!(done["path"], "Moved.md");
    let expected = before
        .replace("[ ]", "[x]")
        .replace(" ^anchor", &format!(" ✅ {date} ^anchor"))
        .replace("User notes.", "Updated by Obsidian.");
    assert_eq!(
        fs::read_to_string(f.vault.join("Moved.md")).unwrap(),
        expected
    );
    let listed = f.json(&["task", "list"]);
    assert_eq!(listed["tasks"][0]["claim"], Value::Null);
    assert_eq!(f.json(&["task", "claim", "--agent", "other"]), Value::Null);
}

#[test]
fn one_worker_claims_and_expiration_and_human_completion_clear_the_lease() {
    let f = Fixture::new();
    let open = "- [ ] Work on this #swarm 🆔 example\n";
    f.write("Work.md", open);
    let workers: Vec<_> = ["one", "two"]
        .into_iter()
        .map(|agent| {
            f.command(&["task", "claim", "example", "--agent", agent])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let results: Vec<_> = workers
        .into_iter()
        .map(|child| child.wait_with_output().unwrap())
        .collect();
    assert_eq!(
        results
            .iter()
            .filter(|output| output.status.success())
            .count(),
        1
    );
    for failure in results.iter().filter(|output| !output.status.success()) {
        assert!(String::from_utf8_lossy(&failure.stderr).contains("already claimed"));
    }
    let original = success(
        results
            .into_iter()
            .find(|output| output.status.success())
            .unwrap(),
    );
    let agent = original["agent"].as_str().unwrap();
    let stale = original["token"].as_str().unwrap();
    let db = Connection::open(&f.state).unwrap();
    db.execute("UPDATE claims SET expires_at = 0", []).unwrap();

    let replacement = f.claim("example", agent);
    let token = replacement["token"].as_str().unwrap();
    assert_ne!(token, stale);
    f.rejected(&[
        "task", "done", "example", "--agent", agent, "--token", stale,
    ]);
    f.rejected(&[
        "task", "release", "example", "--agent", "intruder", "--token", token,
    ]);
    assert_eq!(fs::read_to_string(f.vault.join("Work.md")).unwrap(), open);

    f.write(
        "Work.md",
        "- [x] Work on this #swarm 🆔 example ✅ 2026-12-08\n",
    );
    f.rejected(&[
        "task", "renew", "example", "--agent", agent, "--token", token,
    ]);
    let count: i64 = db
        .query_row("SELECT count(*) FROM claims", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
    let list = f.json(&["task", "list"]);
    assert_eq!(list["tasks"][0]["status"], "done");
    assert_eq!(list["tasks"][0]["claim"], Value::Null);

    f.write("Work.md", open);
    let latest = f.claim("example", "reviewer");
    let latest = latest["token"].as_str().unwrap();
    assert_ne!(latest, token);
    f.json(&[
        "task", "release", "example", "--agent", "reviewer", "--token", latest,
    ]);
    assert_eq!(f.json(&["task", "list"])["tasks"][0]["available"], true);
}

#[test]
fn reads_plugin_settings_and_writes_the_dataview_format() {
    let f = Fixture::new();
    f.write(
        ".obsidian/plugins/obsidian-tasks-plugin/data.json",
        r##"{"taskFormat":"dataview","globalFilter":"#task","setDoneDate":true}"##,
    );
    let added = f.json(&[
        "task",
        "add",
        "Projects/Inbox.md",
        "Review [[Evidence]]",
        "--id",
        "inspect-1",
        "--priority",
        "high",
        "--due",
        "2026-12-15",
    ]);
    assert_eq!(added["id"], "inspect-1");
    assert_eq!(
        added["markdown"],
        "- [ ] Review [[Evidence]] #task #swarm [priority:: high] [due:: 2026-12-15] [id:: inspect-1]"
    );

    let claim = f.claim("inspect-1", "analyst");
    let token = claim["token"].as_str().unwrap();
    let done = f.json(&[
        "task",
        "complete",
        "inspect-1",
        "--agent",
        "analyst",
        "--token",
        token,
    ]);
    let date = done["done_date"].as_str().unwrap();
    assert_eq!(
        fs::read_to_string(f.vault.join("Projects/Inbox.md")).unwrap(),
        format!(
            "- [x] Review [[Evidence]] #task #swarm [priority:: high] [due:: 2026-12-15] [id:: inspect-1] [completion:: {date}]\n"
        )
    );
}

#[test]
fn excludes_unmanaged_tasks_and_respects_dependencies_and_statuses() {
    let f = Fixture::new();
    f.write(
        "Work.md",
        "# Work

- [ ] Human work first 🆔 prerequisite
- [ ] Follow up #swarm ⛔ prerequisite 🆔 dependent
- [ ] Forgot my ID #swarm
- [ ] Copied #swarm 🆔 duplicate
- [ ] A second task with the same ID 🆔 duplicate
- [ ] Daily #swarm 🔁 every day 🆔 recurring
- [ ] Auto delete #swarm 🏁 delete 🆔 auto-delete
- [ ] Documentation `#swarm` 🆔 example

```markdown
- [ ] Example #swarm 🆔 fenced
```
",
    );
    let listed = f.json(&["task", "list"]);
    assert_eq!(listed["tasks"].as_array().unwrap().len(), 3);
    let dependent = listed["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|task| task["id"] == "dependent")
        .unwrap();
    assert_eq!(dependent["blocked_by"], json!(["prerequisite"]));
    let reasons: Vec<_> = listed["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|issue| issue["reason"].as_str().unwrap())
        .collect();
    assert_eq!(reasons, ["missing_id", "duplicate_id"]);
    assert_eq!(f.json(&["task", "claim", "--agent", "worker"]), Value::Null);

    let note = fs::read_to_string(f.vault.join("Work.md"))
        .unwrap()
        .replace("[ ] Human work", "[x] Human work");
    f.write("Work.md", &note);
    let claim = f.json(&["task", "claim", "--agent", "worker"]);
    assert_eq!(claim["task_id"], "dependent");
}

#[test]
fn messages_persist_and_can_be_resumed_with_a_cursor() {
    let f = Fixture::new();
    let mut send = f
        .command(&[
            "send", "--from", "planner", "--to", "worker", "--task", "retry-01", "--stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    send.stdin
        .take()
        .unwrap()
        .write_all(b"Please review\n[[Payments#Retries]]\n")
        .unwrap();
    let first = success(send.wait_with_output().unwrap());
    assert_eq!(first["body"], "Please review\n[[Payments#Retries]]\n");
    f.json(&["send", "--from", "planner", "Broadcast"]);
    let work = f.json(&["inbox", "--agent", "worker", "--limit", "1"]);
    assert_eq!(work["messages"], json!([first]));
    let cursor = work["next_cursor"].to_string();
    let unread = f.json(&["inbox", "--agent", "worker", "--after", &cursor]);
    assert_eq!(unread["messages"][0]["body"], "Broadcast");
    let other = f.json(&["inbox", "--agent", "other"]);
    assert_eq!(other["messages"].as_array().unwrap().len(), 1);
    f.rejected(&["send", "--from", "other", "--reply-to", &cursor, "Guess"]);

    let sleeping = f
        .command(&[
            "inbox",
            "--agent",
            "planner",
            "--after",
            &unread["next_cursor"].to_string(),
            "--wait-seconds",
            "5",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let reply = f.json(&[
        "send",
        "--from",
        "worker",
        "--reply-to",
        &cursor,
        "Reviewed",
    ]);
    assert_eq!(reply["recipient"], "planner");
    assert_eq!(reply["task_id"], "retry-01");
    let delivered = success(sleeping.wait_with_output().unwrap());
    assert_eq!(delivered["messages"], json!([reply]));
}

#[test]
fn guide_prints_the_bundled_markdown_without_opening_vault_or_state() {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("missing-vault");
    let state = temp.path().join("state/swarm.sqlite3");
    let output = Command::new(env!("CARGO_BIN_EXE_obsidian-cli"))
        .current_dir(temp.path())
        .arg("--vault")
        .arg(&vault)
        .args(["swarm", "--state-db"])
        .arg(&state)
        .arg("guide")
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, include_bytes!("../docs/swarm-guide.md"));
    assert!(!state.parent().unwrap().exists());
}

#[test]
fn guide_prints_the_current_override_file() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("experiment guide.md");
    for markdown in [
        "# First version\n",
        "# Revised version\n\nTry a shorter brief.\n",
    ] {
        fs::write(&file, markdown).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_obsidian-cli"))
            .current_dir(temp.path())
            .args(["swarm", "guide", "--file", "experiment guide.md"])
            .output()
            .unwrap();

        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, markdown.as_bytes());
    }
}
