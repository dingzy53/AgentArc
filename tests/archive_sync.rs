use agentarc::archive::{self, FileKind, SyncOptions};
use agentarc::config::Config;
use agentarc::model::Agent;
use agentarc::util;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn test_config(archive: &Path, claude_root: &Path) -> Config {
    let mut cfg = Config {
        archive_dir: archive.to_string_lossy().to_string(),
        host_name: "testhost".to_string(),
        sync_on_start: false,
        ..Default::default()
    };
    cfg.sources.claude.enabled = true;
    cfg.sources.claude.paths = vec![claude_root.to_string_lossy().to_string()];
    cfg.sources.codex.enabled = false;
    cfg.sources.pi.enabled = false;
    cfg.sources.dsh.enabled = false;
    cfg.sources.antigravity_cli.enabled = false;
    cfg.sources.antigravity_ide.enabled = false;
    cfg
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn sync_grows_versions_and_keeps_deleted_sources() {
    let temp = tempdir().unwrap();
    let src_root = temp.path().join("src/projects");
    let session = src_root.join("p1/s1.jsonl");
    fs::create_dir_all(session.parent().unwrap()).unwrap();
    fs::write(&session, "{\"line\":1}\n{\"line\":2}\n").unwrap();
    let archive_dir = temp.path().join("archive");
    let cfg = test_config(&archive_dir, &src_root);

    let before = fs::metadata(&session).unwrap();
    let before_ns = {
        use std::os::unix::fs::MetadataExt;
        before.mtime() * 1_000_000_000 + before.mtime_nsec()
    };
    let before_hash = util::hash_head(&session, fs::metadata(&session).unwrap().len()).unwrap();

    let first = archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert_eq!(first.total_new(), 1);
    let archived = archive_dir.join("hosts/testhost/claude/projects/p1/s1.jsonl");
    assert!(archived.exists());
    assert_eq!(read(&archived), "{\"line\":1}\n{\"line\":2}\n");
    assert!(archive_dir.join("hosts/testhost/manifest.json").exists());
    assert!(archive_dir.join("README.txt").exists());

    // The source must never be modified by a sync.
    let after = fs::metadata(&session).unwrap();
    let after_ns = {
        use std::os::unix::fs::MetadataExt;
        after.mtime() * 1_000_000_000 + after.mtime_nsec()
    };
    let after_hash = util::hash_head(&session, fs::metadata(&session).unwrap().len()).unwrap();
    assert_eq!(before_ns, after_ns, "source mtime changed");
    assert_eq!(before_hash, after_hash, "source content changed");

    // Fast path: no change, no reads.
    let second = archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert_eq!(second.total_unchanged(), 1);
    assert_eq!(second.total_new(), 0);

    // Append-only growth.
    fs::write(&session, "{\"line\":1}\n{\"line\":2}\n{\"line\":3}\n").unwrap();
    let third = archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert_eq!(third.total_grown(), 1);
    assert!(read(&archived).contains("line\":3"));

    // Rewrite/shrink: old copy must be preserved under .versions/.
    fs::write(&session, "{\"line\":9}\n").unwrap();
    let fourth = archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert_eq!(fourth.total_rewritten(), 1);
    assert_eq!(fourth.total_versioned(), 1);
    let summary = fourth.summary_line();
    assert!(summary.contains(" · 1 file(s) checked"), "{summary}");
    let versions: Vec<_> = walkdir::WalkDir::new(archive_dir.join("hosts/testhost/.versions"))
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .collect();
    assert_eq!(versions.len(), 1, "one versioned snapshot expected");
    assert!(read(versions[0].path()).contains("line\":3"));

    // Deleting the source keeps the archived file and records the deletion.
    fs::remove_file(&session).unwrap();
    let fifth = archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert_eq!(fifth.sources_missing, 1);
    assert!(archived.exists());
    assert!(read(&archived).contains("line\":9"));
    let manifest = archive::Manifest::load(&archive_dir, "testhost").unwrap();
    let entry = manifest.files.values().next().unwrap();
    assert!(entry.source_missing_since.is_some());
    assert_eq!(entry.versions.len(), 1);
}

#[test]
fn dry_run_writes_nothing() {
    let temp = tempdir().unwrap();
    let src_root = temp.path().join("src");
    fs::create_dir_all(&src_root).unwrap();
    fs::write(src_root.join("a.jsonl"), "{}\n").unwrap();
    let archive_dir = temp.path().join("archive");
    let cfg = test_config(&archive_dir, &src_root);
    let opts = SyncOptions {
        dry_run: true,
        agents: vec![Agent::Claude],
    };
    let summary = archive::run_sync(&cfg, &opts).unwrap();
    assert_eq!(summary.total_new(), 1);
    assert!(!archive_dir.exists(), "dry run created the archive");
}

#[test]
fn cloud_guard_refuses_without_opt_in() {
    let temp = tempdir().unwrap();
    let src_root = temp.path().join("src");
    fs::create_dir_all(&src_root).unwrap();
    let cloud = temp.path().join("OneDrive/AgentArchive");
    let cfg = test_config(&cloud, &src_root);
    let err = archive::run_sync(&cfg, &SyncOptions::default()).unwrap_err();
    assert!(format!("{err:#}").contains("cloud"), "{err:#}");
}

#[test]
fn file_kind_detection() {
    assert_eq!(FileKind::from_path(Path::new("x.jsonl")), FileKind::Jsonl);
    assert_eq!(
        FileKind::from_path(Path::new("x.jsonl.zstd")),
        FileKind::Zstd
    );
    assert_eq!(FileKind::from_path(Path::new("x.db")), FileKind::Sqlite);
}

#[test]
fn sqlite_sources_use_online_backup_and_version_on_shrink() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("src/antigravity-cli");
    let conversations = root.join("conversations");
    fs::create_dir_all(&conversations).unwrap();
    let db = conversations.join("conv.db");
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE gen_metadata(idx integer primary key, data blob, size integer);
             INSERT INTO gen_metadata VALUES(0, x'0102', 2);
             INSERT INTO gen_metadata VALUES(1, x'0304', 2);",
        )
        .unwrap();
    }
    let archive_dir = temp.path().join("archive");
    let mut cfg = test_config(&archive_dir, &temp.path().join("unused"));
    cfg.sources.claude.enabled = false;
    cfg.sources.antigravity_cli.enabled = true;
    cfg.sources.antigravity_cli.paths = vec![root.to_string_lossy().to_string()];

    let first = archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert_eq!(first.total_new(), 1);
    let archived = archive_dir.join("hosts/testhost/antigravity-cli/conversations/conv.db");
    assert!(archived.exists());
    let snapshot = rusqlite::Connection::open_with_flags(
        &archived,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let rows: i64 = snapshot
        .query_row("SELECT count(*) FROM gen_metadata", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 2, "snapshot must contain the committed rows");

    // Grow the source with a WAL write, then sync again: the archived snapshot
    // must be replaced (not a torn copy).
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute("INSERT INTO gen_metadata VALUES(2, x'0506', 2)", [])
            .unwrap();
    }
    let second = archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert!(
        second.total_grown() + second.total_rewritten() >= 1,
        "WAL change should be detected"
    );

    // Fewer rows than the archived snapshot: version the old copy first.
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute("DELETE FROM gen_metadata WHERE idx IN (1,2)", [])
            .unwrap();
    }
    let third = archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert_eq!(third.total_versioned(), 1);
    let versions: Vec<_> = walkdir::WalkDir::new(archive_dir.join("hosts/testhost/.versions"))
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .collect();
    assert_eq!(versions.len(), 1);
}

