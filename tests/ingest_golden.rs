use agentarc::config::Config;
use agentarc::index::{Filters, Index, IngestOptions};
use agentarc::model::Agent;
use rusqlite::{Connection, params};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn field_varint(number: u32, value: u64) -> Vec<u8> {
    let mut out = varint((number as u64) << 3);
    out.extend(varint(value));
    out
}

fn field_bytes(number: u32, value: &[u8]) -> Vec<u8> {
    let mut out = varint(((number as u64) << 3) | 2);
    out.extend(varint(value.len() as u64));
    out.extend_from_slice(value);
    out
}

fn varint(mut v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let mut b = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            return out;
        }
    }
}

fn kv(key: &str, value: &str) -> Vec<u8> {
    let mut out = field_bytes(1, key.as_bytes());
    out.extend(field_bytes(2, value.as_bytes()));
    out
}

fn antigravity_blob(request_id: &str) -> Vec<u8> {
    // ModelUsageStats: enum=1318, input=100, output=30, cache write=5,
    // cache read=50, thinking=20, response=10, response id.
    let mut stats = field_varint(1, 1318);
    stats.extend(field_varint(2, 100));
    stats.extend(field_varint(3, 30));
    stats.extend(field_varint(4, 5));
    stats.extend(field_varint(5, 50));
    stats.extend(field_varint(9, 20));
    stats.extend(field_varint(10, 10));
    stats.extend(field_bytes(11, b"resp-ag-1"));

    let mut msg = field_bytes(4, &stats);
    msg.extend(field_bytes(19, b"gemini-3.8-flash-n"));
    msg.extend(field_bytes(20, &kv("request_id", request_id)));
    msg.extend(field_bytes(20, &kv("cascade_id", "conv-1")));

    field_bytes(1, &msg)
}

fn make_antigravity_db(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE gen_metadata (idx integer, data blob, size integer NOT NULL DEFAULT 0, PRIMARY KEY(idx));",
    )
    .unwrap();
    let blob = antigravity_blob("req-ag-1");
    conn.execute(
        "INSERT INTO gen_metadata(idx,data,size) VALUES(0,?1,?2)",
        params![blob, blob.len() as i64],
    )
    .unwrap();
}

fn make_summaries_db(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries(
            conversation_id text, title text NOT NULL DEFAULT '', preview text NOT NULL DEFAULT '',
            step_count integer NOT NULL DEFAULT 0, last_modified_time datetime NOT NULL,
            workspace_uris text NOT NULL, last_user_input_time datetime NOT NULL,
            parent_conversation_id text NOT NULL DEFAULT '');",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries(conversation_id,title,step_count,last_modified_time,workspace_uris,last_user_input_time,parent_conversation_id)
         VALUES('conv-1','Antigravity fixture',3,'2026-04-05 06:07:08+00:00','[\"file:///home/tester/proj\"]','2026-04-05 06:00:00+00:00','')",
        [],
    )
    .unwrap();
}

fn test_config(archive: &Path) -> Config {
    let mut cfg = Config {
        archive_dir: archive.to_string_lossy().to_string(),
        host_name: "testhost".to_string(),
        sync_on_start: false,
        ..Default::default()
    };
    cfg.projects
        .aliases
        .insert("~/proj".to_string(), "fixture-project".to_string());
    cfg
}

#[test]
fn index_starts_with_private_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempdir().unwrap();
    let path = temp.path().join("index.sqlite");
    let _index = Index::open(&path).unwrap();
    assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o077, 0);
}

