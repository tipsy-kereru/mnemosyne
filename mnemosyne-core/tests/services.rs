#![cfg(not(feature = "host-sqlite"))]

use mnemosyne_core::{init, query, write, Result};
use serde_json::json;

#[test]
fn in_process_clients_share_committed_records_and_reject_isolated_writes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("graph.db");
    let search = || query(Some(db.clone()), "search:orchard", None, false);
    assert!(search().is_err());
    assert!(!db.exists());
    init(&db)?;
    let mut entity = json!({
        "action": "create", "kind": "entity", "id": "note:orchard",
        "name": "Orchard", "type": "note", "source_channel": "work-slack"
    });
    assert!(write(&db, entity.clone()).is_err());
    assert_eq!(search()?["count"], 0);
    entity["source_channel"] = "cli".into();
    assert_eq!(write(&db, entity)?["status"], "created");
    assert_eq!(search()?["results"][0]["id"], "note:orchard");
    Ok(())
}
