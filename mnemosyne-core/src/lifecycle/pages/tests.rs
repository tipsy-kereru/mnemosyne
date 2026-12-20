use super::*;

fn graph() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    migration::initialize(&conn).unwrap();
    conn.execute_batch(r#"
      INSERT INTO entities (id,type,name,properties,created_at,updated_at,source_channel) VALUES
       ('one','person','Alice','{"source_files":["text://test","graph://two"],"conflicts":{"role":[{"existing":"writer","incoming":"token=keep-private"}]}}','','','cli'),
       ('two','person','Alice','{"source_file":"text://test"}','','','cli'),
       ('hidden','person','Excluded','{"source_file":"text://private"}','','','work-slack');
      INSERT INTO relations (id,source_id,target_id,relation_type,properties,created_at,source_channel) VALUES
       ('ok','one','two','knows','{}','','cli'),
       ('no','one','hidden','restricted','{}','','cli');"#).unwrap();
    conn
}

#[test]
fn dry_run_links_collisions_and_manual_boundaries() -> Result<()> {
    let conn = graph();
    let db = Db::new(&conn);
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("wiki");
    let mut args = json!({"wiki_root":root,"dry_run":true});
    let plan = run(&db, "rebuild", &args)?;
    assert!(!root.exists());
    args["dry_run"] = json!(false);
    let result = run(&db, "rebuild", &args)?;
    assert_eq!(result["paths"], plan["paths"]);
    let alice = root.join("entities/person/alice.md");
    let page = fs::read_to_string(&alice)?;
    assert!(
        page.contains("[[sources/daily/text-test|text://test]]")
            && page.contains("[[sources/daily/two|two]]")
    );
    assert!(page.contains("knows") && !page.contains("restricted"));
    assert!(page.contains("Needs review") && !page.contains("keep-private"));
    let source = fs::read_to_string(root.join("sources/daily/text-test.md"))?;
    assert!(source.contains(&format!(
        "[[entities/person/alice-{}|Alice]]",
        short_hash("two")
    )));
    assert!(!root.join("entities/person/excluded.md").exists());
    fs::write(
        &alice,
        page.replace(START, &format!("Human preface\n{START}")) + "Afterword\n",
    )?;
    run(&db, "rebuild", &args)?;
    let page = fs::read_to_string(&alice)?;
    assert!(page.contains("Human preface") && page.ends_with("Afterword\n") && markers(&page));
    let status = run(&db, "status", &args)?;
    assert_eq!(status["entity_pages"], 2);
    assert_eq!(status["broken_links"], 0);
    assert_eq!(status["contradictions"]["unresolved"], 1);
    args["strict"] = json!(true);
    assert_eq!(run(&db, "lint", &args)?["ok"], false);
    fs::write(&alice, page.replace(END, "[[missing]]"))?;
    let issues = run(&db, "lint", &args)?;
    assert!(issues["errors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["code"] == "broken-link"));
    assert!(run(&db, "rebuild", &args).is_err());
    assert!(fs::read_to_string(&alice)?.ends_with("Afterword\n"));
    Ok(())
}

#[test]
fn tombstones_are_stable_redacted_and_non_destructive() -> Result<()> {
    let conn = graph();
    let db = Db::new(&conn);
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let raw = root.join("gone.md");
    fs::write(&raw, "not public")?;
    conn.execute(
        "UPDATE entities SET properties=? WHERE id='one'",
        [json!({"source_file":raw}).to_string()],
    )?;
    let mut args = json!({"wiki_root":root,"ingest_sources":[{"ingest_source":raw,"source_text":"not public"}]});
    run(&db, "rebuild", &args)?;
    assert!(!fs::read_to_string(root.join("sources/daily/gone.md"))?.contains("not public"));
    assert!(fs::read_to_string(root.join("log.md"))?.contains("ingest | gone.md"));
    let page = root.join("entities/person/alice.md");
    let original = fs::read_to_string(&page)? + "Keep this note. token=private-note\n";
    fs::write(&page, &original)?;
    fs::remove_file(&raw)?;
    conn.execute_batch("DELETE FROM relations;DELETE FROM entities WHERE id='one';")?;
    let plan = run(&db, "prune", &args)?;
    assert_eq!(plan["kind_counts"]["missing-raw-source"], 1);
    assert_eq!(plan["kind_counts"]["stale-wiki-source-page"], 1);
    assert_eq!(plan["kind_counts"]["stale-wiki-entity-page"], 1);
    assert!(!root.join("tombstones").exists());
    assert!(!plan.to_string().contains("private-note"));
    args["apply_tombstones"] = json!(true);
    let written = run(&db, "prune", &args)?;
    let path = written["tombstone_paths"][0].as_str().unwrap();
    assert!(fs::read_to_string(path)?.contains("Keep this note."));
    assert_eq!(
        written["tombstone_paths"],
        run(&db, "prune", &args)?["tombstone_paths"]
    );
    assert_eq!(fs::read_to_string(page)?, original);
    assert_eq!(entities(&db)?.len(), 1);
    Ok(())
}

#[test]
fn writer_does_not_steal_locks_or_replace_unmanaged_pages() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let args = json!({"lock_timeout":0});
    let lock = Lock::acquire(root, "test", &args)?;
    assert!(Lock::acquire(root, "test", &args).is_err());
    let path = lock.path.clone();
    fs::write(&path, r#"{"owner_token":"other"}"#)?;
    drop(lock);
    assert!(path.exists());
    fs::remove_file(path)?;
    let index = root.join("index.md");
    fs::write(&index, "personal index")?;
    assert!(publish(&index, format!("{START}\n{END}")).is_err());
    assert_eq!(fs::read_to_string(index)?, "personal index");
    Ok(())
}

#[test]
fn lifecycle_graph_publishes_only_its_current_index() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let conn = Connection::open(temp.path().join("kg.db"))?;
    migration::initialize(&conn)?;
    let db = Db::new(&conn);
    db.bump(true)?;
    let root = temp.path().join("wiki");
    let args = json!({"wiki_root":root});
    let result = run(&db, "rebuild", &args)?;
    assert_eq!(result["path_count"], 1);
    assert!(fs::read_to_string(root.join("index.md"))?.contains("page_type: lifecycle-index"));
    assert_eq!(db.state()?["wiki_dirty"], false);
    assert!(!root.join("entities").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn linked_destination_cannot_escape_root() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("wiki");
    fs::create_dir(&root)?;
    std::os::unix::fs::symlink(temp.path(), root.join("sources"))?;
    let conn = graph();
    assert!(run(&Db::new(&conn), "rebuild", &json!({"wiki_root":root})).is_err());
    assert!(!temp.path().join("daily").exists());
    Ok(())
}
