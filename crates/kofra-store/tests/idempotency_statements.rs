//! A new idempotency claim costs one database statement; only a refused
//! claim adds the read that tells why.

#[path = "common/sqlite.rs"]
#[allow(dead_code)]
mod sqlite;

use std::{cell::Cell, rc::Rc};

use kofra_api_core::{idempotency::Begin, ports::IdempotencyStore};
use kofra_store::{Db, DbError, Done, Stmt, api::SqlIdempotency};
use pollster::block_on;
use sqlite::SqliteDb;

const T0: u64 = 1_795_082_400_000;
const LEASE: u64 = 60_000;
const TTL: u64 = 500_000;

/// Counts the statements that reach the database.
struct Counting {
    inner: Rc<SqliteDb>,
    statements: Cell<u32>,
}

impl Counting {
    fn take(&self) -> u32 {
        self.statements.replace(0)
    }
}

impl Db for Counting {
    async fn run(&self, stmt: &Stmt) -> Result<Done, DbError> {
        self.statements.set(self.statements.get() + 1);
        self.inner.run(stmt).await
    }

    async fn batch(&self, stmts: &[Stmt]) -> Result<Vec<Done>, DbError> {
        self.statements
            .set(self.statements.get() + u32::try_from(stmts.len()).unwrap());
        self.inner.batch(stmts).await
    }
}

#[test]
fn a_new_claim_is_one_statement_and_a_refusal_two_more() {
    let db = Rc::new(Counting {
        inner: Rc::new(SqliteDb::new()),
        statements: Cell::new(0),
    });
    let store = SqlIdempotency::new(Rc::clone(&db));
    let fp = [1_u8; 32];

    let begin = block_on(store.begin("ws_a", "k", &fp, T0, LEASE, TTL)).unwrap();
    assert_eq!(begin, Begin::Started { claimed_at_ms: T0 });
    assert_eq!(db.take(), 1, "a new claim");

    // The same request while its claim is held: refused, then classified
    // from the same transaction as a second claim attempt.
    let begin = block_on(store.begin("ws_a", "k", &fp, T0 + 1, LEASE, TTL)).unwrap();
    assert_eq!(begin, Begin::InFlight);
    assert_eq!(db.take(), 3, "a refused claim");

    // A different request with the key is refused the same way.
    let begin = block_on(store.begin("ws_a", "k", &[2_u8; 32], T0 + 1, LEASE, TTL)).unwrap();
    assert_eq!(begin, Begin::Mismatch);
    assert_eq!(db.take(), 3, "a mismatched claim");

    // A claim past its lease is taken over in one statement.
    let begin = block_on(store.begin("ws_a", "k", &fp, T0 + LEASE, LEASE, TTL)).unwrap();
    assert_eq!(
        begin,
        Begin::Started {
            claimed_at_ms: T0 + LEASE
        }
    );
    assert_eq!(db.take(), 1, "a claim taken over");
}
