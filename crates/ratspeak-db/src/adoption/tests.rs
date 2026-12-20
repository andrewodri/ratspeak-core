use super::*;

const ADA: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
const PEER: &str = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";

/// Ratspeak 1.0.36's profile (schema 46), opened once the way 1.0.36
/// opens it, so the database is in WAL mode like every real one.
fn production_profile() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(".ratspeak");
    std::fs::create_dir_all(dir.join("identities").join(ADA).join("files")).unwrap();
    std::fs::write(dir.join("identities").join(ADA).join("identity"), b"key").unwrap();
    std::fs::write(
        dir.join("identities").join(ADA).join("files").join("photo"),
        b"media",
    )
    .unwrap();
    let conn = Connection::open(dir.join("ratspeak.db")).unwrap();
    conn.execute_batch(include_str!("../../tests/fixtures/production-1.0.36.sql"))
        .unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    drop(conn);
    root
}

fn db_bytes(root: &Path) -> Vec<u8> {
    std::fs::read(root.join(".ratspeak/ratspeak.db")).unwrap()
}

fn version(root: &Path) -> i64 {
    Connection::open(root.join(".ratspeak/ratspeak.db"))
        .unwrap()
        .query_row("SELECT version FROM schema_version", [], |row| row.get(0))
        .unwrap()
}

fn no_progress() -> impl FnMut(Stage) {
    |_| {}
}

#[test]
fn a_1x_profile_is_adopted_whole_after_a_verified_copy() {
    let root = production_profile();
    let before = {
        let conn = Connection::open(root.path().join(".ratspeak/ratspeak.db")).unwrap();
        db::kept_counts(&conn).unwrap()
    };
    let mut stages = Vec::new();
    let record = adopt(root.path(), &mut |stage| stages.push(stage.name()))
        .unwrap()
        .expect("a 1.x profile is adopted");
    assert_eq!(stages, ["copy", "update", "check"]);
    assert_eq!(record.from_schema, 46);
    assert_eq!(record.from_lineage, "production");
    assert_eq!(record.keep_until - record.at, KEEP_COPY.as_secs());
    assert_eq!(version(root.path()), db::SCHEMA_VERSION);
    assert_eq!(super::record(root.path()), Some(record));

    // The copy is the 1.x database, whole, with the identities' keys but no media.
    let copy = root.path().join(".ratspeak").join(COPY_DIR);
    let saved =
        Connection::open_with_flags(copy.join("ratspeak.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    assert_eq!(db::stored_version(&saved).unwrap(), Some(46));
    assert_eq!(db::kept_counts(&saved).unwrap(), before);
    assert!(copy.join("identities").join(ADA).join("identity").exists());
    assert!(!copy.join("identities").join(ADA).join("files").exists());

    // The host opens it, and peer writes land.
    let pool = db::init_pool(root.path()).unwrap();
    db::init_schema(&pool).unwrap();
    let rows = [(PEER.to_owned(), 9.0, Some("Cy".to_owned()), None)];
    assert_eq!(db::touch_identity_activity(&pool, ADA, &rows), 1);
    db::save_contact(&pool, PEER, Some("Cy"), "trusted", ADA);
    assert!(db::get_contact(&pool, PEER, ADA).is_some());

    // A second start has nothing to adopt.
    drop(pool);
    assert_eq!(adopt(root.path(), &mut no_progress()).unwrap(), None);
}

/// Restored from backup media, a key file can be read-only; Windows copies
/// keep that, so the copy must still flush.
#[test]
fn a_read_only_identity_file_is_still_copied() {
    let root = production_profile();
    let key = root
        .path()
        .join(".ratspeak/identities")
        .join(ADA)
        .join("identity");
    let mut permissions = std::fs::metadata(&key).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&key, permissions).unwrap();
    adopt(root.path(), &mut no_progress())
        .unwrap()
        .expect("a 1.x profile is adopted");
    let copy = root.path().join(".ratspeak").join(COPY_DIR);
    assert_eq!(
        std::fs::read(copy.join("identities").join(ADA).join("identity")).unwrap(),
        b"key"
    );
}

#[test]
fn opening_never_adopts_and_leaves_1x_data_alone() {
    let root = production_profile();
    let bytes = db_bytes(root.path());
    let pool = db::init_pool(root.path()).unwrap();
    let error = db::init_schema(&pool).unwrap_err();
    assert_eq!(
        error.downcast_ref::<db::LegacySchema>().map(|e| e.found),
        Some(46)
    );
    drop(pool);
    assert_eq!(db_bytes(root.path()), bytes);
    assert_eq!(legacy_schema(root.path()).unwrap(), Some(46));
}

#[test]
fn a_failing_step_rolls_back_everything() {
    let root = production_profile();
    // A 1.x database the update cannot finish: its last steps abort, after
    // every earlier step has run inside the transaction.
    Connection::open(root.path().join(".ratspeak/ratspeak.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER no_update BEFORE UPDATE ON schema_version WHEN NEW.version BETWEEN 56 AND 99
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
    let bytes = db_bytes(root.path());
    let error = adopt(root.path(), &mut no_progress()).unwrap_err();
    assert_eq!(error.reason(), "adoption_failed");
    assert!(
        matches!(
            error,
            AdoptionError::Failed {
                stage: "update",
                ..
            }
        ),
        "{error}"
    );
    assert_eq!(
        db_bytes(root.path()),
        bytes,
        "the 1.x database is byte-identical"
    );
    assert_eq!(version(root.path()), 46);
    assert_eq!(super::record(root.path()), None);
}

/// A PIN-protected identity is saved as its vault, never opened; a busy
/// network's ratchets, one file each, are saved with it.
#[test]
fn a_pin_identity_and_many_small_files_are_saved_as_they_are() {
    let root = production_profile();
    let identity = root.path().join(".ratspeak/identities").join(ADA);
    std::fs::remove_file(identity.join("identity")).unwrap();
    std::fs::write(
        identity.join("identity.enc"),
        br#"{"version":1,"token":"sealed"}"#,
    )
    .unwrap();
    std::fs::write(identity.join("identity.seed"), b"sealed seed").unwrap();
    let ratchets = identity.join("ratchets/received");
    std::fs::create_dir_all(&ratchets).unwrap();
    for n in 0..2000u32 {
        std::fs::write(ratchets.join(format!("{n:032x}")), n.to_be_bytes()).unwrap();
    }
    adopt(root.path(), &mut no_progress())
        .unwrap()
        .expect("a 1.x profile is adopted");
    let copy = root
        .path()
        .join(".ratspeak")
        .join(COPY_DIR)
        .join("identities")
        .join(ADA);
    for name in ["identity.enc", "identity.seed"] {
        assert_eq!(
            std::fs::read(copy.join(name)).unwrap(),
            std::fs::read(identity.join(name)).unwrap()
        );
    }
    assert_eq!(
        std::fs::read_dir(copy.join("ratchets/received"))
            .unwrap()
            .count(),
        2000
    );
    assert_eq!(
        std::fs::read(
            copy.join("ratchets/received")
                .join(format!("{:032x}", 1999))
        )
        .unwrap(),
        1999u32.to_be_bytes()
    );
}

#[cfg(unix)]
#[test]
fn a_copy_that_cannot_be_saved_stops_the_update_before_any_change() {
    use std::os::unix::fs::PermissionsExt;
    let root = production_profile();
    let key = root
        .path()
        .join(".ratspeak/identities")
        .join(ADA)
        .join("identity");
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o000)).unwrap();
    let bytes = db_bytes(root.path());
    let error = adopt(root.path(), &mut no_progress()).unwrap_err();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        matches!(error, AdoptionError::Failed { stage: "copy", .. }),
        "{error}"
    );
    assert_eq!(db_bytes(root.path()), bytes);
    assert_eq!(version(root.path()), 46);
    assert!(!root.path().join(".ratspeak").join(COPY_DIR).exists());
}

