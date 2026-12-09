// SPDX-FileCopyrightText: 2023-2026 Sayantan Santra <sayantan.santra689@gmail.com>
// SPDX-License-Identifier: MIT

use jiff::Timestamp;
use log::{debug, error, info, warn};
use rusqlite::{Connection, Error, OpenFlags, ffi, named_params};
use std::{
    collections::HashSet,
    fs,
    ops::Add,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{
    database::{self, queries},
    utils::ErrorMessage,
};

// Immutable constants
const APPLICATION_ID: i32 = i32::from_be_bytes(*b"chht"); // MUST NEVER BE CHANGED
const USER_VERSION: u32 = 5; // Should be incremented on change of schema
// Cleanup related constants
const FREELIST_RATIO_THRESHOLD: i64 = 4; // 25% pages are free
const DELETE_THRESHOLD: usize = 500;
const STAT_LINKS_THRESHOLD: i64 = 2000;

// Enum for backup types
pub(crate) enum BackupType {
    Daily,
    Init,
}

// Clean expired links
pub(crate) fn cleanup(
    db: &mut Connection,
    use_wal_mode: bool,
    first_run: bool,
    attempt: u8,
) -> Result<bool, String> {
    let start = Instant::now();
    let now = Timestamp::now().as_second();

    let deadline = Instant::now() + Duration::from_millis(200);
    let mut total_deleted = 0;
    let tx = db
        .transaction()
        .map_err(|_| "Error opening SQL transaction")?;
    {
        let mut statement = tx
            .prepare_cached(queries::CLEANUP_BATCH)
            .map_err(|_| "Error preparing SQL statement.")?;
        while Instant::now() < deadline || first_run {
            let deleted = statement
                .execute(named_params! { ":now": now })
                .map_err(|_| "Error cleaning expired links.")?;

            total_deleted += deleted;

            if deleted < 500 {
                break;
            }
        }
    }
    tx.commit().map_err(|_| "Error committinng transaction.")?;
    let time_taken = start.elapsed().as_secs_f32() * 1000.0;
    match total_deleted {
        0 => info!("No expired links were found."),
        1 => info!("1 expired link was deleted in {:.3} ms.", time_taken),
        n => info!("{n} expired links were deleted in {:.3} ms.", time_taken),
    }

    let leftovers = db
        .query_row(
            queries::CLEANUP_LEFTOVERS,
            named_params! { ":now": now },
            |row| row.get(0),
        )
        .map_err(|_| "Error checking for expired links.")?;

    if leftovers && attempt < 2 {
        return Ok(true);
    }

    if use_wal_mode
        && matches!(
            db.query_one("PRAGMA wal_checkpoint(PASSIVE)", (), |row| {
                row.get::<usize, isize>(1)
            }),
            Err(_) | Ok(-1)
        )
    {
        return Err("Unable to create WAL checkpoint.".to_string());
    }

    if total_deleted > DELETE_THRESHOLD
        && db
            .execute("INSERT INTO urls_fts(urls_fts) VALUES('optimize')", ())
            .is_err()
    {
        return Err("Failed to optimize FTS index".to_string());
    }

    if db
        .query_one("PRAGMA quick_check(urls)", (), |row| {
            row.get::<usize, String>(0)
        })
        .map_err(|_| "Unable to perform quick integrity check.")?
        != "ok"
    {
        return Err("Quick integrity check failed.".to_string());
    }

    let link_count: i64 = db
        .query_one("SELECT COUNT(id) FROM urls", (), |row| row.get(0))
        .unwrap_or_default();
    if link_count > STAT_LINKS_THRESHOLD && !first_run {
        if db.execute("PRAGMA optimize", ()).is_err() {
            return Err("Unable to optimize database.".to_string());
        } else {
            debug!("Optimized database.");
        }
    }

    Ok(leftovers)
}

// Create backups
pub(crate) fn manage_backups(
    db_link: &PathBuf,
    disable_backups: bool,
    backup_type: BackupType,
) -> Result<(), String> {
    if disable_backups {
        return Ok(());
    }

    let start = Instant::now();
    let db_path = PathBuf::from(db_link);
    let parent = db_path
        .parent()
        .expect("Database should have a parent directory.");
    let db_name = db_path
        .file_name()
        .expect("Database should have a file name.")
        .to_string_lossy();

    let backup_dir = parent.join("backups");

    fs::create_dir_all(&backup_dir).map_err(|_| "Failed to create backup directory.")?;

    let (suffix, retain) = match backup_type {
        BackupType::Init => {
            info!("Creating an init backup of the database.");
            ("init", 3)
        }
        BackupType::Daily => {
            let today = Timestamp::now().strftime("%Y-%m-%d");
            let prefix = format!("{db_name}.daily.{today}");
            if fs::read_dir(&backup_dir)
                .map_err(|_| "Error checking existing backups.")?
                .filter_map(Result::ok)
                .any(|entry| {
                    entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name.starts_with(&prefix))
                })
            {
                debug!("Daily backup already exists for today, skipping.");
                return Ok(());
            }

            info!("Creating a daily backup of the database.");
            ("daily", 7)
        }
    };

    {
        let db = database::open_db(db_link, true).map_err(|_| crate::RO_DB_OPEN_ERROR)?;
        let bk_db_path = backup_dir.join(format!(
            "{db_name}.{suffix}.{}",
            Timestamp::now().strftime("%Y-%m-%dT%H-%M-%SZ")
        ));
        db.execute(
            "VACUUM INTO :db",
            named_params! {":db": bk_db_path.clone().into_os_string().to_str()},
        )
        .map_err(|_| "There was an error while creating the backup.")?;

        let bk_db = database::open_db(&bk_db_path, true).map_err(|_| crate::RO_DB_OPEN_ERROR)?;
        if bk_db
            .query_one("PRAGMA integrity_check", (), |row| {
                row.get::<usize, String>(0)
            })
            .map_err(|_| "Unable to perform integrity check of backup.")?
            != "ok"
        {
            fs::remove_file(&bk_db_path).map_err(|_| "Error deleting bad backup.")?;
            return Err("Backup failed integrity check.".to_string());
        }
    }

    fn matching_backups(dir: &Path, prefix: &str) -> std::io::Result<Vec<PathBuf>> {
        let mut paths = fs::read_dir(dir)?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    // Ignore -shm and -wal files
                    .is_some_and(|name| name.starts_with(prefix) && name.ends_with("Z"))
            })
            .map(|path| Ok((path.metadata()?.modified()?, path)))
            .collect::<std::io::Result<Vec<_>>>()?;

        paths.sort_by_key(|(mtime, _)| *mtime);

        Ok(paths.into_iter().map(|(_, path)| path).collect())
    }
    let backups = matching_backups(&backup_dir, &format!("{db_name}.{suffix}"))
        .map_err(|_| "Error getting old backups.")?;
    for path in backups.iter().rev().skip(retain) {
        fs::remove_file(path).map_err(|_| "Error cleaning old backups.")?;
        for suffix in ["-shm", "-wal"] {
            let mut sidecar = path.as_os_str().to_owned();
            sidecar.push(suffix);
            let _ = fs::remove_file(&sidecar);
        }
    }

    debug!(
        "Backup completed successfully in {:.3} ms.",
        start.elapsed().as_secs_f32() * 1000.0
    );
    Ok(())
}