#[test]
fn indexes_every_adapter_with_global_dedup() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("archive");
    let host = archive.join("hosts/testhost");
    fs::create_dir_all(host.join("claude/projects/p1")).unwrap();
    fs::copy(
        "tests/fixtures/claude/basic.jsonl",
        host.join("claude/projects/p1/s1.jsonl"),
    )
    .unwrap();
    // A subagent transcript stays a separate, tagged session.
    fs::create_dir_all(host.join("claude/projects/p1/s1/subagents")).unwrap();
    let sub = fs::read_to_string("tests/fixtures/claude/basic.jsonl")
        .unwrap()
        .replace("sess-1", "sess-sub")
        .replace("msg-1", "msg-sub")
        .replace("req-1", "req-sub");
    fs::write(
        host.join("claude/projects/p1/s1/subagents/agent-abc.jsonl"),
        sub,
    )
    .unwrap();

    fs::create_dir_all(host.join("pi/sessions/--x--")).unwrap();
    fs::copy(
        "tests/fixtures/pi/basic.jsonl",
        host.join("pi/sessions/--x--/a.jsonl"),
    )
    .unwrap();
    fs::copy(
        "tests/fixtures/pi/duplicate.jsonl",
        host.join("pi/sessions/--x--/b.jsonl"),
    )
    .unwrap();

    fs::create_dir_all(host.join("codex/sessions/2026/03/04")).unwrap();
    fs::copy(
        "tests/fixtures/codex/basic.jsonl",
        host.join("codex/sessions/2026/03/04/rollout-x.jsonl"),
    )
    .unwrap();

    let dsh_bytes = fs::read("tests/fixtures/dsh/basic.jsonl").unwrap();
    let split = dsh_bytes.len() / 2;
    let mut frames = zstd::stream::encode_all(&dsh_bytes[..split], 3).unwrap();
    frames.extend(zstd::stream::encode_all(&dsh_bytes[split..], 3).unwrap());
    frames.extend_from_slice(&[0, 0, 0, 0]); // torn tail
    let dsh_path = host.join("dsh/sessions/--x--/session-fixture/session.v4.jsonl.zstd");
    fs::create_dir_all(dsh_path.parent().unwrap()).unwrap();
    fs::write(&dsh_path, frames).unwrap();

    let ag_db = host.join("antigravity-cli/conversations/conv-1.db");
    make_antigravity_db(&ag_db);
    make_summaries_db(&host.join("antigravity-cli/conversation_summaries.db"));

    let cfg = test_config(&archive);
    let index_path = temp.path().join("index.sqlite");
    let mut index = Index::open(&index_path).unwrap();
    let stats = index.ingest(&cfg, &IngestOptions::default()).unwrap();
    assert!(stats.errors.is_empty(), "errors: {:?}", stats.errors);

    let (files, sessions, usage_rows, usage_unique) = index.counts().unwrap();
    assert!(files >= 6, "files={files}");
    assert_eq!(
        sessions, 7,
        "claude main+subagent, 2 pi, codex, dsh, antigravity"
    );
    assert_eq!(
        usage_unique, 9,
        "4 claude + 1 pi + 2 codex + 1 dsh + 1 antigravity"
    );
    assert!(usage_rows >= usage_unique);

    let events = index.load_events(&Filters::default()).unwrap();
    assert_eq!(events.len(), usage_unique as usize);

    let claude: Vec<_> = events.iter().filter(|e| e.agent == Agent::Claude).collect();
    assert_eq!(
        claude.len(),
        4,
        "two iterations × main and subagent file, deduped"
    );
    let fresh: i64 = claude.iter().map(|e| e.fresh_input).sum();
    let cache_read: i64 = claude.iter().map(|e| e.cache_read).sum();
    let cache_write: i64 = claude.iter().map(|e| e.cache_write()).sum();
    let output: i64 = claude.iter().map(|e| e.output).sum();
    assert_eq!(fresh, 220);
    assert_eq!(cache_read, 410);
    assert_eq!(cache_write, 100);
    assert_eq!(output, 64);
    assert!(
        claude.iter().any(|e| e.model_raw == "claude-haiku-5-5"),
        "advisor iteration must be counted with its own model"
    );

    let pi: Vec<_> = events.iter().filter(|e| e.agent == Agent::Pi).collect();
    assert_eq!(pi.len(), 1, "responseId dedups the forked copy");
    assert_eq!(pi[0].fresh_input, 100);
    assert_eq!(pi[0].cache_read, 300);
    assert_eq!(pi[0].cache_write_5m, 5);
    assert_eq!(pi[0].output, 20);
    assert_eq!(pi[0].reasoning, 10);
    assert_eq!(pi[0].reported_cost_usd, Some(0.01));

    let codex: Vec<_> = events.iter().filter(|e| e.agent == Agent::Codex).collect();
    assert_eq!(
        codex.len(),
        2,
        "repeated cumulative totals are not double-counted"
    );
    assert_eq!(codex.iter().map(|e| e.fresh_input).sum::<i64>(), 300);
    assert_eq!(codex.iter().map(|e| e.cache_read).sum::<i64>(), 1200);
    assert_eq!(codex.iter().map(|e| e.output).sum::<i64>(), 300);

    let dsh: Vec<_> = events.iter().filter(|e| e.agent == Agent::Dsh).collect();
    assert_eq!(dsh.len(), 1);
    assert_eq!(dsh[0].fresh_input, 100);
    assert_eq!(dsh[0].cache_read, 300);
    assert_eq!(
        dsh[0].output, 20,
        "usage inside data.stream must be ignored"
    );

    let ag: Vec<_> = events
        .iter()
        .filter(|e| e.agent == Agent::AntigravityCli)
        .collect();
    assert_eq!(ag.len(), 1);
    assert_eq!(ag[0].fresh_input, 100);
    assert_eq!(ag[0].cache_read, 50);
    assert_eq!(ag[0].cache_write(), 5);
    assert_eq!(ag[0].output, 30);
    assert_eq!(ag[0].dedup_key, "ag:req-ag-1");

    let sessions = index.load_sessions(&Filters::default()).unwrap();
    let ag_session = sessions
        .iter()
        .find(|s| s.agent == Agent::AntigravityCli)
        .unwrap();
    assert_eq!(ag_session.title.as_deref(), Some("Antigravity fixture"));
    assert_eq!(ag_session.project, "fixture-project");
    let claude_sessions: Vec<_> = sessions
        .iter()
        .filter(|s| s.agent == Agent::Claude)
        .collect();
    assert_eq!(claude_sessions.len(), 2);
    assert!(claude_sessions.iter().any(|s| s.is_subagent));
    assert!(
        claude_sessions
            .iter()
            .any(|s| s.reported_cost_usd == Some(1.23))
    );

    // Incremental: an unchanged re-ingest parses nothing.
    let again = index.ingest(&cfg, &IngestOptions::default()).unwrap();
    assert_eq!(again.files_parsed, 0);
    assert!(again.files_skipped >= 6);

    // Append one assistant response and re-ingest: counts change.
    let mut claude_text = fs::read_to_string(host.join("claude/projects/p1/s1.jsonl")).unwrap();
    claude_text.push_str("{\"type\":\"assistant\",\"sessionId\":\"sess-1\",\"cwd\":\"/home/tester/proj\",\"timestamp\":\"2026-01-02T03:05:00.000Z\",\"requestId\":\"req-2\",\"message\":{\"id\":\"msg-2\",\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":7,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":0,\"output_tokens\":3}}}\n");
    fs::write(host.join("claude/projects/p1/s1.jsonl"), claude_text).unwrap();
    index.ingest(&cfg, &IngestOptions::default()).unwrap();
    let events = index.load_events(&Filters::default()).unwrap();
    let claude: Vec<_> = events.iter().filter(|e| e.agent == Agent::Claude).collect();
    assert_eq!(claude.len(), 5);
}