#[test]
fn rapid_rewrites_keep_every_snapshot() {
    let temp = tempdir().unwrap();
    let source = temp.path().join("src");
    fs::create_dir(&source).unwrap();
    let archive = temp.path().join("archive");
    let cfg = test_config(&archive, &source);
    for text in ["first", "next", "new"] {
        fs::write(source.join("session.jsonl"), text).unwrap();
        let summary = archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
        assert!(summary.errors.is_empty());
    }
    let manifest = archive::Manifest::load(&archive, "testhost").unwrap();
    let versions = &manifest.files.values().next().unwrap().versions;
    assert_eq!(versions.len(), 2);
    let host = archive.join("hosts/testhost");
    assert_eq!(read(&host.join(&versions[0])), "first");
    assert_eq!(read(&host.join(&versions[1])), "next");
}

#[test]
fn sync_rejects_hosts_outside_their_subtree() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("src");
    let archive = temp.path().join("archive");
    let mut cfg = test_config(&archive, &root);
    for name in [".", "..", "../../elsewhere", "a/b", "/absolute"] {
        cfg.host_name = if name == "/absolute" {
            temp.path().join("absolute").display().to_string()
        } else {
            name.to_string()
        };
        assert!(archive::run_sync(&cfg, &SyncOptions::default()).is_err());
        assert!(!archive.exists());
    }
}