// Migrations
fn apply_migration_1(db: &mut Connection) {
    info!("Applying migration 1: Add expiry_time column to urls.");
    let tx = db
        .transaction()
        .expect("Unable to create transaction for migration 1.");
    tx.execute(
        "ALTER TABLE urls ADD COLUMN expiry_time INTEGER NOT NULL DEFAULT 0",
        (),
    )
    .expect("Unable to apply migration 1.");
    tx.pragma_update(None, "user_version", 1)
        .expect("Unable to set pragma: user_version.");
    tx.commit()
        .expect("Unable to commit transaction for migration 1.");
}
fn apply_migration_2(db: &mut Connection) {
    info!("Applying migration 2: Add notes column to urls.");
    let tx = db
        .transaction()
        .expect("Unable to create transaction for migration 2.");
    tx.execute("ALTER TABLE urls ADD COLUMN notes TEXT", ())
        .expect("Unable to apply migration 2.");
    tx.pragma_update(None, "user_version", 2)
        .expect("Unable to set pragma: user_version.");
    tx.commit()
        .expect("Unable to commit transaction for migration 2.");
}
fn apply_migration_3(
    db: &mut Connection,
    urls_fts_table_exists: bool,
) -> (HashSet<String>, HashSet<String>) {
    info!("Applying migration 3: Remove AUTOINCREMENT from id row.");
    let tx = db
        .transaction()
        .expect("Unable to create transaction for migration 2.");
    tx.execute("ALTER TABLE urls RENAME TO urls_old", ())
        .expect("Unable to temporarily rename urls to urls_old.");
    tx.execute(queries::URLS_TABLE_SCHEMA, ())
        .expect("Unable to create new urls table.");
    tx.execute(queries::URLS_MIGRATION_3, ())
        .expect("Unable to clone data to the new table.");
    tx.execute("DROP TABLE urls_old", ())
        .expect("Unable to delete old urls table.");
    if urls_fts_table_exists {
        tx.execute("DROP TABLE urls_fts", ())
            .expect("Unable to delete old urls_fts table.");
    }
    tx.pragma_update(None, "user_version", 3)
        .expect("Unable to set pragma: user_version.");
    tx.commit()
        .expect("Unable to commit transaction for migration 3.");
    db.execute("VACUUM", ())
        .expect("failed to vacuum database after migration 3.");
    (HashSet::from(["urls".to_owned()]), HashSet::new())
}
fn apply_migration_4(db: &mut Connection) -> Result<(), ErrorMessage> {
    info!(
        "Applying migration 4: Change expiry column type, add default to hits, and \
            add enabled column."
    );
    db.execute(
        "ALTER TABLE urls ADD COLUMN enabled BOOL NOT NULL DEFAULT TRUE",
        (),
    )
    .expect("Unable to apply migration 4.");
    let tx = db
        .transaction()
        .expect("Unable to create transaction for migration 4.");
    let schema_version = tx
        .query_one("PRAGMA schema_version", (), |row| row.get::<usize, i32>(0))
        .expect("Unable to read schema_version.")
        .add(1)
        .to_string();
    tx.execute_batch(&queries::URLS_MIGRATION_4.replace("{}", &schema_version))
        .expect("Unable to apply migration 4.");
    if tx
        .query_one("PRAGMA integrity_check", (), |row| {
            row.get::<usize, String>(0)
        })
        .expect("Unable to perform integrity_check.")
        != "ok"
    {
        return Err(ErrorMessage {
            code: 2,
            message: "Unable to verify integrity after migration 4.".to_string(),
        });
    }
    tx.pragma_update(None, "user_version", 5)
        .expect("Unable to set pragma: user_version.");
    tx.commit()
        .expect("Unable to commit transaction for migration 4.");
    Ok(())
}