/// An index that lost every entry, as a damaged page leaves it: 1.x never
/// checked, and counts through it read short.
fn damage_an_index(db: &Path) {
    let conn = Connection::open(db).unwrap();
    conn.execute_batch(
        "CREATE INDEX idx_damaged ON messages(timestamp) WHERE 0;
         PRAGMA writable_schema = ON;
         UPDATE sqlite_master SET sql = 'CREATE INDEX idx_damaged ON messages(timestamp)'
             WHERE name = 'idx_damaged';
         PRAGMA writable_schema = OFF;",
    )
    .unwrap();
}

#[test]
fn a_damaged_index_is_rebuilt_and_every_row_is_kept() {
    let root = production_profile();
    let path = root.path().join(".ratspeak/ratspeak.db");
    let tables = db::kept_counts_unindexed(&Connection::open(&path).unwrap()).unwrap();
    damage_an_index(&path);
    let conn = Connection::open(&path).unwrap();
    assert!(!db::integrity_ok(&conn).unwrap());
    assert_ne!(db::kept_counts(&conn).unwrap(), tables);
    assert_eq!(db::kept_counts_unindexed(&conn).unwrap(), tables);
    drop(conn);

    adopt(root.path(), &mut no_progress())
        .unwrap()
        .expect("a 1.x profile is adopted");
    assert_eq!(version(root.path()), db::SCHEMA_VERSION);
    let adopted = Connection::open(&path).unwrap();
    assert!(db::integrity_ok(&adopted).unwrap());
    assert_eq!(db::kept_counts(&adopted).unwrap(), tables);
    let saved = Connection::open(
        root.path()
            .join(".ratspeak")
            .join(COPY_DIR)
            .join("ratspeak.db"),
    )
    .unwrap();
    assert!(db::integrity_ok(&saved).unwrap());
    assert_eq!(db::kept_counts(&saved).unwrap(), tables);
}