#[test]
fn cloud_guard_resolves_the_existing_parent_of_a_new_archive() {
    let temp = tempdir().unwrap();
    let cloud = temp.path().join("Dropbox");
    fs::create_dir(&cloud).unwrap();
    let link = temp.path().join("local");
    std::os::unix::fs::symlink(&cloud, &link).unwrap();
    let dest = link.join("new/archive");
    let mut cfg = test_config(&dest, &temp.path().join("src"));
    assert!(archive::run_sync(&cfg, &SyncOptions::default()).is_err());
    assert!(!dest.exists());
    cfg.allow_cloud_archive = true;
    archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert!(cloud.join("new/archive/README.txt").exists());
}

#[test]
fn never_write_an_archive_inside_a_source_tree() {
    let temp = tempdir().unwrap();
    let source = temp.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("test.jsonl"), "{}").unwrap();
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&source, &link).unwrap();
    let dest = link.join("nested");
    let cfg = test_config(&dest, &source);
    assert!(archive::run_sync(&cfg, &SyncOptions::default()).is_err());
    assert!(!dest.exists());
}

#[test]
fn symlinks_inside_the_archive_cannot_redirect_writes() {
    let temp = tempdir().unwrap();
    let source = temp.path().join("source");
    let dest = temp.path().join("archive");
    let outside = temp.path().join("elsewhere");
    let agent = dest.join("hosts/testhost/claude");
    for dir in [&source, &agent, &outside] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(source.join("test.jsonl"), "session").unwrap();
    fs::write(outside.join("test.jsonl"), "unrelated").unwrap();
    std::os::unix::fs::symlink(&outside, agent.join("projects")).unwrap();
    let cfg = test_config(&dest, &source);
    assert!(archive::run_sync(&cfg, &SyncOptions::default()).is_err());
    assert_eq!(read(&outside.join("test.jsonl")), "unrelated");
}

#[test]
fn unchanged_sources_repair_missing_or_truncated_archives() {
    let temp = tempdir().unwrap();
    let source = temp.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("test.jsonl"), "original").unwrap();
    let dir = temp.path().join("archive");
    let cfg = test_config(&dir, &source);
    let dest = dir.join("hosts/testhost/claude/projects/test.jsonl");
    archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    fs::remove_file(&dest).unwrap();
    archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert_eq!(read(&dest), "original");
    fs::write(&dest, "orig").unwrap();
    archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert_eq!(read(&dest), "original");
}

#[test]
fn unchanged_sqlite_source_repairs_a_truncated_snapshot() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("source");
    fs::create_dir(&root).unwrap();
    let db = root.join("conversation_summaries.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "PRAGMA page_size=65536;
         CREATE TABLE conversation_summaries(id);
         INSERT INTO conversation_summaries VALUES (1),(2);",
    )
    .unwrap();
    drop(conn);
    let archive = temp.path().join("archive");
    let mut cfg = test_config(&archive, &temp.path().join("unused"));
    cfg.sources.antigravity_cli.enabled = true;
    cfg.sources.antigravity_cli.paths = vec![root.display().to_string()];
    let sync = || archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert_eq!(sync().total_new(), 1);
    let snapshot = archive.join("hosts/testhost/antigravity-cli/conversation_summaries.db");
    let size = fs::metadata(&snapshot).unwrap().len();
    for remaining in [size / 2, 10] {
        assert_eq!(sync().total_unchanged(), 1);
        fs::File::options()
            .write(true)
            .open(&snapshot)
            .unwrap()
            .set_len(remaining)
            .unwrap();
        let repaired = sync();
        assert!(repaired.errors.is_empty(), "{:?}", repaired.errors);
        assert_eq!(fs::metadata(&snapshot).unwrap().len(), size);
        assert_eq!(archive::sqlite_backup::row_count(&snapshot).unwrap(), 2);
    }
}

