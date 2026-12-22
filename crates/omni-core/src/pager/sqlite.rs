use super::{LIST_PAGE, Mode, Preview, Request, base64};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags, config::DbConfig, limits::Limit, types::ValueRef};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const MAX_BYTES: usize = 2 << 20;
const OBJECTS: usize = 2048;

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn open(path: &Path, cancelled: Arc<AtomicBool>) -> Result<Connection> {
    // Don't use immutable=1: SQLite needs its usual locking and WAL visibility.
    // Don't enable URI interpretation or create a missing database.
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    db.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_BYTES as i32)?;
    db.set_limit(Limit::SQLITE_LIMIT_COLUMN, 256)?;
    db.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    let deadline = Instant::now() + Duration::from_secs(3);
    db.progress_handler(
        1000,
        Some(move || cancelled.load(Ordering::Relaxed) || Instant::now() >= deadline),
    );
    db.execute_batch(
        "PRAGMA query_only=ON; PRAGMA temp_store=MEMORY; PRAGMA cache_size=-2048; BEGIN;",
    )?;
    Ok(db)
}

pub(super) fn browse(
    path: &Path,
    table: Option<String>,
    req: &Request,
    cancelled: Arc<AtomicBool>,
) -> Result<Preview> {
    let db = open(path, cancelled)?;
    let journal: String = db.query_row("PRAGMA main.journal_mode", [], |r| r.get(0))?;
    let mut tables = BTreeSet::new();
    let mut objects = db.prepare("PRAGMA main.table_list")?;
    let mut items = objects.query([])?;
    let mut count = 0;
    while let Some(row) = items.next()? {
        count += 1;
        ensure!(count <= OBJECTS, "Over {OBJECTS} SQLite objects");
        let name: String = row.get(1)?;
        ensure!(name.len() <= 1024, "Table name exceeds 1024 bytes");
        if row.get::<_, String>(2)? == "table" && !name.starts_with("sqlite_") {
            tables.insert(name);
        }
    }
    let indexes: i64 = db.query_row(
        "SELECT count(*) FROM main.sqlite_schema WHERE type='index'",
        [],
        |r| r.get(0),
    )?;
    let mut view = Preview {
        mode: Mode::Sqlite(table.clone()),
        metadata: vec![
            ("Tables".into(), tables.len().to_string()),
            ("Indexes".into(), indexes.to_string()),
            ("Journal".into(), journal),
            ("Snapshot".into(), "Read-only per page".into()),
        ],
        ..Preview::default()
    };
    if let Some(name) = table {
        ensure!(tables.contains(&name), "Ordinary table no longer available");
        rows(&db, &name, req, &mut view)?;
    } else {
        let entries: Vec<_> = tables
            .iter()
            .filter(|name| name.contains(&req.filter))
            .map(|s| (s.escape_debug().to_string(), s.clone()))
            .collect();
        view.summary = format!("SQLite · {} of {} tables", entries.len(), tables.len());
        view.list(entries, req.offset);
        let mut schema = db.prepare("SELECT sql FROM main.sqlite_schema WHERE sql IS NOT NULL AND name NOT GLOB 'sqlite_*' ORDER BY rowid")?;
        let mut sql = String::new();
        for (i, item) in schema.query_map([], |r| r.get::<_, String>(0))?.enumerate() {
            let item = item?;
            ensure!(
                i < OBJECTS && sql.len() + item.len() <= MAX_BYTES,
                "SQLite schema too large"
            );
            sql.push_str(&item);
            sql.push_str(";\n");
        }
        view.text = sql.clone();
        view.output("Schema SQL", "schema.sql", sql.into_bytes());
    }
    Ok(view)
}

// Text fields which spreadsheet software may interpret as formulas get
// prefixed in CSV only. JSON Lines preserves original values and types.
fn csv_field(value: &str, text: bool) -> String {
    let prefix = if text && value.trim_start().starts_with(['=', '+', '-', '@']) {
        "'"
    } else {
        ""
    };
    format!("\"{prefix}{}\"", value.replace('"', "\"\""))
}