fn create_indices(db: &mut Connection, tables: HashSet<String>, indices: HashSet<String>) {
    // Create index on short_url for faster lookups
    if !indices.contains("idx_short_url") {
        info!("Creating index idx_short_url on urls(short_url).");
        db.execute("CREATE UNIQUE INDEX idx_short_url ON urls (short_url)", ())
            .expect("Unable to create index on short_url.");
    }
    // Create index on expiry_time for faster lookups
    if !indices.contains("idx_expiry_time") {
        info!("Creating index idx_expiry_time on urls(expiry_time).");
        db.execute("CREATE INDEX idx_expiry_time ON urls (expiry_time)", ())
            .expect("Unable to create index on expiry_time.");
    }
    // Create partial index on enabled for faster lookups
    if !indices.contains("idx_enabled") {
        info!("Creating index idx_enabled on urls(enabled).");
        db.execute(
            "CREATE INDEX idx_enabled ON urls (enabled) WHERE enabled == TRUE",
            (),
        )
        .expect("Unable to create index on enabled.");
    }

    // Create FTS5 table if it doesn't exist, and also create triggers
    if !tables.contains("urls_fts") {
        info!("Creating FTS table urls_fts, and adding triggers.");
        let tx = db
            .transaction()
            .expect("Unable to create transaction for FTS table creation.");
        tx.execute(queries::FTS_TABLE_SCHEMA, ())
            .expect("Unable to create FTS table.");

        tx.execute("INSERT INTO urls_fts(urls_fts) VALUES ('rebuild')", ())
            .expect("Unable to populate FTS table.");
        for trigger in queries::FTS_TRIGGERS {
            tx.execute(trigger, ())
                .expect("Unable to create FTS trigger(s).");
        }

        tx.commit().expect("Unable to create FTS table.");
    }
}