#[test]
fn dedup_survives_reparsing_one_of_two_files() {
    let temp = tempdir().unwrap();
    let host = temp.path().join("archive/hosts/testhost");
    fs::create_dir_all(host.join("pi/sessions/--x--")).unwrap();
    fs::copy(
        "tests/fixtures/pi/basic.jsonl",
        host.join("pi/sessions/--x--/a.jsonl"),
    )
    .unwrap();
    fs::copy(
        "tests/fixtures/pi/duplicate.jsonl",
        host.join("pi/sessions/--x--/b.jsonl"),
    )
    .unwrap();
    let cfg = test_config(&temp.path().join("archive"));
    let mut index = Index::open(&temp.path().join("index.sqlite")).unwrap();
    index.ingest(&cfg, &IngestOptions::default()).unwrap();
    assert_eq!(
        index
            .load_events(&Filters::default())
            .unwrap()
            .iter()
            .filter(|e| e.agent == Agent::Pi)
            .count(),
        1
    );
    // Force a re-parse of the first file. The duplicate in file b must keep the
    // event alive (rows are stored per file and deduped at query time).
    fs::write(host.join("pi/sessions/--x--/a.jsonl"), "{}\n").unwrap();
    index
        .ingest(
            &cfg,
            &IngestOptions {
                force: false,
                agents: None,
                hosts: None,
            },
        )
        .unwrap();
    let events = index.load_events(&Filters::default()).unwrap();
    assert_eq!(
        events.iter().filter(|e| e.agent == Agent::Pi).count(),
        1,
        "the other copy still provides the responseId"
    );
}

