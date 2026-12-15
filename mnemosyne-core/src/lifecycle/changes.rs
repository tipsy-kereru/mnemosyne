use super::*;

struct Change<'a> {
    action: &'a str,
    kind: &'a str,
    id: &'a str,
    scope: Option<&'a str>,
    withdrawn: Option<&'a str>,
}

pub(super) fn target(db: &Db<'_>, kind: &str, id: &str) -> WriteResult<Value> {
    let table = match kind {
        "source" => return source::source(db, id),
        "entity" => "entities",
        "relation" => "relations",
        _ => return Err(invalid("target_kind must be source, entity or relation")),
    };
    // Managed scope survives hiding or deletion of the current graph row.
    db.one(
        &format!(
            "SELECT m.scope_id, t.source_channel FROM lifecycle_managed m
             LEFT JOIN {table} t ON t.id=m.target_id WHERE m.kind=?1 AND m.target_id=?2
             UNION ALL SELECT scope_id, source_channel FROM {table} WHERE id=?2 LIMIT 1"
        ),
        (kind, id),
    )?
    .ok_or_else(|| invalid("unknown target"))
}

fn validate_change<'a>(db: &Db<'_>, change: &'a Value) -> WriteResult<Change<'a>> {
    if !change.is_object() {
        return Err(invalid("change must be an object"));
    }
    let action = text(change, "action")?;
    if !matches!(
        action,
        "correct" | "retract" | "archive" | "exclude" | "restore" | "revise-note"
    ) {
        return Err(invalid("unsupported user change"));
    }
    if change.get("record_id").is_some() && !matches!(action, "restore" | "retract") {
        return Err(invalid(
            "record_id is only valid for explicit restoration or retraction",
        ));
    }
    if change.get("supersedes").is_some() && action != "correct" {
        return Err(invalid("supersedes is only valid for a correction"));
    }
    let kind = text(change, "target_kind")?;
    let id = text(change, "target_id")?;
    let scope = change
        .get("scope_id")
        .ok_or_else(|| invalid("approval scope does not match target"))?;
    let row = target(db, kind, id)?;
    if scope != &row["scope_id"] {
        return Err(invalid("approval scope does not match target"));
    }
    let scope = scope.as_str();
    db.validate_scope(scope)?;
    if row["source_channel"]
        .as_str()
        .is_some_and(|c| db.isolated(c))
    {
        return Err(invalid(
            "isolated source channel cannot enter lifecycle graph",
        ));
    }

    if action == "revise-note" {
        if kind != "source" || row["kind"] != "user-note" {
            return Err(invalid("revise-note must target a user-authored source"));
        }
        let replacement = &change["replacement"];
        if !replacement.is_object() || replacement["source_id"] != id {
            return Err(invalid("revise-note must bind the exact replacement"));
        }
        if source::fence(db, replacement)?["applied_revision"].is_null() {
            return Err(invalid("revise-note requires an existing user note"));
        }
        text(replacement, "note_text")
            .map_err(|_| invalid("revise-note requires canonical note_text"))?;
    }
    if action == "correct" {
        if kind == "source" {
            return Err(invalid(
                "correct a claim; user-note edits use a new source version",
            ));
        }
        if RESERVED.contains(&text(change, "property")?) || change.get("value").is_none() {
            return Err(invalid(
                "correction must name a non-provenance property and value",
            ));
        }
        let effective = change["effective_scope"]
            .as_object()
            .ok_or_else(|| invalid("correction requires an explicit effective_scope"))?;
        if effective.len() != 1 || change["effective_scope"]["kind"] != "claim" {
            return Err(invalid("supported effective_scope is {'kind':'claim'}"));
        }
    }

    let withdrawn = match action {
        "restore" | "retract" => Some(text(change, "record_id")?),
        "correct" if !change["supersedes"].is_null() => Some(text(change, "supersedes")?),
        _ => None,
    };
    if let Some(record) = withdrawn {
        let prior = db
            .one(
                "SELECT action, change_json FROM lifecycle_changes
                 WHERE record_id=? AND active=1 AND target_kind=? AND target_id=? AND scope_id IS ?",
                (record, kind, id, scope),
            )?
            .filter(|r| match action {
                "restore" => matches!(r["action"].as_str(), Some("archive" | "exclude")),
                _ => r["action"] == "correct",
            })
            .ok_or_else(|| invalid("change does not match an active target record"))?;
        if action == "correct"
            && parse(text(&prior, "change_json")?)?["property"] != change["property"]
        {
            return Err(invalid("superseded correction must target the same claim"));
        }
    }
    Ok(Change {
        action,
        kind,
        id,
        scope,
        withdrawn,
    })
}

