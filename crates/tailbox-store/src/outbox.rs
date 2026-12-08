//! [`OutboxStore`] on SQLite: messages waiting to be sent survive a restart.

use crate::db::Store;
use crate::error::db_err;
use rusqlite::{Row, params};
use tailbox_core::state::SendId;
use tailbox_core::{AccountId, Draft, OutboxItem, OutboxStore, PortError, PortResult};

fn item_from_row(account: &AccountId, r: &Row<'_>) -> rusqlite::Result<OutboxItem> {
    let draft: String = r.get(1)?;
    let draft: Draft = serde_json::from_str(&draft).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(OutboxItem {
        id: SendId(r.get(0)?),
        account: account.clone(),
        draft,
        attempts: r.get(2)?,
        sent_copy: r.get(3)?,
    })
}

impl OutboxStore for Store {
    fn save(&self, item: &OutboxItem) -> PortResult<()> {
        let draft = serde_json::to_string(&item.draft)
            .map_err(|e| PortError::Storage(format!("cannot encode draft: {e}")))?;
        self.conn()
            .execute(
                "INSERT OR REPLACE INTO outbox (id, account, draft, attempts, sent_copy)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    item.id.0,
                    item.account.0,
                    draft,
                    item.attempts,
                    item.sent_copy
                ],
            )
            .map(drop)
            .map_err(db_err)
    }

    fn load(&self, account: &AccountId) -> PortResult<Vec<OutboxItem>> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare_cached(
                "SELECT id, draft, attempts, sent_copy FROM outbox WHERE account = ?1 ORDER BY id",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([&account.0], |r| item_from_row(account, r))
            .map_err(db_err)?;
        rows.collect::<Result<_, _>>().map_err(db_err)
    }

    fn remove(&self, id: SendId) -> PortResult<()> {
        self.conn()
            .execute("DELETE FROM outbox WHERE id = ?1", [id.0])
            .map(drop)
            .map_err(db_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::MIGRATIONS;
    use tailbox_core::Address;

    fn item(id: u64, account: &str, attempts: u32) -> OutboxItem {
        OutboxItem {
            id: SendId(id),
            account: AccountId::new(account),
            draft: Draft {
                from: Address::named("Me", "me@example.org"),
                to: vec![Address::new("bob@example.org")],
                subject: format!("Ünïcode {id} \"quoted\""),
                body: "Hi\nBob".into(),
                ..Draft::default()
            },
            attempts,
            sent_copy: None,
        }
    }

    #[test]
    fn roundtrip_keeps_every_field() {
        let s = Store::open_in_memory().unwrap();
        let mut full = item(7, "a", 3);
        full.sent_copy = Some(vec![0, 1, 255, b'\r', b'\n']);
        full.draft.html = Some("<p>x</p>".into());
        s.save(&full).unwrap();
        assert_eq!(s.load(&AccountId::new("a")).unwrap(), vec![full]);
    }

    #[test]
    fn items_are_ordered_by_id_and_filtered_by_account() {
        let s = Store::open_in_memory().unwrap();
        for (id, acc) in [(5, "a"), (2, "a"), (3, "b"), (9, "a")] {
            s.save(&item(id, acc, 0)).unwrap();
        }
        let ids = |acc: &str| -> Vec<u64> {
            s.load(&AccountId::new(acc))
                .unwrap()
                .iter()
                .map(|i| i.id.0)
                .collect()
        };
        assert_eq!(ids("a"), [2, 5, 9]);
        assert_eq!(ids("b"), [3]);
        assert_eq!(ids("none"), Vec::<u64>::new());
    }

    #[test]
    fn save_replaces_and_remove_deletes() {
        let s = Store::open_in_memory().unwrap();
        s.save(&item(1, "a", 0)).unwrap();
        s.save(&item(1, "a", 4)).unwrap();
        let got = s.load(&AccountId::new("a")).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].attempts, 4);
        s.remove(SendId(1)).unwrap();
        s.remove(SendId(1)).unwrap(); // absent: no error
        assert_eq!(s.load(&AccountId::new("a")).unwrap(), vec![]);
    }

    #[test]
    fn items_survive_reopening_a_file_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        let mut queued = item(1, "a", 2);
        queued.sent_copy = Some(b"raw".to_vec());
        {
            let s = Store::open(&path).unwrap();
            s.save(&queued).unwrap();
            s.save(&item(2, "a", 0)).unwrap();
            s.remove(SendId(2)).unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert_eq!(s.load(&AccountId::new("a")).unwrap(), vec![queued]);
    }

    #[test]
    fn migration_adds_the_outbox_to_an_existing_database() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        MIGRATIONS.to_version(&mut conn, 2).unwrap();
        let has = |c: &rusqlite::Connection| -> bool {
            c.query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'outbox'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
                == 1
        };
        assert!(!has(&conn));
        MIGRATIONS.to_latest(&mut conn).unwrap();
        assert!(has(&conn));
    }

    #[test]
    fn corrupt_payload_and_storage_errors_surface_as_storage_errors() {
        let s = Store::open_in_memory().unwrap();
        s.exec("INSERT INTO outbox (id, account, draft, attempts) VALUES (1, 'a', '{', 0);");
        let err = s.load(&AccountId::new("a")).unwrap_err();
        assert!(matches!(err, PortError::Storage(_)), "{err}");
        s.exec("DROP TABLE outbox;");
        assert!(s.save(&item(1, "a", 0)).is_err());
        assert!(s.load(&AccountId::new("a")).is_err());
        assert!(s.remove(SendId(1)).is_err());
    }
}
