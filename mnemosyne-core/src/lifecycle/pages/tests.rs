use super::*;

#[cfg(target_os = "macos")]
#[test]
fn system_temp_aliases_do_not_authorize_nested_links() -> Result<()> {
    check_path(Path::new("/var/folders"))?;
    let dir = tempfile::tempdir_in("/tmp")?;
    check_path(&dir.path().join("new-wiki"))?;
    let link = dir.path().join("var");
    std::os::unix::fs::symlink("/private/var", &link)?;
    assert!(check_path(&link.join("folders")).is_err());
    assert!(check_path(Path::new("/tmp")).is_err());
    Ok(())
}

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
fn review_changes_only_metadata_and_preserves_history_and_visibility() -> Result<()> {
    let conn = graph();
    conn.execute_batch(
        r#"UPDATE entities SET scope_id='project' WHERE id='one';
        UPDATE entities SET properties='{"conflicts":{"role":"private"}}' WHERE id='hidden';"#,
    )?;
    let db = Db::new(&conn);
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("wiki");
    let mut args = json!({"wiki_root":root});
    let listed = run(&db, "contradictions", &args)?;
    assert_eq!(listed["count"], 1);
    assert!(!listed.to_string().contains("private"));
    assert_eq!(listed["items"][0]["conflict_id"], "c_3b3dc81446");
    args = json!({"wiki_root":root,"conflict_id":"c_3b3dc81446","resolution":"accepted_existing","note":"reviewed","reviewer":"qa","dry_run":true});
    let dry = run(&db, "resolve", &args)?;
    assert_eq!(dry["after"]["review_note"], "reviewed");
    assert_eq!(run(&db, "contradictions", &args)?, listed);
    args["dry_run"] = json!(false);
    let result = run(&db, "resolve", &args)?;
    assert_eq!(result["before"], listed["items"][0]);
    assert_eq!(result["after"]["conflict_id"], args["conflict_id"]);
    assert_eq!(run(&db, "contradictions", &args)?["count"], 0);
    args["all"] = json!(true);
    assert_eq!(
        run(&db, "contradictions", &args)?["items"][0],
        result["after"]
    );
    let props: String = conn.query_row("SELECT h.properties FROM entity_history h JOIN entities e ON h.entity_id=e.id AND e.version=h.version WHERE e.id='one' AND e.scope_id='project' AND e.source_channel='cli' AND h.version=2 AND h.properties=e.properties",(),|r|r.get(0))?;
    let stored = parse(&props)?;
    assert!(stored.get("scope_id").is_none());
    assert_eq!(
        stored["conflicts"]["role"][0]["incoming"],
        "token=keep-private"
    );
    assert_eq!(stored["conflicts"]["role"][0]["reviewer"], "qa");
    conn.execute(
        "INSERT INTO lifecycle_managed(kind,target_id) VALUES ('entity','one')",
        (),
    )?;
    args["resolution"] = json!("unresolved");
    assert!(run(&db, "resolve", &args)
        .unwrap_err()
        .to_string()
        .contains("lifecycle-managed"));
    assert_eq!(
        run(&db, "contradictions", &args)?["items"][0],
        result["after"]
    );
    assert!(!root.exists());
    Ok(())
}

#[test]
fn legacy_scalar_review_keeps_id_and_other_conflicts() -> Result<()> {
    let conn = graph();
    conn.execute_batch(r#"UPDATE entities SET properties='{"owner":"alice","conflicts":{"owner":"bob","date":[{"incoming":"later"}]}}' WHERE id='one'"#)?;
    let db = Db::new(&conn);
    let temp = tempfile::tempdir()?;
    let mut args = json!({"wiki_root":temp.path(),"resolution":"ambiguous"});
    let items = run(&db, "contradictions", &args)?;
    args["conflict_id"] = items["items"][1]["conflict_id"].clone();
    let result = run(&db, "resolve", &args)?;
    assert_eq!(result["after"]["existing"], "alice");
    assert_eq!(result["after"]["incoming"], "bob");
    let remaining = run(&db, "contradictions", &args)?;
    assert_eq!(remaining["items"], json!([items["items"][0]]));
    args["all"] = json!(true);
    assert_eq!(
        run(&db, "contradictions", &args)?["items"][1],
        result["after"]
    );
    Ok(())
}

#[test]
fn local_candidates_are_opt_in_scope_isolated_and_preserve_notes() -> Result<()> {
    let conn = graph();
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("wiki");
    let source = temp.path().join("brief.md");
    fs::write(&source, "Standup: active token=secret-value")?;
    conn.execute(
        "UPDATE entities SET properties=? WHERE id='one'",
        [
            json!({"source_file":source,"status":"active","owner":"alice","due date":"2026-01-01"})
                .to_string(),
        ],
    )?;
    conn.execute_batch(r#"UPDATE entities SET name='Alice',properties='{"state":"inactive","role":"bob","deadline":"2026-01-02"}' WHERE id IN ('two','hidden');
        INSERT INTO entities(id,type,name,created_at,updated_at,scope_id,properties) VALUES ('other','person','Alice','','','unrelated','{"status":"inactive"}');"#)?;
    let db = Db::new(&conn);
    let mut args = json!({"wiki_root":root});
    let result = run(&db, "semantic-contradictions", &args)?;
    assert_eq!(
        result["by_claim_type"],
        json!({"date":1,"responsibility":1,"status":1})
    );
    assert!(!root.exists() && !result.to_string().contains("Standup"));
    args["write"] = json!(true);
    let written = run(&db, "semantic-contradictions", &args)?;
    assert_eq!(
        result["candidates"][2]["candidate_id"],
        written["candidates"][2]["candidate_id"]
    );
    let page = root.join("review/semantic-contradictions.md");
    let notes = fs::read_to_string(&page)? + "Keep this review\n";
    fs::write(&page, notes)?;
    args["include_raw_excerpts"] = json!(true);
    let updated = run(&db, "semantic-contradictions", &args)?;
    assert_eq!(
        updated["candidates"][2]["evidence"][0]["excerpt_kind"],
        "raw-source-redacted"
    );
    assert!(
        updated.to_string().contains("Standup") && !updated.to_string().contains("secret-value")
    );
    assert!(fs::read_to_string(page)?.ends_with("Keep this review\n"));
    assert_eq!(
        run(&db, "status", &args)?["semantic_contradictions"]["open"],
        3
    );
    assert_eq!(run(&db, "contradictions", &args)?["count"], 0);
    Ok(())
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
