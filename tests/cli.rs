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

#[test]
fn codex_state_links_are_skipped_like_session_links() {
    let temp = tempdir().unwrap();
    let home = temp.path();
    let dir = home.join(".codex");
    fs::create_dir_all(&dir).unwrap();
    let target = home.join("unrelated.sqlite");
    rusqlite::Connection::open(&target)
        .unwrap()
        .execute("CREATE TABLE private(value)", [])
        .unwrap();
    std::os::unix::fs::symlink(target, dir.join("state_99.sqlite")).unwrap();
    let output = cli(home)
        .args(["sync", "--agent", "codex", "--no-index"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        !walkdir::WalkDir::new(home.join("AgentArchive"))
            .into_iter()
            .filter_map(Result::ok)
            .any(|e| e.file_name() == "state.sqlite")
    );
}

#[test]
fn unpriced_csv_cost_is_empty_instead_of_zero() {
    let temp = tempdir().unwrap();
    pi_session(temp.path(), "a");
    let file = temp
        .path()
        .join("AgentArchive/hosts/a/pi/sessions/session.jsonl");
    let data = fs::read_to_string(&file)
        .unwrap()
        .replace("mimo-v2.5-pro", "no-such-price-fixture")
        .replace(r#","cost":{"total":0.01}"#, "");
    fs::write(file, data).unwrap();
    let out = cli(temp.path())
        .args(["stats", "--by", "model", "--csv"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(stdout.lines().nth(1).unwrap().split(',').nth(6), Some(""));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no price"));
}

#[test]
fn reindex_with_a_missing_archive_keeps_the_cache() {
    let temp = tempdir().unwrap();
    let home = temp.path();
    pi_session(home, "one");
    assert!(cli(home).arg("reindex").status().unwrap().success());
    fs::rename(home.join("AgentArchive"), home.join("saved")).unwrap();
    let result = cli(home).arg("reindex").output().unwrap();
    assert!(!result.status.success());
    let idx = agentarc::index::Index::open(&home.join(".cache/agentarc/index.sqlite")).unwrap();
    assert!(idx.session("one:pi:sess-pi").unwrap().is_some());
}

#[test]
fn init_reports_only_preexisting_configuration_as_unchanged() {
    let temp = tempdir().unwrap();
    for existing in [false, true] {
        let out = cli(temp.path()).args(["config", "init"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).contains("already existed"),
            existing
        );
    }
}

#[test]
fn a_broken_config_can_be_located_and_opened_for_repair() {
    let temp = tempdir().unwrap();
    let config = temp.path().join("broken.toml");
    fs::write(&config, "[invalid").unwrap();
    for action in ["path", "edit"] {
        let out = cli(temp.path())
            .env("AGENTARC_CONFIG", &config)
            .env("EDITOR", "/bin/cat")
            .args(["config", action])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stdout).contains(config.to_str().unwrap()));
    }
    assert_eq!(fs::read_to_string(config).unwrap(), "[invalid");
}
