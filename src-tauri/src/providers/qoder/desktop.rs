//! The desktop database is per home. CLI profiles outside a home's
//! default .qoder directory have no implicit link to a desktop database.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use rusqlite::{Connection, OpenFlags};

fn database(config: &Path) -> Result<Option<Connection>> {
    let Some(home) = config.parent().filter(|_| config.ends_with(".qoder")) else {
        return Ok(None);
    };
    // Honor a redirected Roaming directory on Windows. Extra homes can
    // belong to another OS, including a mounted Windows profile under WSL.
    let native = dirs::home_dir()
        .filter(|primary| primary == home && cfg!(any(windows, target_os = "macos")))
        .and_then(|_| dirs::data_dir());
    let mac = home.join("Library/Application Support");
    let win = home.join("AppData/Roaming");
    let layouts = if cfg!(windows) {
        [win, mac]
    } else {
        [mac, win]
    };
    for base in native.into_iter().chain(layouts) {
        let path = base.join("com.qoder.app.stable/main.sqlite");
        if path.try_exists()? {
            return Ok(Some(Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?));
        }
    }
    Ok(None)
}

#[cfg(any(target_os = "macos", all(windows, feature = "gui"), test))]
pub(super) fn has_task(config: &Path, id: &str) -> Result<bool> {
    let Some(conn) = database(config)? else {
        return Ok(false);
    };
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_sessions WHERE session_id = ?1 AND deleted_at IS NULL)",
        [id],
        |row| row.get(0),
    )?)
}

pub(super) fn titles(projects: &Path) -> Result<HashMap<String, String>> {
    let Some(config) = projects.parent() else {
        return Ok(HashMap::new());
    };
    let Some(conn) = database(config)? else {
        return Ok(HashMap::new());
    };
    let mut stmt = conn.prepare(
        "SELECT session_id, title FROM chat_sessions WHERE deleted_at IS NULL AND title IS NOT NULL",
    )?;
    let mut titles = HashMap::new();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let title: String = row.get(1)?;
        if !title.trim().is_empty() {
            titles.insert(row.get(0)?, title);
        }
    }
    Ok(titles)
}