#[test]
fn returning_source_clears_missing_flag_on_fast_path() {
    let temp = tempdir().unwrap();
    let source = temp.path().join("source");
    let session = source.join("test.jsonl");
    let parked = temp.path().join("moved");
    fs::create_dir(&source).unwrap();
    fs::write(&session, "session").unwrap();
    let dir = temp.path().join("archive");
    let cfg = test_config(&dir, &source);
    archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    fs::rename(&session, &parked).unwrap();
    archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    fs::rename(&parked, &session).unwrap();
    archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    let manifest = archive::Manifest::load(&dir, "testhost").unwrap();
    assert!(
        manifest
            .files
            .values()
            .next()
            .unwrap()
            .source_missing_since
            .is_none()
    );
}

#[test]
fn sqlite_backup_never_deletes_a_preexisting_destination() {
    let temp = tempdir().unwrap();
    let source = temp.path().join("source.db");
    fs::write(&source, "original").unwrap();
    assert!(archive::sqlite_backup::backup_to(&source, &source).is_err());
    assert_eq!(read(&source), "original");
}

#[test]
fn sqlite_snapshot_reads_live_wal_without_creating_sidecars_on_idle_sources() {
    let temp = tempdir().unwrap();
    let src = temp.path().join("state #1?.sqlite");
    let conn = rusqlite::Connection::open(&src).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE threads(id INTEGER);
         INSERT INTO threads VALUES(1);",
    )
    .unwrap();
    let live = temp.path().join("live.db");
    assert_eq!(archive::sqlite_backup::backup_to(&src, &live).unwrap(), 1);
    // A WAL copied without its shared-memory file must not produce a
    // successful snapshot of just the stale main database.
    let incomplete = temp.path().join("partial.db");
    fs::copy(&src, &incomplete).unwrap();
    fs::copy(
        temp.path().join("state #1?.sqlite-wal"),
        temp.path().join("partial.db-wal"),
    )
    .unwrap();
    let partial = temp.path().join("snapshot.db");
    assert!(archive::sqlite_backup::backup_to(&incomplete, &partial).is_err());
    assert!(!partial.exists());
    assert!(!temp.path().join("partial.db-shm").exists());
    drop(conn);
    let no_sidecars = || {
        for suffix in ["-wal", "-shm"] {
            assert!(
                !temp
                    .path()
                    .join(format!("state #1?.sqlite{suffix}"))
                    .exists()
            );
        }
    };
    no_sidecars();
    let idle = temp.path().join("idle.db");
    assert_eq!(archive::sqlite_backup::backup_to(&src, &idle).unwrap(), 1);
    no_sidecars();
}

#[test]
fn two_source_roots_cannot_overwrite_the_same_archive_file() {
    let temp = tempdir().unwrap();
    let archive = temp.path().join("archive");
    let first = temp.path().join("one");
    let second = temp.path().join("two");
    let mut cfg = test_config(&archive, &first);
    cfg.sources.claude.paths.push(second.display().to_string());
    for root in [&first, &second] {
        fs::create_dir_all(root).unwrap();
        fs::write(root.join("same.jsonl"), root.display().to_string()).unwrap();
    }
    assert!(archive::run_sync(&cfg, &SyncOptions::default()).is_err());
    assert!(
        !archive
            .join("hosts/testhost/claude/projects/same.jsonl")
            .exists()
    );
}

#[test]
fn a_misconfigured_source_is_not_an_empty_successful_scan() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("projects");
    let cfg = test_config(&temp.path().join("archive"), &root);
    assert!(archive::discover(&cfg, &[Agent::Claude]).errors.is_empty());
    fs::write(&root, "file instead of a directory").unwrap();
    let scan = archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert!(!scan.errors.is_empty());
}

#[test]
fn shrinking_antigravity_summary_databases_keep_the_previous_rows() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("source");
    fs::create_dir_all(&root).unwrap();
    let db = root.join("conversation_summaries.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries(id);
         INSERT INTO conversation_summaries VALUES (1),(2);",
    )
    .unwrap();
    let archive = temp.path().join("archive");
    let mut cfg = test_config(&archive, &temp.path().join("unused"));
    cfg.sources.antigravity_cli.enabled = true;
    cfg.sources.antigravity_cli.paths = vec![root.display().to_string()];
    let first = archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert_eq!(first.total_new(), 1);
    conn.execute("DELETE FROM conversation_summaries WHERE id=2", [])
        .unwrap();
    util::set_mtime(&db, Some(std::time::UNIX_EPOCH)).unwrap();
    let second = archive::run_sync(&cfg, &SyncOptions::default()).unwrap();
    assert_eq!(second.total_versioned(), 1, "{:?}", second.errors);
}
