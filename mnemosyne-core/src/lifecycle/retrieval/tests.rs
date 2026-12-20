use super::*;

fn graph() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(include_str!("../graph.sql"))?;
    conn.execute_batch(r#"
        INSERT INTO scopes(id,name,scope_type,source_channel,created_at) VALUES
          ('p','local','project','cli',''),('q','other','project','cli',''),('w','work','project','work-slack','');
        INSERT INTO entities(id,type,name,properties,scope_id,source_channel,created_at,updated_at) VALUES
          ('a','function','Alpha','{"source_file":"lib.rs","note":"needle"}','p','cli','',''),
          ('b','function','authenticate',NULL,'p','cli','',''),
          ('c','function','Gamma',NULL,'p','cli','',''),
          ('x','function','Gamma',NULL,'q','cli','',''),
          ('s','function','Gamma',NULL,'p','work-slack','',''),
          ('w','function','Gamma',NULL,'w','cli','',''),
          ('t','function','Gamma','{"tombstoned_at":null}','p','cli','',''),
          ('h','function','Gamma',NULL,'p','api','','');
        INSERT INTO relations(id,source_id,target_id,relation_type,scope_id,properties,created_at,source_channel) VALUES
          ('ab','a','b','calls','p',NULL,'','cli'),('bc','b','c','calls','p',NULL,'','cli'),
          ('ac','a','c','calls','p','{"tombstoned_at":"x"}','','cli'),('ax','a','x','calls','p',NULL,'','cli'),
          ('as','a','s','calls','p',NULL,'','cli'),('at','a','t','calls','p',NULL,'','cli'),
          ('ah','a','h','calls','p',NULL,'','cli'),('hidden','a','c','calls','p',NULL,'','work-slack');
    "#)?;
    Ok(conn)
}

#[test]
fn offline_intents_and_followups() {
    assert_eq!(route("hello world", None).intent, "search");
    assert_eq!(route("parse_config", None).intent, "entity_lookup");
    assert_eq!(
        route("show me the path between Alpha and Gamma", None).entities,
        ["Alpha", "Gamma"]
    );
    assert_eq!(
        route("what function does the parser use", None).relations,
        ["uses"]
    );
    assert_eq!(
        route("what calls it?", Some("Explain `authenticate`")).entities,
        ["authenticate"]
    );
    assert_eq!(
        route("그럼 더 자세히 알려줘", Some("Alpha에 대해 설명해줘")).entities,
        ["Alpha"]
    );
    assert_eq!(route("what is Gamma?", Some("Alpha")).entities, ["Gamma"]);
    assert_eq!(
        route("문서에서 인증을 찾아줘", None).intent,
        "longdoc_retrieve"
    );
}

#[test]
fn scoped_edges_and_paths_hide_shortcuts() -> Result<()> {
    let conn = graph()?;
    let db = Db::new(&conn);
    let args = json!({"project":"local","source_channel":"cli"});
    for question in [
        "what calls authenticate?",
        "authenticate를 호출하는 함수는?",
        "What does Alpha call?",
    ] {
        let out = retrieve(&db, question, &args, None)?;
        assert_eq!(out["relations"].as_array().unwrap().len(), 1);
        assert_eq!(out["relations"][0]["id"], "ab");
        assert_eq!(out["entities"][1]["name"], "authenticate");
        assert_eq!(out["citations"][0]["source_file"], "lib.rs");
        assert_eq!(out["citations"][2], json!({"type":"relation","id":"ab"}));
    }
    for question in [
        "path from Alpha to Gamma",
        "Alpha와 Gamma 사이의 경로를 알려줘",
    ] {
        let out = retrieve(&db, question, &args, None)?;
        assert_eq!(out["plan"]["intent"], "path_query");
        assert_eq!(out["entities"][1]["id"], "b");
        assert_eq!(out["relations"][1]["id"], "bc");
    }
    assert_eq!(
        retrieve(&db, "Gamma", &json!({}), None)?["entities"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        retrieve(&db, "Gamma @project:other", &args, None)?["entities"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        retrieve(
            &db,
            "Gamma",
            &json!({"scope_id":"q","project":"local"}),
            None
        )?["citations"],
        json!([])
    );
    Ok(())
}

#[test]
fn active_tree_and_literal_fallback_never_override_scope() -> Result<()> {
    let conn = graph()?;
    let db = Db::new(&conn);
    longdoc::store(&db, "hash", "needle obsolete")?;
    longdoc::store(&db, "hash", "needle current")?;
    let q = "find the section about needle";
    let out = retrieve(&db, q, &json!({}), None)?;
    assert_eq!(out["excerpts"].as_array().unwrap().len(), 1);
    assert_eq!(out["citations"][0]["id"], out["excerpts"][0]["node_id"]);
    assert!(retrieve(&db, q, &json!({"scope_id":true}), None).is_err());
    assert!(out["excerpts"][0]["score"].as_f64().unwrap() < 0.5);
    conn.execute_batch("DROP TABLE tree_node_fts; UPDATE tree_nodes SET summary=NULL;")?;
    let fallback = retrieve(&db, q, &json!({}), None)?;
    assert_eq!(fallback["excerpts"][0]["score"], 0.5);
    assert!(fallback["excerpts"][0]["raw_excerpt"]
        .as_str()
        .unwrap()
        .contains("current"));
    for args in [
        json!({"source_channel":"cli"}),
        json!({"scope_id":"p"}),
        json!({"project":"local"}),
    ] {
        let result = retrieve(&db, q, &args, None)?;
        assert_eq!(result["excerpts"], json!([]));
        assert_eq!(result["entities"][0]["id"], "a");
    }
    conn.execute_batch(include_str!("../fts.sql"))?;
    conn.execute_batch("INSERT INTO entity_fts(entity_fts) VALUES('rebuild')")?;
    assert_eq!(
        retrieve(&db, "needle", &json!({}), None)?["entities"][0]["id"],
        "a"
    );
    assert_eq!(
        retrieve(&db, "needle", &json!({"scope_id":"q"}), None)?["citations"],
        json!([])
    );
    Ok(())
}