#[test]
fn an_update_that_loses_rows_is_rolled_back() {
    let root = production_profile();
    // Data that would lose a message on the way: the counts check refuses it.
    Connection::open(root.path().join(".ratspeak/ratspeak.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER lose_one AFTER UPDATE ON schema_version
             BEGIN DELETE FROM messages WHERE rowid = (SELECT MIN(rowid) FROM messages); END;",
        )
        .unwrap();
    let error = adopt(root.path(), &mut no_progress()).unwrap_err();
    assert!(error.to_string().contains("rows changed"), "{error}");
    assert_eq!(version(root.path()), 46);
}

#[test]
fn space_needed_covers_the_copy_and_the_transaction() {
    let root = production_profile();
    let database = std::fs::metadata(root.path().join(".ratspeak/ratspeak.db"))
        .unwrap()
        .len();
    let needed = space_needed(root.path()).unwrap();
    assert!(needed >= database * 2 + SPACE_MARGIN, "{needed}");
    assert!(free_space(root.path()).unwrap() > 0);
    let short = AdoptionError::NoSpace {
        needed: 300,
        available: 100,
    };
    assert_eq!((short.reason(), short.short_by()), ("no_space", Some(200)));
}

#[test]
fn settle_recovers_a_lost_record_and_removes_the_copy_in_time() {
    let root = production_profile();
    adopt(root.path(), &mut no_progress()).unwrap().unwrap();
    let dir = root.path().join(".ratspeak");
    // A crash between commit and record.
    std::fs::remove_file(dir.join(RECORD_FILE)).unwrap();
    let recovered = settle(root.path())
        .unwrap()
        .expect("recovered from the copy");
    assert_eq!(recovered.from_schema, 46);
    assert!(dir.join(COPY_DIR).exists(), "kept until its time");

    let mut expired = recovered;
    expired.keep_until = expired.at.saturating_sub(1);
    write_record(root.path(), &expired).unwrap();
    let settled = settle(root.path()).unwrap().unwrap();
    assert_eq!(settled.copy, None);
    assert!(!dir.join(COPY_DIR).exists());
    assert_eq!(super::record(root.path()).unwrap().copy, None);
}

#[test]
fn a_fresh_or_2x_profile_has_nothing_to_adopt() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(adopt(root.path(), &mut no_progress()).unwrap(), None);
    let pool = db::init_pool(root.path()).unwrap();
    db::init_schema(&pool).unwrap();
    drop(pool);
    assert_eq!(legacy_schema(root.path()).unwrap(), None);
    assert_eq!(adopt(root.path(), &mut no_progress()).unwrap(), None);
    assert!(!root.path().join(".ratspeak").join(COPY_DIR).exists());
}

#[test]
fn a_fresh_database_starts_in_the_2x_space() {
    let root = tempfile::tempdir().unwrap();
    let pool = db::init_pool(root.path()).unwrap();
    db::init_schema(&pool).unwrap();
    drop(pool);
    // Above every 1.x schema (Ratspeak 1.x ships 54), so 1.0.35 and later refuse it.
    assert_eq!(version(root.path()), 100);
}

#[test]
fn a_disk_too_small_for_the_copy_is_refused_before_any_write() {
    let root = production_profile();
    let db_path = root.path().join(".ratspeak/ratspeak.db");
    let length = std::fs::metadata(&db_path).unwrap().len();
    // Sparse past the free space: the database needs more than this disk has.
    let free = free_space(root.path()).unwrap();
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&db_path)
        .unwrap();
    #[cfg(windows)]
    make_sparse(&file);
    file.set_len(free + (1 << 30)).unwrap();
    drop(file);
    let modified = std::fs::metadata(&db_path).unwrap().modified().unwrap();
    let error = adopt(root.path(), &mut no_progress()).unwrap_err();
    let AdoptionError::NoSpace { needed, available } = error else {
        panic!("{error}");
    };
    assert!(needed > available);
    assert_eq!(error_short_by(needed, available), needed - available);
    assert_eq!(
        std::fs::metadata(&db_path).unwrap().modified().unwrap(),
        modified
    );
    assert!(
        !root.path().join(".ratspeak/backups").exists(),
        "nothing copied"
    );
    // Space back: the same data adopts.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&db_path)
        .unwrap()
        .set_len(length)
        .unwrap();
    assert!(adopt(root.path(), &mut no_progress()).unwrap().is_some());
}

/// NTFS allocates a file's whole length unless it is marked sparse.
#[cfg(windows)]
fn make_sparse(file: &std::fs::File) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
    let mut returned = 0u32;
    // SAFETY: an open handle; the control takes no buffers.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
}

fn error_short_by(needed: u64, available: u64) -> u64 {
    AdoptionError::NoSpace { needed, available }
        .short_by()
        .unwrap()
}

#[test]
fn the_stored_schema_is_read_without_writing() {
    let root = production_profile();
    let db_path = root.path().join(".ratspeak/ratspeak.db");
    let bytes = std::fs::read(&db_path).unwrap();
    let found = stored_schema(root.path()).unwrap();
    assert!(
        found.is_some_and(|version| version < FIRST_2X_SCHEMA),
        "{found:?}"
    );
    assert_eq!(std::fs::read(&db_path).unwrap(), bytes);
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(stored_schema(empty.path()).unwrap(), None);
}