#[test]
fn identical_relative_paths_on_different_hosts_are_independent() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("archive");
    let cfg = test_config(&archive);
    let mut index = Index::open(&temp.path().join("index.sqlite")).unwrap();
    let relative = "pi/sessions/shared.jsonl";
    let mut paths = Vec::new();
    for host in ["alpha", "beta"] {
        let path = archive.join("hosts").join(host).join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let data = include_str!("fixtures/pi/basic.jsonl").replace("resp-1", host);
        fs::write(&path, data).unwrap();
        paths.push(path);
    }
    index.ingest(&cfg, &IngestOptions::default()).unwrap();
    assert_eq!(index.counts().unwrap(), (2, 2, 2, 2));
    assert_eq!(
        index
            .ingest(&cfg, &IngestOptions::default())
            .unwrap()
            .files_parsed,
        0
    );
    fs::remove_file(&paths[0]).unwrap();
    index.ingest(&cfg, &IngestOptions::default()).unwrap();
    assert_eq!(index.counts().unwrap(), (1, 1, 1, 1));
    let session = index.session("beta:pi:sess-pi").unwrap().unwrap();
    assert_eq!(session.archive_path, relative);
    assert!(
        !agentarc::index::load_transcript(&cfg, &session)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn existing_host_relative_index_is_refreshed_in_place() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("archive");
    let path = archive.join("hosts/first/pi/sessions/session.jsonl");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::copy("tests/fixtures/pi/basic.jsonl", &path).unwrap();
    let cfg = test_config(&archive);
    let db = temp.path().join("index.sqlite");
    let mut index = Index::open(&db).unwrap();
    index.ingest(&cfg, &IngestOptions::default()).unwrap();
    Connection::open(&db)
        .unwrap()
        .execute_batch(
            "UPDATE files SET archive_path='pi/sessions/session.jsonl';
         UPDATE usage SET archive_path='pi/sessions/session.jsonl';
         DELETE FROM meta WHERE key='host_paths';",
        )
        .unwrap();
    assert_eq!(
        index
            .ingest(&cfg, &IngestOptions::default())
            .unwrap()
            .files_parsed,
        1
    );
    assert_eq!(index.counts().unwrap(), (1, 1, 1, 1));
    assert_eq!(
        index
            .ingest(&cfg, &IngestOptions::default())
            .unwrap()
            .files_parsed,
        0
    );
}

#[test]
fn select_hosts_before_collapsing_forked_usage() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("archive");
    let cfg = test_config(&archive);
    for host in ["alpha", "beta"] {
        let dir = archive.join("hosts").join(host).join("pi/sessions");
        fs::create_dir_all(&dir).unwrap();
        fs::copy("tests/fixtures/pi/basic.jsonl", dir.join("same.jsonl")).unwrap();
    }
    let mut index = Index::open(&temp.path().join("index.sqlite")).unwrap();
    index.ingest(&cfg, &IngestOptions::default()).unwrap();
    assert_eq!(index.load_events(&Filters::default()).unwrap().len(), 1);
    for host in ["alpha", "beta"] {
        let filtered = index
            .load_events(&Filters {
                hosts: Some(vec![host.into()]),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(filtered.len(), 1, "missing duplicate on {host}");
        assert_eq!(filtered[0].host, host);
    }
}

#[test]
fn codex_thread_titles_stay_with_their_host() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("archive");
    for host in ["alpha", "beta"] {
        let dir = archive.join("hosts").join(host).join("codex");
        fs::create_dir_all(dir.join("sessions")).unwrap();
        fs::copy(
            "tests/fixtures/codex/basic.jsonl",
            dir.join("sessions/s.jsonl"),
        )
        .unwrap();
        let db = Connection::open(dir.join("state.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads(id TEXT, title TEXT, cwd TEXT, model TEXT, tokens_used INTEGER)",
        )
        .unwrap();
        db.execute(
            "INSERT INTO threads (id,title) VALUES ('codex-1',?1)",
            [host],
        )
        .unwrap();
    }
    let cfg = test_config(&archive);
    let mut index = Index::open(&temp.path().join("index.sqlite")).unwrap();
    index.ingest(&cfg, &IngestOptions::default()).unwrap();
    for host in ["alpha", "beta"] {
        let session = index
            .session(&format!("{host}:codex:codex-1"))
            .unwrap()
            .unwrap();
        assert_eq!(session.title.as_deref(), Some(host));
    }
}

#[test]
fn failed_metadata_is_retried_even_if_the_file_is_unchanged() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("archive");
    let dir = archive.join("hosts/testhost/codex");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("state.sqlite"), "incomplete").unwrap();
    let cfg = test_config(&archive);
    let mut index = Index::open(&temp.path().join("index.sqlite")).unwrap();
    for _ in 0..2 {
        let stats = index.ingest(&cfg, &IngestOptions::default()).unwrap();
        assert_eq!(stats.errors.len(), 1);
        assert_eq!(stats.files_skipped, 0);
    }
}