pub(super) fn approve(db: &Db<'_>, req: &Value) -> WriteResult<Value> {
    let aid = text(req, "approval_id")?;
    let actor = text(req, "actor")?;
    let change = &req["change"];
    validate_change(db, change)?;
    let generation = db.generation()?;
    if req["expected_generation"].as_i64() != Some(generation) {
        return Err(invalid("stale approval generation"));
    }
    let encoded = encode(change)?;
    if let Some(prior) = db.one(
        "SELECT actor, generation, change_json FROM lifecycle_approvals WHERE approval_id=?",
        (aid,),
    )? {
        if prior["actor"] != actor
            || prior["generation"] != generation
            || prior["change_json"] != encoded.as_str()
        {
            return Err(invalid("approval_id reused for a different approval"));
        }
        return Ok(json!({"status": "duplicate", "approval_id": aid}));
    }
    db.write_one(
        "INSERT INTO lifecycle_approvals VALUES (?,?,?,?,?,0)",
        (aid, actor, generation, encoded, now()),
    )?;
    Ok(json!({"status": "approved", "approval_id": aid}))
}

pub(super) fn execute(db: &Db<'_>, req: &Value) -> WriteResult<Value> {
    let aid = text(req, "approval_id")?;
    let approval = db
        .one(
            "SELECT actor, generation, consumed, change_json FROM lifecycle_approvals WHERE approval_id=?",
            (aid,),
        )?
        .ok_or_else(|| invalid("approval missing or actor differs"))?;
    let actor = text(req, "actor")?;
    if approval["actor"] != actor {
        return Err(invalid("approval missing or actor differs"));
    }
    if approval["consumed"] != 0 || approval["generation"] != db.generation()? {
        return Err(invalid("approval consumed or stale"));
    }
    let encoded = text(&approval, "change_json")?;
    let change = parse(encoded)?;
    let Change {
        action,
        kind,
        id,
        scope,
        withdrawn,
    } = validate_change(db, &change)?;
    if kind != "source" {
        db.enroll(kind, id, scope)?;
    }
    if action == "correct" {
        for prior in db.all(
            "SELECT record_id, change_json FROM lifecycle_changes
             WHERE action='correct' AND active=1 AND target_kind=? AND target_id=?",
            (kind, id),
        )? {
            if prior["record_id"].as_str() != withdrawn
                && parse(text(&prior, "change_json")?)?["property"] == change["property"]
            {
                return Err(invalid("explicitly supersede the active correction"));
            }
        }
    }
    if let Some(record) = withdrawn {
        db.write_one(
            "UPDATE lifecycle_changes SET active=0 WHERE record_id=? AND active=1",
            (record,),
        )?;
    }
    let projected = if action == "revise-note" {
        source::replace(
            db,
            Cow::Borrowed(&change["replacement"]),
            source::Replacement::ApprovedNote,
        )?["status"]
            != "duplicate"
    } else {
        db.bump(true)?;
        false
    };
    let record = format!("change-{}", uuid::Uuid::new_v4().simple());
    db.write_one(
        "INSERT INTO lifecycle_changes VALUES (?,?,?,?,?,?,?,?,?,?,?)",
        (
            record.as_str(),
            aid,
            actor,
            action,
            kind,
            id,
            scope,
            encoded,
            !matches!(action, "restore" | "retract"),
            db.generation()?,
            now(),
        ),
    )?;
    db.write_one(
        "UPDATE lifecycle_approvals SET consumed=1 WHERE approval_id=? AND consumed=0",
        (aid,),
    )?;
    if !projected {
        projection::project(db)?;
    }
    Ok(json!({"status": "applied", "record_id": record}))
}
