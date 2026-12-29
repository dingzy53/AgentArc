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