fn apply_pragma(db: &mut Connection, use_wal_mode: bool, ensure_acid: bool) {
    let (journal_mode, synchronous) = match (use_wal_mode, ensure_acid) {
        (true, false) => ("WAL", "NORMAL"),
        (true, true) => ("WAL", "FULL"),
        (false, false) => ("DELETE", "FULL"),
        (false, true) => ("DELETE", "EXTRA"),
    };
    db.pragma_update(None, "journal_mode", journal_mode)
        .expect("Unable to set pragma: journal_mode.");
    db.pragma_update(None, "synchronous", synchronous)
        .expect("Unable to set pragma: synchronous.");
    db.pragma_update(None, "temp_store", "memory")
        .expect("Unable to set pragma: temp_store.");
    let tx = db
        .transaction()
        .expect("Unable to create transaction for pragma updates.");
    // Set some further optimizations and run vacuum if necessary
    tx.pragma_update(None, "journal_size_limit", "8388608")
        .expect("Unable to set pragma: journal_size_limit.");
    tx.pragma_update(None, "mmap_size", "16777216")
        .expect("Unable to set pragma: mmap_size.");
    // The schema should be up-to-date by this point
    tx.pragma_update(None, "user_version", USER_VERSION)
        .expect("Unable to set pragma: user_version.");
    tx.commit().expect("Unable to set correct pragma values.");

    db.execute("INSERT INTO urls_fts(urls_fts) VALUES('optimize')", ())
        .expect("Failed to optimize FTS index");

    let freelist_count = db
        .query_one("PRAGMA freelist_count", (), |r| r.get::<usize, i64>(0))
        .expect("Failed to get freelist_count.");
    let total_pages = db
        .query_one("PRAGMA page_count", (), |r| r.get::<usize, i64>(0))
        .expect("Failed to get freelist_count.");
    if freelist_count * FREELIST_RATIO_THRESHOLD > total_pages {
        db.execute("VACUUM", ())
            .expect("Failed to vacuum database.");
    }

    db.execute("PRAGMA optimize=0x10002", ())
        .expect("Unable to optimize database.");
    let link_count: i64 = db
        .query_one("SELECT COUNT(id) FROM urls", (), |row| row.get(0))
        .unwrap_or_default();
    debug!("Optimized database.");
    if link_count <= STAT_LINKS_THRESHOLD {
        debug!("Using bootstrap stat1 table.");
        db.execute_batch(queries::Z_STAT1_INIT)
            .expect("Error inserting bootstrap table.");
    }
}

