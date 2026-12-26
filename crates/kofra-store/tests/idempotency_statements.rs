#![allow(clippy::unwrap_used)]

#[path = "common/sqlite.rs"]
#[allow(dead_code)]
mod sqlite;

use std::{cell::Cell, rc::Rc};

use kofra_api_core::{
    idempotency::Begin,
    ports::{IdempotencyStore, PortError},
};
use kofra_store::{Db, DbError, Done, Stmt, api::SqlIdempotency};
use pollster::block_on;
use sqlite::SqliteDb;

const T0: u64 = 1_795_082_400_000;
const LEASE: u64 = 60_000;
const TTL: u64 = 500_000;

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

    let begin = block_on(store.begin("ws_a", "k", &fp, T0 + 1, LEASE, TTL)).unwrap();
    assert_eq!(begin, Begin::InFlight);
    assert_eq!(db.take(), 3, "a refused claim");

    let begin = block_on(store.begin("ws_a", "k", &[2_u8; 32], T0 + 1, LEASE, TTL)).unwrap();
    assert_eq!(begin, Begin::Mismatch);
    assert_eq!(db.take(), 3, "a mismatched claim");

    let begin = block_on(store.begin("ws_a", "k", &fp, T0 + LEASE, LEASE, TTL)).unwrap();
    assert_eq!(
        begin,
        Begin::Started {
            claimed_at_ms: T0 + LEASE
        }
    );
    assert_eq!(db.take(), 1, "a claim taken over");
}

#[test]
fn retry_after_a_lost_acknowledgement_preserves_the_original_claim() {
    let begin = |db: &Rc<SqliteDb>, now| {
        let store = SqlIdempotency::new(Rc::clone(db));
        block_on(store.begin("ws_a", "k", &[1; 32], now, LEASE, TTL))
    };
    let claims = |db: &SqliteDb| db.rows("SELECT * FROM api_idempotency", &[]);

    let acknowledged = Rc::new(SqliteDb::new());
    assert_eq!(
        begin(&acknowledged, T0),
        Ok(Begin::Started { claimed_at_ms: T0 })
    );
    let expected = claims(&acknowledged);
    assert_eq!(expected.len(), 1);

    let db = Rc::new(SqliteDb::new());
    db.outage_once.set(true);
    db.outage_after.set(Some(1));
    assert!(matches!(begin(&db, T0), Err(PortError::Unavailable { .. })));
    assert!(db.outage_hit.get());

    assert_eq!(begin(&db, T0 + 1), Ok(Begin::InFlight));
    assert_eq!(claims(&db), expected);
    assert_eq!(db.commits.borrow().len(), 1);
}