fn rows(db: &Connection, name: &str, req: &Request, view: &mut Preview) -> Result<()> {
    let table = quote(name);
    let mut fields = Vec::new();
    let mut types = Vec::new();
    let mut info = db.prepare(&format!("PRAGMA main.table_xinfo({table})"))?;
    let mut columns = info.query([])?;
    while let Some(row) = columns.next()? {
        if row.get::<_, i32>(6)? == 1 {
            continue;
        }
        let column: String = row.get(1)?;
        ensure!(column.len() <= 1024, "Column name too long");
        types.push(format!("{} {}", column, row.get::<_, String>(2)?));
        fields.push(column);
    }
    ensure!(
        !fields.is_empty() && fields.len() <= 128,
        "Expected 1–128 visible columns"
    );
    let mut fk = db.prepare(&format!("PRAGMA main.foreign_key_list({table})"))?;
    let mut foreign = Vec::new();
    for item in fk.query_map([], |r| {
        Ok(format!(
            "{} → {}",
            r.get::<_, String>(3)?,
            r.get::<_, String>(2)?
        ))
    })? {
        ensure!(foreign.len() < 256, "Too many foreign keys");
        foreign.push(item?);
    }
    view.metadata.extend([
        ("Table".into(), name.into()),
        ("Columns".into(), types.join(", ")),
        (
            "Foreign keys".into(),
            if foreign.is_empty() {
                "None".into()
            } else {
                foreign.join(", ")
            },
        ),
    ]);
    let quoted: Vec<_> = fields.iter().map(|s| quote(s)).collect();
    let condition = quoted
        .iter()
        .map(|s| format!("instr(CAST({s} AS TEXT),?1)>0"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let sql = format!(
        "SELECT {} FROM main.{table} WHERE ?1='' OR {condition} LIMIT {} OFFSET ?2",
        quoted.join(","),
        LIST_PAGE + 1
    );
    let mut statement = db.prepare(&sql)?;
    let mut rows = statement.query((&req.filter, req.offset))?;
    let mut csv = fields
        .iter()
        .map(|s| csv_field(s, true))
        .collect::<Vec<_>>()
        .join(",")
        + "\r\n";
    let mut lines = String::new();
    view.text = fields
        .iter()
        .map(|s| s.escape_debug().to_string())
        .collect::<Vec<_>>()
        .join("\t")
        + "\n";
    view.offset = req.offset;
    view.previous = req.offset.checked_sub(LIST_PAGE);
    let mut count = 0;
    while let Some(row) = rows.next()? {
        if count == LIST_PAGE {
            view.next = Some(req.offset + LIST_PAGE);
            break;
        }
        let mut record = serde_json::Map::new();
        for (i, column) in fields.iter().enumerate() {
            let raw = row.get_ref(i)?;
            let value = match raw {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => Value::from(n),
                ValueRef::Real(n) => {
                    ensure!(n.is_finite(), "Non-finite value cannot be exported as JSON");
                    Value::from(n)
                }
                ValueRef::Text(b) => Value::from(std::str::from_utf8(b)?),
                ValueRef::Blob(b) => json!({"base64":base64(b)}),
            };
            let display = match &value {
                Value::Null => String::new(),
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            if i > 0 {
                csv.push(',');
                view.text.push('\t');
            }
            csv.push_str(&csv_field(&display, matches!(raw, ValueRef::Text(_))));
            view.text.push_str(&value.to_string());
            record.insert(column.clone(), value);
            ensure!(
                csv.len() <= MAX_BYTES && view.text.len() <= MAX_BYTES,
                "Page exceeds 2 MiB. Narrow the filter."
            );
        }
        lines.push_str(&serde_json::to_string(&record)?);
        ensure!(
            lines.len() <= MAX_BYTES,
            "JSONL exceeds 2 MiB. Narrow the filter."
        );
        lines.push('\n');
        csv.push_str("\r\n");
        view.text.push('\n');
        count += 1;
    }
    view.summary = format!(
        "{} · {count} rows · offset {} · SQLite",
        name.escape_debug(),
        req.offset
    );
    view.warning = Some(
        "Visible rows only · CSV uses blank NULLs and guards formula-like text · blobs are Base64"
            .into(),
    );
    view.output("CSV", "rows.csv", csv.into_bytes());
    view.output("JSONL", "rows.jsonl", lines.into_bytes());
    Ok(())
}
