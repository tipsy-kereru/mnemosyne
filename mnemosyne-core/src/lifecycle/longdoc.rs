//! Keep the tree, its FTS mirror and the extraction cache in the same graph transaction.
use super::*;
use uuid::Uuid;

fn threshold(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(default)
}

pub(super) fn is_long(body: &str) -> bool {
    let words = body.split_whitespace().count();
    words * 4 / 3 > threshold("MNEMOSYNE_LONGDOC_THRESHOLD", 10_000)
        || words / 500 > threshold("MNEMOSYNE_LONGDOC_PAGE_THRESHOLD", 20)
}

struct Section<'a> {
    title: String,
    body: &'a str,
    start: usize,
    end: usize,
}

fn insert(
    db: &Db,
    tree: &str,
    parent: Option<&str>,
    path: &str,
    depth: usize,
    ordinal: usize,
    sections: &[Section],
) -> WriteResult<String> {
    let id = Uuid::new_v4().to_string();
    let first = &sections[0];
    let last = sections.last().unwrap();
    let leaf = sections.len() == 1 || depth == 4;
    let excerpt: String = if leaf {
        sections
            .iter()
            .flat_map(|s| s.body.chars().chain(std::iter::once('\n')))
            .take(2000)
            .collect()
    } else {
        String::new()
    };
    let summary: String = first
        .title
        .chars()
        .chain(std::iter::once(' '))
        .chain(excerpt.chars())
        .take(400)
        .collect();
    db.write_one("INSERT INTO tree_nodes(node_id,tree_id,parent_id,path,depth,token_start,token_end,summary,entity_refs,ordinal,raw_excerpt) VALUES (?,?,?,?,?,?,?,?,'[]',?,?)",
        (&id,tree,parent,path,depth,first.start,last.end,&summary,ordinal,excerpt))?;
    db.write_one(
        "INSERT INTO tree_node_fts(node_id,tree_id,summary) VALUES (?,?,?)",
        (&id, tree, summary),
    )?;
    if !leaf {
        let size = sections.len().div_ceil(8);
        for (i, group) in sections.chunks(size).enumerate() {
            let title: String = group[0].title.chars().take(80).collect();
            insert(
                db,
                tree,
                Some(&id),
                &format!("{path}/{i}-{title}"),
                depth + 1,
                i,
                group,
            )?;
        }
    }
    Ok(id)
}

pub(super) fn store(db: &Db, hash: &str, body: &str) -> WriteResult<()> {
    let mut sections = Vec::new();
    for (title, content, start, end, _, _) in markdown_sections(body) {
        // Long heading-free notes need searchable leaves beyond the first excerpt too.
        let mut from = 0;
        let mut token = start;
        for boundary in content
            .char_indices()
            .skip(1800)
            .step_by(1800)
            .map(|(i, _)| i)
            .chain(std::iter::once(content.len()))
        {
            let part = &content[from..boundary];
            let next = if boundary == content.len() {
                end
            } else {
                (token + part.split_whitespace().count() * 4 / 3).min(end)
            };
            sections.push(Section {
                title: title.chars().take(160).collect(),
                body: part,
                start: token,
                end: next,
            });
            if sections.len() > 4096 {
                return Err(invalid("long document exceeds tree capacity"));
            }
            token = next;
            from = boundary;
        }
    }
    if sections.is_empty() {
        return Ok(());
    }
    db.batch(include_str!("longdoc.sql"))?;
    let tree = Uuid::new_v4().to_string();
    db.exec("UPDATE document_trees SET status='superseded', superseded_by=? WHERE source_hash=? AND status='active'", (&tree,hash))?;
    db.write_one(
        "INSERT INTO document_trees(tree_id,source_hash,created_at) VALUES (?,?,?)",
        (&tree, hash, now()),
    )?;
    let root = insert(db, &tree, None, "root", 0, 0, &sections)?;
    db.write_one(
        "UPDATE document_trees SET root_node_id=? WHERE tree_id=?",
        (root, tree),
    )
}