#[test]
fn changing_archive_root_does_not_reuse_another_archives_sessions() {
    let temp = tempdir().unwrap();
    let mut index = Index::open(&temp.path().join("index.sqlite")).unwrap();
    for name in ["first", "other"] {
        let archive = temp.path().join(name);
        let path = archive.join("hosts/host/pi/sessions/identical.jsonl");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let data = include_str!("fixtures/pi/basic.jsonl").replace("sess-pi", name);
        fs::write(&path, data).unwrap();
        agentarc::util::set_mtime(&path, Some(std::time::UNIX_EPOCH)).unwrap();
        index
            .ingest(&test_config(&archive), &IngestOptions::default())
            .unwrap();
        let sessions = index.load_sessions(&Filters::default()).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, name);
    }
}

#[test]
fn newest_dsh_archive_replaces_older_usage_in_the_index() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("archive");
    let session = archive.join("hosts/testhost/dsh/sessions/a/session-fixture");
    fs::create_dir_all(&session).unwrap();
    let cfg = test_config(&archive);
    let mut index = Index::open(&temp.path().join("index.sqlite")).unwrap();
    let data = include_str!("fixtures/dsh/basic.jsonl");
    for (name, step) in [("session.jsonl.zstd", 1), ("session.v10.jsonl.zstd", 2)] {
        let text = data.replace("\"step\":1", &format!("\"step\":{step}"));
        fs::write(
            session.join(name),
            zstd::stream::encode_all(text.as_bytes(), 3).unwrap(),
        )
        .unwrap();
        index
            .ingest(
                &cfg,
                &IngestOptions {
                    agents: Some(vec![Agent::Dsh]),
                    ..Default::default()
                },
            )
            .unwrap();
        let events = index.load_events(&Filters::default()).unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].dedup_key.ends_with(&format!(":{step}")));
    }
    assert!(session.join("session.jsonl.zstd").exists());
    index.ingest(&cfg, &IngestOptions::default()).unwrap();
    assert_eq!(index.counts().unwrap(), (1, 1, 1, 1));
    let current = index.session("session-fixture").unwrap().unwrap();
    assert!(current.archive_path.ends_with("session.v10.jsonl.zstd"));
}

#[test]
fn ambiguous_session_ids_and_non_prefixes_never_pick_an_export() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("archive");
    for host in ["north", "south"] {
        let folder = archive.join("hosts").join(host).join("pi/sessions");
        fs::create_dir_all(&folder).unwrap();
        fs::copy("tests/fixtures/pi/basic.jsonl", folder.join("s.jsonl")).unwrap();
    }
    let mut index = Index::open(&temp.path().join("index.sqlite")).unwrap();
    index
        .ingest(&test_config(&archive), &IngestOptions::default())
        .unwrap();
    assert!(index.session("sess-pi").unwrap().is_none());
    assert!(index.session("orth:pi").unwrap().is_none());
    assert!(index.session("").unwrap().is_none());
    assert_eq!(
        index.session("north:pi:sess-pi").unwrap().unwrap().host,
        "north"
    );
}

