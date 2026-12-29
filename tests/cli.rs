use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::tempdir;

fn cli(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agentarc"));
    command
        .env_clear()
        .env("HOME", home)
        .env("AGENTARC_OFFLINE", "1");
    command
}

fn pi_session(home: &Path, host: &str) {
    let dir = home
        .join("AgentArchive/hosts")
        .join(host)
        .join("pi/sessions");
    fs::create_dir_all(&dir).unwrap();
    fs::copy("tests/fixtures/pi/basic.jsonl", dir.join("session.jsonl")).unwrap();
}

#[test]
fn exporting_a_copy_counts_usage_in_that_session() {
    let temp = tempdir().unwrap();
    for host in ["a", "b"] {
        pi_session(temp.path(), host);
    }
    let output = cli(temp.path())
        .args(["export", "b:pi:sess-pi"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("| total tokens | 425 |")
    );
}

#[test]
fn exports_are_private_and_do_not_follow_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let temp = tempdir().unwrap();
    let home = temp.path();
    pi_session(home, "one");
    let original = home.join("original");
    let output = home.join("export.md");
    fs::write(&original, "preserve").unwrap();
    symlink(&original, &output).unwrap();
    let result = cli(home)
        .args(["export", "one:pi:sess-pi", "-o"])
        .arg(&output)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(fs::read_to_string(original).unwrap(), "preserve");
    assert!(output.symlink_metadata().unwrap().is_file());
    assert_eq!(output.metadata().unwrap().permissions().mode() & 0o077, 0);
}

#[test]
fn failed_backups_exit_unsuccessfully_even_without_indexing() {
    let temp = tempdir().unwrap();
    let dir = temp.path().join(".gemini/antigravity-cli/conversations");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("invalid.db"),
        b"this is not a valid SQLite database",
    )
    .unwrap();
    for extra in [Some("--no-index"), None] {
        let output = cli(temp.path())
            .args(["sync", "--agent", "antigravity-cli"])
            .args(extra)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("invalid.db"));
    }
}

#[test]
fn index_failures_are_reported_by_sync_and_reindex() {
    let temp = tempdir().unwrap();
    let dir = temp.path().join("AgentArchive/hosts/testhost/codex");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("state.sqlite"), "incomplete").unwrap();
    for action in ["sync", "reindex"] {
        let output = cli(temp.path()).arg(action).output().unwrap();
        assert!(!output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("state.sqlite"));
    }
}
