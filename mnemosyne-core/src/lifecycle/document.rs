//! Commit a file or an explicitly requested project snapshot as one complete source.
use super::*;
use crate::documents::{collect_files, snapshot};
use crate::graph_common::resolved_name;
#[cfg(feature = "host-sqlite")]
use pyo3::prelude::*;
use regex::Regex;
use std::{
    borrow::Cow,
    collections::HashMap,
    path::{Path, PathBuf},
    sync::LazyLock,
};

const LIMIT: u64 = 50 * 1024 * 1024;
const EXTRACTOR: &str = "local-text-v1";
const ONTOLOGY: &str = "document-v1";

// Same order and replacements as extraction.longdoc.security.redact, before splitting.
static SECRETS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    [
        (
            r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----",
            "[REDACTED:private-key]",
        ),
        (r"gh[ps]_[A-Za-z0-9]{36,}", "[REDACTED:github-token]"),
        (r"AKIA[0-9A-Z]{16}", "[REDACTED:aws-key]"),
        (r"whsec_[A-Za-z0-9]+", "[REDACTED:webhook]"),
        (
            r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
            "[REDACTED:jwt]",
        ),
        (r"xox[baprs]-[A-Za-z0-9-]+", "[REDACTED:slack]"),
        (
            r"(postgres(?:ql)?://)([^:]+):([^@]+)@",
            "${1}[REDACTED:user-pass]@",
        ),
        (
            r#"(?i)(?:api[_-]?key|bearer|token|authorization)["'\s:=]+[A-Za-z0-9_\-.]{20,}"#,
            "[REDACTED:api-key]",
        ),
        (
            r"(?m)^([A-Z_]*(?:SECRET|TOKEN|KEY|PASSWORD|API_KEY)[=:])(.+)$",
            "${1}[REDACTED:value]",
        ),
        (
            r"(?i)(session[_-]?id|csrf[_-]?token|connect\.sid|_session)=[A-Za-z0-9_\-.]{16,}",
            "[REDACTED:cookie]",
        ),
    ]
    .into_iter()
    .map(|(pattern, marker)| (Regex::new(pattern).unwrap(), marker))
    .collect()
});