// Initialize the database
pub(crate) fn init_db(
    db: &mut Connection,
    use_wal_mode: bool,
    ensure_acid: bool,
    disable_backups: bool,
) -> Result<(), ErrorMessage> {
    if let Some(db_path) = db.path() {
        if let Err(e) = manage_backups(
            &db_path.to_string().into(),
            disable_backups,
            BackupType::Init,
        ) {
            warn!("Init backup error: {e}")
        };
    } else {
        warn!("Failed to do init database backup.");
    }

    info!("Initializing database.");
    let (mut tables, mut indices) = db
        .prepare(queries::TABLE_LIST)
        .expect("Error preparing statement for database objects query.")
        .query_map((), |row| {
            Ok((row.get::<_, String>("type")?, row.get::<_, String>("name")?))
        })
        .expect("Error executing database objects query.")
        .filter_map(Result::ok)
        .fold(
            (HashSet::new(), HashSet::new()),
            |(mut tables, mut indices), (obj_type, name)| {
                match &*obj_type {
                    "table" => {
                        tables.insert(name);
                    }
                    "index" => {
                        indices.insert(name);
                    }
                    _ => {}
                }

                (tables, indices)
            },
        );

    let urls_table_exists = tables.contains("urls");
    let urls_fts_table_exists = tables.contains("urls_fts");

    let current_user_version: u32 = if urls_table_exists {
        db.query_row_and_then("PRAGMA user_version", (), |row| row.get(0))
            .unwrap_or_default()
    } else {
        USER_VERSION
    };
    if current_user_version > USER_VERSION {
        return Err(ErrorMessage {
            code: 2,
            message: "User version is greater than what's supported in this version. \
                Please update to the latest version."
                .to_string(),
        });
    }

    let current_application_id: i32 = db
        .query_row_and_then("PRAGMA application_id", (), |row| row.get(0))
        .unwrap_or_default();
    if current_application_id != 0
        || (urls_table_exists && urls_fts_table_exists && current_user_version > 1)
    {
        assert_eq!(
            current_application_id, APPLICATION_ID,
            "Incorrect application_id: The database file seems to belong to some other application."
        )
    } else {
        db.pragma_update(None, "application_id", APPLICATION_ID)
            .expect("Unable to set pragma: application_id.");
    }
    // Create table if it doesn't exist
    if !urls_table_exists {
        info!("Creating an empty urls table.");
        db.execute(
            queries::URLS_TABLE_SCHEMA,
            // expiry_time is added later during migration 1
            (),
        )
        .expect("Unable to initialize empty database.");
    }

    // Migration 1: Add expiry_time, introduced in 6.0.0
    if current_user_version < 1 {
        apply_migration_1(db);
    }
    // Migration 2: Add notes, introduced in 7.0.0
    if current_user_version < 3 {
        apply_migration_2(db);
    }
    // Migration 3: Remove AUTOINCREMENT from the id row
    if current_user_version < 4 {
        (tables, indices) = apply_migration_3(db, urls_fts_table_exists);
    }
    // Migration 4: Change expiry_time column type, add default value to hits,
    // and add enabled column, introduced in version 7.10.0
    if current_user_version < 5 {
        apply_migration_4(db)?;
    }

    create_indices(db, tables, indices);
    apply_pragma(db, use_wal_mode, ensure_acid);

    info!("Database initialization was successful.");
    Ok(())
}

// Open and return a rusqlite connection
pub(crate) fn open_db(path: &PathBuf, read_only: bool) -> Result<Connection, Error> {
    let flags = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
    };

    let conn = Connection::open_with_flags(path, flags)
        .inspect_err(|err| error!("Error while opening database: {err}"))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    if !read_only
        && conn.query_one("PRAGMA integrity_check", (), |row| {
            row.get::<usize, String>(0)
        })? != "ok"
    {
        error!("Database integrity check failed.");
        return Err(Error::SqliteFailure(
            ffi::Error::new(ffi::SQLITE_CORRUPT),
            Some("Database integrity check failed".to_string()),
        ));
    }
    Ok(conn)
}

// Perform a healthcheck
pub(crate) fn is_database_healthy(db: &Connection) -> Result<(), Error> {
    let healthy = db
        .query_row_and_then("PRAGMA application_id", (), |row| row.get::<usize, i32>(0))?
        == APPLICATION_ID;
    if healthy {
        Ok(())
    } else {
        Err(Error::InvalidQuery)
    }
}
