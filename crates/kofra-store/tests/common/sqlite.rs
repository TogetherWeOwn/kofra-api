//! `Db` on an in-process SQLite with the repository's migrations applied,
//! foreign keys on, as D1 runs them. A batch is one transaction. An outage can
//! start before any statement, or after a commit whose answer is then lost.

use std::cell::{Cell, RefCell};

use kofra_store::{Db, DbError, Done, Row, Stmt, Value};
use rusqlite::{Connection, ErrorCode, types::ValueRef};

pub struct SqliteDb {
    pub conn: RefCell<Connection>,
    pub outage_after: Cell<Option<u32>>,
    pub outage_once: Cell<bool>,
    pub outage_hit: Cell<bool>,
    /// The statements of each transaction that wrote rows.
    pub commits: RefCell<Vec<Vec<String>>>,
}

impl SqliteDb {
    pub fn new() -> Self {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../migrations");
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "sql"))
            .collect();
        files.sort();
        for f in files {
            conn.execute_batch(&std::fs::read_to_string(f).unwrap())
                .unwrap();
        }
        Self {
            conn: RefCell::new(conn),
            outage_after: Cell::new(None),
            outage_once: Cell::new(false),
            outage_hit: Cell::new(false),
            commits: RefCell::default(),
        }
    }

    fn step(&self) -> Result<(), DbError> {
        match self.outage_after.get() {
            Some(0) => {
                self.outage_hit.set(true);
                if self.outage_once.get() {
                    self.outage_after.set(None);
                }
                Err(DbError::Unavailable)
            }
            Some(left) => {
                self.outage_after.set(Some(left - 1));
                Ok(())
            }
            None => Ok(()),
        }
    }

    pub fn exec(&self, sql: &str, params: &[Value]) -> u64 {
        let conn = self.conn.borrow();
        one(&conn, &Stmt::new(sql, params.to_vec()))
            .unwrap()
            .changes
    }

    pub fn rows(&self, sql: &str, params: &[Value]) -> Vec<Row> {
        let conn = self.conn.borrow();
        one(&conn, &Stmt::new(sql, params.to_vec())).unwrap().rows
    }
}

fn to_sql(v: &Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as V;
    match v {
        Value::Null => V::Null,
        Value::Int(i) => V::Integer(*i),
        Value::Real(f) => V::Real(*f),
        Value::Text(s) => V::Text(s.clone()),
        Value::Blob(b) => V::Blob(b.clone()),
    }
}

fn error(e: rusqlite::Error) -> DbError {
    match &e {
        rusqlite::Error::SqliteFailure(f, msg) if f.code == ErrorCode::ConstraintViolation => {
            DbError::Constraint(msg.clone().unwrap_or_default())
        }
        _ => {
            eprintln!("sqlite: {e}");
            DbError::Other
        }
    }
}

fn one(conn: &Connection, s: &Stmt) -> Result<Done, DbError> {
    let mut stmt = conn.prepare(&s.sql).map_err(error)?;
    for (i, p) in s.params.iter().enumerate() {
        stmt.raw_bind_parameter(i + 1, to_sql(p)).map_err(error)?;
    }
    let names: Vec<String> = stmt.column_names().map(str::to_owned).collect();
    let readonly = stmt.readonly();
    let mut rows = Vec::new();
    {
        let mut it = stmt.raw_query();
        while let Some(r) = it.next().map_err(error)? {
            let mut row = Vec::with_capacity(names.len());
            for (i, n) in names.iter().enumerate() {
                let v = match r.get_ref(i).map_err(error)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(i) => Value::Int(i),
                    ValueRef::Real(f) => Value::Real(f),
                    ValueRef::Text(t) => Value::Text(String::from_utf8(t.to_vec()).unwrap()),
                    ValueRef::Blob(b) => Value::Blob(b.to_vec()),
                };
                row.push((n.clone(), v));
            }
            rows.push(Row(row));
        }
    }
    let changes = if readonly { 0 } else { conn.changes() };
    Ok(Done { rows, changes })
}

fn assert_epoch_guarded(stmts: &[Stmt]) {
    let writes = |s: &Stmt, table: &str| {
        ["INSERT INTO ", "UPDATE ", "DELETE FROM "]
            .iter()
            .any(|w| s.sql.contains(&format!("{w}{table}")))
    };
    let raises = |s: &Stmt| s.sql.contains("epoch = epoch + 1");
    let factor = stmts.iter().any(|s| {
        raises(s)
            || [
                "INSERT INTO account_passkeys",
                "DELETE FROM account_passkeys",
                "UPDATE account_totp_credentials SET enabled",
                "DELETE FROM account_totp_credentials",
            ]
            .iter()
            .any(|w| s.sql.contains(w))
    });
    let credential = stmts.iter().any(|s| {
        [
            "account_totp_credentials",
            "account_passkeys",
            "account_recovery_codes",
        ]
        .iter()
        .any(|t| writes(s, t))
    });
    if !factor && !credential {
        return;
    }
    let sql: Vec<&str> = stmts.iter().map(|s| s.sql.as_str()).collect();
    let mark = sql
        .iter()
        .position(|s| s.starts_with("UPDATE account_sessions SET epoch = -(?2 + 1)"));
    let ends_every_session = sql
        .iter()
        .any(|s| s.starts_with("DELETE FROM account_sessions WHERE user_id = ?1 AND"));
    if factor && !ends_every_session {
        assert!(
            mark.is_some()
                && stmts
                    .iter()
                    .any(|s| raises(s) && s.sql.contains("RETURNING epoch"))
                && sql
                    .last()
                    .is_some_and(|s| s.starts_with("UPDATE account_sessions SET epoch = ?2 + 1")),
            "a batch that changes a second factor or raises the epoch marks the keep session \
             (SET epoch = -(?2 + 1)), raises the user's epoch with RETURNING epoch, and ends by \
             stamping the keep session at ?2 + 1, or ends every session of the user:\n{sql:#?}"
        );
    }
    for (i, s) in sql.iter().enumerate() {
        let guard = if mark.is_some_and(|m| i > m) {
            "-(?2 + 1)"
        } else {
            "epoch = ?2"
        };
        assert!(
            s.starts_with("SELECT") || s.contains(guard),
            "every write of a credential batch is guarded by the expected epoch ?2, and every \
             write after the keep-session mark by the mark -(?2 + 1); statement {i} is not:\n{sql:#?}"
        );
    }
}

impl SqliteDb {
    fn committed(&self, stmts: &[Stmt], done: &[Done]) {
        let wrote = stmts.iter().zip(done).filter(|(_, d)| d.changes > 0);
        let commit: Vec<String> = wrote.map(|(s, _)| s.sql.clone()).collect();
        if !commit.is_empty() {
            self.commits.borrow_mut().push(commit);
        }
    }
}

impl Db for SqliteDb {
    async fn run(&self, stmt: &Stmt) -> Result<Done, DbError> {
        self.step()?;
        let done = one(&self.conn.borrow(), stmt)?;
        self.committed(std::slice::from_ref(stmt), std::slice::from_ref(&done));
        self.step()?;
        Ok(done)
    }

    async fn batch(&self, stmts: &[Stmt]) -> Result<Vec<Done>, DbError> {
        assert_epoch_guarded(stmts);
        let mut conn = self.conn.borrow_mut();
        let tx = conn.transaction().map_err(error)?;
        let mut out = Vec::with_capacity(stmts.len());
        for s in stmts {
            self.step()?;
            out.push(one(&tx, s)?);
        }
        self.step()?;
        tx.commit().map_err(error)?;
        self.committed(stmts, &out);
        self.step()?;
        Ok(out)
    }
}