pub(super) fn redact(mut text: Cow<'_, str>) -> Cow<'_, str> {
    for (pattern, marker) in SECRETS.iter() {
        if let Cow::Owned(replaced) = pattern.replace_all(&text, *marker) {
            text = Cow::Owned(replaced);
        }
    }
    text
}

fn whitespace(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

// Keep the long-document ATX contract, including an optional introduction and empty headings.
fn sections(text: &str, markdown: bool) -> impl Iterator<Item = (Cow<'_, str>, &str, usize)> {
    static HEADING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^(#{1,6})[\s\x1c-\x1f]+(.+?)[\s\x1c-\x1f]*$").unwrap());
    let mut matches = HEADING
        .captures_iter(if markdown { text } else { "" })
        .peekable();
    let first = match matches.peek() {
        None => Some((Cow::Borrowed("root"), text, 0)),
        Some(m) => {
            let intro = text[..m.get(0).unwrap().start()].trim_matches(whitespace);
            (!intro.is_empty()).then_some((Cow::Borrowed("Introduction"), intro, 0))
        }
    };
    let mut ordinal = usize::from(first.is_some());
    first.into_iter().chain(std::iter::from_fn(move || {
        let m = matches.next()?;
        let start = m.get(0).unwrap().end();
        let end = matches
            .peek()
            .map_or(text.len(), |next| next.get(0).unwrap().start());
        let title = m.get(2).unwrap().as_str().trim_matches(whitespace);
        let name = if title.is_empty() {
            Cow::Owned(format!("section-{ordinal}"))
        } else {
            Cow::Borrowed(title)
        };
        ordinal += 1;
        Some((name, text[start..end].trim_matches(whitespace), m[1].len()))
    }))
}

#[cfg(feature = "host-sqlite")]
#[pyfunction]
pub fn markdown_sections(text: &str) -> Vec<(String, &str, usize, usize, usize, usize)> {
    let mut end = 0;
    sections(text, true)
        .enumerate()
        .map(|(ordinal, (title, body, level))| {
            let start = end;
            if !body.is_empty() {
                let words = body.split(whitespace).filter(|s| !s.is_empty()).count();
                end += (words * 4 / 3).max(1);
            }
            (title.into_owned(), body, start, end, ordinal, level)
        })
        .collect()
}

fn check_header(text: &str, scope: Option<&str>, channel: &str) -> WriteResult<()> {
    let mut lines = text.lines();
    if lines.next().map(str::trim) == Some("---") {
        for line in lines.take_while(|s| s.trim() != "---") {
            if let Some((key, value)) = line.split_once(':') {
                let value = value.trim().trim_matches(['\'', '"']);
                match key.trim().trim_matches(['\'', '"']) {
                    "scope_id" if !matches!(value, "" | "null" | "~") && Some(value) != scope => {
                        return Err(invalid("document scope_id requires matching --scope-id"))
                    }
                    "source_channel" if !value.is_empty() && value != channel => {
                        return Err(invalid(
                            "document source_channel requires matching --source-channel",
                        ))
                    }
                    _ => (),
                }
            }
        }
    }
    Ok(())
}

fn evidence(
    sid: &str,
    path: &Path,
    text: &str,
    markdown: bool,
) -> WriteResult<(Vec<source::Claim>, Vec<source::Claim>)> {
    let mut entities = vec![source::Claim::entity(
        json!({"id":sid, "type":"document", "name":path.file_name().and_then(|s| s.to_str())}),
    )?];
    let mut edges = Vec::new();
    let mut occurrences = HashMap::new();
    for (ordinal, (title, mut body, level)) in sections(text, markdown).enumerate() {
        let key = sha256(&title);
        let occurrence = occurrences.entry(key.clone()).or_insert(0usize);
        let prefix = format!("{sid}:{key}:{occurrence}");
        *occurrence += 1;
        for part in 0usize.. {
            if edges.len() == 5000 {
                return Err(invalid("document exceeds 5000 section parts"));
            }
            let end = body.char_indices().nth(1200).map_or(body.len(), |(i, _)| i);
            let id = format!("{prefix}:{part}");
            entities.push(source::Claim::entity(
                json!({"id":id, "type":"section", "name":title,
                "properties":{"ordinal":ordinal,"level":level,"part":part},
                "locator":format!("section:{ordinal}:{part}"), "excerpt":&body[..end]}),
            )?);
            edges.push(source::Claim::relation(
                json!({"id":format!("contains:{id}"), "source_id":sid, "target_id":id,
                              "relation_type":"contains"}),
            )?);
            body = &body[end..];
            if body.is_empty() {
                break;
            }
        }
    }
    Ok((entities, edges))
}

impl Db<'_> {
    pub(super) fn document_scope(&self, scope: Option<&str>) -> WriteResult<()> {
        if let Some(id) = scope {
            if !self
                .conn
                .prepare_cached(
                    "SELECT 1 FROM scopes WHERE id=? AND source_channel IS NOT 'work-slack'",
                )?
                .exists((id,))?
            {
                return Err(invalid("missing or isolated document scope"));
            }
        }
        Ok(())
    }

    fn default_project_wal(&self) -> WriteResult<bool> {
        Ok(self
            .conn
            .query_row("PRAGMA wal_autocheckpoint", (), |r| r.get::<_, i64>(0))?
            == 1000
            && self
                .conn
                .query_row("PRAGMA main.page_size", (), |r| r.get::<_, i64>(0))?
                <= 4096
            && self.conn.query_row("PRAGMA main.journal_mode", (), |r| {
                Ok(r.get_ref(0)? == rusqlite::types::ValueRef::Text(b"wal"))
            })?)
    }

    pub(super) fn project_checkpoint(&self, sql: &str) -> WriteResult<Option<(i64, i64, i64)>> {
        use rusqlite::ErrorCode;
        match self
            .conn
            .query_row(sql, (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        {
            Ok(status) => Ok(Some(status)),
            // An open cursor or authorizer can prevent maintenance without blocking the edit.
            Err(e)
                if matches!(
                    e.sqlite_error_code(),
                    Some(
                        ErrorCode::DatabaseLocked
                            | ErrorCode::DatabaseBusy
                            | ErrorCode::AuthorizationForStatementDenied
                    )
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }

    pub(super) fn pending_checkpoint(&self, threshold: i64) -> WriteResult<Option<i64>> {
        // Older SQLite treats an unknown checkpoint mode as PASSIVE, not a probe.
        if rusqlite::version_number() < 3_051_000
            || !self.conn.is_autocommit()
            || !self.default_project_wal()?
        {
            return Ok(None);
        }
        let Some((0, frames, 0)) = self.project_checkpoint("PRAGMA main.wal_checkpoint(NOOP)")?
        else {
            return Ok(None);
        };
        if frames < threshold {
            return Ok(None);
        }
        let sync: i64 = self
            .conn
            .query_row("PRAGMA synchronous", (), |r| r.get(0))?;
        Ok((sync > 0).then_some(frames))
    }

    pub(super) fn commit_index(
        &self,
        req: Value,
        groups: [Vec<source::Claim>; 2],
        burst: bool,
        validate: impl FnOnce() -> WriteResult<()>,
    ) -> WriteResult<()> {
        // Stream the same sorted request as before, without expanding the two arrays.
        #[derive(serde::Serialize)]
        #[serde(untagged)]
        enum Field<'a> {
            Header(&'a Value),
            Claims(&'a [source::Claim]),
        }
        let request_hash = {
            let mut fields: std::collections::BTreeMap<_, _> = req
                .as_object()
                .unwrap()
                .iter()
                .map(|(key, value)| (key.as_str(), Field::Header(value)))
                .collect();
            fields.insert("entities", Field::Claims(&groups[0]));
            fields.insert("relations", Field::Claims(&groups[1]));
            digest(&fields)?
        };
        // A projection writes evidence, graph, history and indexes together. Overwriting
        // a spilled frame makes SQLite re-checksum the rest of the WAL, and a moved block
        // of declarations otherwise spills to temporary statement journals.
        let claims = groups[0].len() + groups[1].len();
        let cache_kib = (claims * 3).min(128 * 1024) as i64;
        let bulk = cache_kib > 2000
            && self
                .conn
                .query_row("PRAGMA main.cache_size", (), |r| r.get::<_, i64>(0))?
                == -2000;
        // Coalesce repeated writes to hot pages without changing sync or a custom WAL hook.
        let batch_wal = req["complete"] == false && self.default_project_wal()?;
        if bulk {
            self.conn.pragma_update(None, "cache_size", -cache_kib)?;
        }
        if batch_wal {
            // Keep the same 256-frame safety margin when the watcher defers to idle.
            self.batch(if burst {
                "PRAGMA wal_autocheckpoint=4352"
            } else {
                "PRAGMA wal_autocheckpoint=4096"
            })?;
        }
        let result = self.transaction(true, || {
            self.document_scope(req["scope_id"].as_str())?;
            validate()?;
            self.apply(&req, || request_hash, source::Replacement::Local(groups))?;
            Ok(())
        });
        if bulk {
            self.conn.pragma_update(None, "cache_size", -2000)?;
        }
        if batch_wal {
            self.batch("PRAGMA wal_autocheckpoint=1000")?;
        }
        result
    }

    pub(super) fn index_documents(
        &self,
        path: &Path,
        scope: Option<&str>,
        channel: &str,
        excluded: &[PathBuf],
        dry_run: bool,
        code: bool,
        project_graph: bool,
        scan: &project_index::ScanOptions,
        resident: Option<&mut project_index::Resident>,
    ) -> WriteResult<Value> {
        self.require_intact()?;
        if channel.trim().is_empty() || self.isolated(channel.trim()) {
            return Err(invalid("invalid or isolated document channel"));
        }
        self.document_scope(scope)?;
        if project_graph {
            if !code {
                return Err(invalid("--project-graph requires --code"));
            }
            return self.index_project(path, scope, channel, excluded, dry_run, scan, resident);
        }
        if scan.full_scan || scan.git_changes || !scan.changed.is_empty() {
            return Err(invalid("file change options require --project-graph"));
        }
        let (files, limit, extractor, ontology, kind) = if code {
            self.check_index_mode(scope, "local-code-project")?;
            (
                collect_files(
                    path,
                    &crate::code::EXTENSIONS.map(String::from),
                    excluded,
                    true,
                )?,
                crate::code::MAX_BYTES,
                "tree-sitter-v1",
                "code-v1",
                "local-code",
            )
        } else {
            (
                collect_files(
                    path,
                    &[".md".into(), ".markdown".into(), ".txt".into()],
                    excluded,
                    false,
                )?,
                LIMIT,
                EXTRACTOR,
                ONTOLOGY,
                "local-document",
            )
        };
        let (mut new_files, mut changed, mut unchanged, mut skipped) = (0, 0, 0, 0);
        let mut skipped_files = Vec::new();
        let (mut nodes, mut edges) = (0, 0);
        for file in &files {
            let canonical = file.canonicalize()?;
            let location = resolved_name(&canonical).map_err(invalid)?;
            let sid = format!("local-file:{}", sha256(&location));
            let prior = self.one("SELECT kind,scope_id,source_channel,state,revision,applied_revision,
                content_hash,extractor_version,ontology_version FROM lifecycle_sources WHERE source_id=?", (&sid,))?;
            let (hash, bytes) = snapshot(file, Some(limit))?;
            let revision = if let Some(row) = prior {
                if row["kind"] != kind
                    || row["scope_id"].as_str() != scope
                    || row["source_channel"] != channel
                {
                    return Err(invalid("source identity scope/kind/channel cannot change"));
                }
                if row["state"] != "applied" || row["revision"] != row["applied_revision"] {
                    return Err(invalid("document source is not applied"));
                }
                if row["content_hash"] == hash
                    && row["extractor_version"] == extractor
                    && row["ontology_version"] == ontology
                {
                    unchanged += 1;
                    continue;
                }
                row["revision"]
                    .as_i64()
                    .and_then(|r| r.checked_add(1))
                    .ok_or_else(|| invalid("invalid document revision"))?
            } else {
                1
            };
            let text = source_text(&bytes, &location);
            let (entities, relations) = if code {
                match text.and_then(|text| code_index::evidence(&sid, file, text)) {
                    Ok(claims) => claims,
                    // The previous revision, if any, stays indexed.
                    Err(WriteError::Invalid(error)) => {
                        skipped += 1;
                        skipped_files.push(json!({"path":location,"error":error}));
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            } else {
                let text = text?;
                if text.contains("<!-- MNEMOSYNE:GENERATED:START -->") {
                    skipped += 1;
                    continue;
                }
                let text = if text.contains('\r') {
                    Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
                } else {
                    Cow::Borrowed(text)
                };
                let markdown = !file.extension().unwrap().eq_ignore_ascii_case("txt");
                if markdown {
                    check_header(&text, scope, channel)?;
                }
                evidence(&sid, file, &redact(text), markdown)?
            };
            drop(bytes);
            nodes += entities.len();
            edges += relations.len();
            if revision == 1 {
                new_files += 1;
            } else {
                changed += 1;
            }
            if dry_run {
                continue;
            }
            let req = json!({"action":"replace", "job_id":format!("{sid}:{revision}"), "source_id":sid,
                "revision":revision,"source_version":hash,"content_hash":hash,"extractor_version":extractor,
                "ontology_version":ontology, "location":location, "kind":kind, "scope_id":scope,
                "source_channel":channel,"checkpoint":{"content_hash":hash},"complete":true});
            self.commit_index(req, [entities, relations], false, || {
                if code {
                    self.check_index_mode(scope, "local-code-project")?;
                }
                if snapshot(file, Some(limit))?.0 != hash || file.canonicalize()? != canonical {
                    return Err(invalid("document changed while indexing"));
                }
                Ok(())
            })?;
        }
        let mut stats = json!({"total":files.len(),"new_files":new_files,"changed":changed,
            "unchanged":unchanged,"skipped":skipped,"entities":nodes,"relations":edges});
        if code {
            stats["skipped_files"] = skipped_files.into();
        }
        Ok(stats)
    }
}

pub(super) fn source_text<'a>(bytes: &'a [u8], location: &str) -> WriteResult<&'a str> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| invalid(format!("expected UTF-8 text: {location}")))?;
    if text.contains('\0') {
        return Err(invalid(format!("binary document: {location}")));
    }
    Ok(text.strip_prefix('\u{feff}').unwrap_or(text))
}

#[cfg(feature = "host-sqlite")]
#[pyfunction(signature = (conn, path, scope_id, channel, excluded, dry_run, code=false, project_graph=false, changed_paths=None, git_changes=false, full_scan=false))]
pub fn index_documents(
    conn: &PyAny,
    path: PathBuf,
    scope_id: Option<String>,
    channel: String,
    excluded: Vec<PathBuf>,
    dry_run: bool,
    code: bool,
    project_graph: bool,
    changed_paths: Option<Vec<PathBuf>>,
    git_changes: bool,
    full_scan: bool,
) -> PyResult<String> {
    match driver::run(conn, move |db| {
        let stats = db.index_documents(
            &path,
            scope_id.as_deref(),
            &channel,
            &excluded,
            dry_run,
            code,
            project_graph,
            &project_index::ScanOptions {
                changed: changed_paths.unwrap_or_default(),
                git_changes,
                full_scan,
            },
            None,
        )?;
        Ok(driver::Response::Applied(encode(&stats)?))
    })? {
        driver::Response::Applied(result) => Ok(result),
        _ => Err(invalid("unexpected SQLite driver response").into()),
    }
}