#[test]
fn transcript_reader_does_not_follow_links_or_absolute_summary_ids() {
    use agentarc::index::{SessionInfo, load_transcript};
    let temp = tempdir().unwrap();
    let archive = temp.path().join("archive");
    let cfg = test_config(&archive);
    let target = temp.path().join("unrelated");
    fs::create_dir_all(target.join(".system_generated/logs")).unwrap();
    fs::write(
        target.join(".system_generated/logs/transcript_full.jsonl"),
        "{\"type\":\"USER_INPUT\",\"content\":\"unrelated\"}\n",
    )
    .unwrap();
    let mut session = SessionInfo {
        host: "testhost".into(),
        agent: Agent::AntigravityIde,
        session_id: target.display().to_string(),
        archive_path: "antigravity-ide/conversation_summaries.db".into(),
        ..Default::default()
    };
    assert!(load_transcript(&cfg, &session).is_err());
    session.agent = Agent::Pi;
    session.archive_path = "pi/sessions/link.jsonl".into();
    let path = archive.join("hosts/testhost").join(&session.archive_path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(
        target.join(".system_generated/logs/transcript_full.jsonl"),
        path,
    )
    .unwrap();
    assert!(load_transcript(&cfg, &session).is_err());
}

#[test]
fn codex_rate_limit_events_do_not_reset_cumulative_usage() {
    let temp = tempdir().unwrap();
    let path = temp.path().join("rollout.jsonl");
    let t = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":10,"cached_input_tokens":4,"output_tokens":3}}}}"#;
    let empty = r#"{"type":"event_msg","payload":{"type":"token_count","info":null}}"#;
    let next = t.replace("tokens\":10", "tokens\":15");
    fs::write(&path, format!("{t}\n{empty}\n{next}\n{next}\n")).unwrap();
    let ctx = agentarc::adapters::ParseContext {
        host: "a",
        archive_rel: "codex/sessions/rollout.jsonl",
        aliases: &Default::default(),
    };
    let parsed = agentarc::adapters::parse_file(Agent::Codex, &path, &ctx).unwrap();
    assert_eq!(parsed.usage.len(), 2);
    assert_eq!(parsed.usage.iter().map(|e| e.total()).sum::<i64>(), 18);
    assert_eq!(parsed.raw_usage_count, 3);
}

#[test]
fn an_unreadable_host_tree_does_not_prune_indexed_sessions() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("archive");
    let hosts = archive.join("hosts");
    let dir = hosts.join("alpha/pi/sessions");
    fs::create_dir_all(&dir).unwrap();
    fs::copy("tests/fixtures/pi/basic.jsonl", dir.join("log.jsonl")).unwrap();
    let cfg = test_config(&archive);
    let mut index = Index::open(&temp.path().join("index.sqlite")).unwrap();
    index.ingest(&cfg, &IngestOptions::default()).unwrap();
    assert!(index.session("alpha:pi:sess-pi").unwrap().is_some());
    fs::rename(&hosts, archive.join("saved")).unwrap();
    fs::write(&hosts, "unreadable as a directory").unwrap();
    let result = index.ingest(&cfg, &IngestOptions::default());
    assert!(index.session("alpha:pi:sess-pi").unwrap().is_some());
    assert!(result.is_err());
}

#[test]
fn alias_edits_apply_even_to_unchanged_sessions() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("archive");
    let dir = archive.join("hosts/testhost/pi/sessions");
    fs::create_dir_all(&dir).unwrap();
    fs::copy("tests/fixtures/pi/basic.jsonl", dir.join("log.jsonl")).unwrap();
    let mut cfg = test_config(&archive);
    let mut index = Index::open(&temp.path().join("index.sqlite")).unwrap();
    for expected in ["fixture-project", "renamed", "~/proj"] {
        index.ingest(&cfg, &IngestOptions::default()).unwrap();
        let session = index.session("testhost:pi:sess-pi").unwrap().unwrap();
        assert_eq!(session.project, expected);
        cfg.projects.aliases.clear();
        if expected == "fixture-project" {
            cfg.projects
                .aliases
                .insert("~/proj".to_string(), "renamed".to_string());
        }
    }
}

#[test]
fn anonymous_claude_messages_do_not_collide_across_sessions() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("archive");
    let dir = archive.join("hosts/one/claude/projects/proj");
    fs::create_dir_all(&dir).unwrap();
    for id in ["one", "two"] {
        fs::write(dir.join(format!("{id}.jsonl")), format!(
            r#"{{"sessionId":"{id}","type":"assistant","message":{{"usage":{{"output_tokens":42}}}}}}"#
        )).unwrap();
    }
    let cfg = test_config(&archive);
    let mut index = Index::open(&temp.path().join("index.sqlite")).unwrap();
    index.ingest(&cfg, &IngestOptions::default()).unwrap();
    assert_eq!(index.load_events(&Default::default()).unwrap().len(), 2);
}

#[test]
fn the_hosts_directory_cannot_redirect_indexing_outside_the_archive() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("archive");
    let outside = temp.path().join("outside");
    let dir = outside.join("alpha/pi/sessions");
    fs::create_dir_all(&dir).unwrap();
    fs::copy("tests/fixtures/pi/basic.jsonl", dir.join("session.jsonl")).unwrap();
    fs::create_dir(&archive).unwrap();
    std::os::unix::fs::symlink(outside, archive.join("hosts")).unwrap();
    let mut index = Index::open(&temp.path().join("index.sqlite")).unwrap();
    let result = index.ingest(&test_config(&archive), &IngestOptions::default());
    assert!(index.session("alpha:pi:sess-pi").unwrap().is_none());
    assert!(result.is_err());
}
