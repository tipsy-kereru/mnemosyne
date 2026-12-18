//! The project owns both ends of every resolved edge. A failed scan cannot retire a provider.
use super::*;
use crate::{
    code::{self, resolve::ReverseIndex, SyntaxCache},
    documents::{self, discover, snapshot},
    graph_common::resolved_name,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::{sync_channel, SyncSender},
    },
};

mod checkpoint;
mod manifest;
use manifest::ManifestTree;

const INLINE_EXTRACTOR: &str = "tree-sitter-project-v1";
const FILE_EXTRACTOR: &str = "tree-sitter-project-v2";
const FLAT_EXTRACTOR: &str = "tree-sitter-project-v3";
const EXTRACTOR: &str = "tree-sitter-project-v4";
const ONTOLOGY: &str = "code-project-v1";
const KIND: &str = "local-code-project";

type Edges = BTreeSet<(String, String)>;
// Path to (content hash if it was read, error) for files that could not be indexed.
type Skips = BTreeMap<String, (Option<String>, String)>;
// Parse failures recorded by an earlier scan, keyed by path, with content hash and error.
type Known = BTreeMap<String, (String, String)>;
type Stamps = BTreeMap<String, Option<String>>;
// Bump mnemosyne-core's version whenever a parser change can accept files that failed
// before: a different id retries every recorded failure once.
const PARSER_ID: &str = concat!("tree-sitter-project-v4/", env!("CARGO_PKG_VERSION"));

// The SQLite owner can start the reader once it knows the stored parse size.
type Prepare<'a> = dyn FnMut(Option<&mut dyn FnMut()>) + 'a;

#[cfg_attr(feature = "cli", derive(clap::Args))]
pub(crate) struct ScanOptions {
    /// Always hash this root-relative file. Repeat for a watcher change list.
    #[cfg_attr(
        feature = "cli",
        arg(long, requires = "project_graph", value_name = "REL_PATH")
    )]
    pub changed: Vec<PathBuf>,
    /// Also hash staged, unstaged and untracked paths reported by Git.
    #[cfg_attr(feature = "cli", arg(long, requires = "project_graph"))]
    pub git_changes: bool,
    /// Read and hash all project files, even when their change stamps match.
    #[cfg_attr(feature = "cli", arg(long, requires = "project_graph"))]
    pub full_scan: bool,
}

#[derive(Default, PartialEq, Serialize, Deserialize)]
struct Manifest {
    hashes: BTreeMap<String, String>,
    go_module: Option<String>,
}

// Only legacy checkpoints embed this entire structure.
#[derive(Default, Deserialize)]
struct Checkpoint {
    manifest: Manifest,
    #[serde(default)]
    files: code_index::Files,
    edges: Edges,
    cross_file_calls: usize,
    #[serde(skip)]
    edge_hash: Option<Sha256>,
    #[serde(skip)]
    tree: Option<ManifestTree>,
}

struct FileEdit {
    path: String,
    write_facts: bool,
}

// Owned by one subscription and connection. Only the sparse working set enters the linker.
#[derive(Default)]
pub(super) struct Resident {
    pub(super) version: i64,
    pub(super) committed: bool,
    pub(super) deferred: bool,
    pub(super) wal: watch::Backfill,
    source_id: String,
    checkpoint: Checkpoint,
    reverse: ReverseIndex,
    hot: code_index::Files,
    syntax: SyntaxCache,
    pub(super) seed: Option<Seed>,
    linked: Option<(String, Slice)>,
}

// Keep the ordinary candidate if the larger one is too dense or cannot fit compressed.
type SeedCandidates = [Option<(PathBuf, Vec<u8>)>; 2];

pub(super) struct Seed {
    pub(super) path: PathBuf,
    // Started while the watcher is idle after startup, so the first save rarely waits.
    warm: std::thread::JoinHandle<Option<SyntaxCache>>,
}

impl Resident {
    pub(super) fn warm_syntax(&mut self, seed: Seed) -> WriteResult<()> {
        // The notification is just a hint: the tree covers only bytes verified at startup.
        // The live path must still pass discovery, hashing and precommit validation.
        let warm = seed
            .warm
            .join()
            .map_err(|_| invalid("syntax warmup panicked"))?;
        if let Some(cache) = warm {
            self.syntax = cache;
        }
        Ok(())
    }
}

const MAX_HOT_FILES: usize = 256;
pub(super) const IDLE_CHECKPOINT: i64 = 3840;
pub(super) const BURST_CHECKPOINT: i64 = 4096;
// Leave room for a slower rollover without repeatedly copying hot pages to the database.
pub(super) const SHORT_CHECKPOINT: i64 = 3328;

struct Scan {
    // A direct scan returns only notified names, not a copy of the full manifest.
    manifest: Manifest,
    stamps: Stamps,
    hashed: usize,
    direct: bool,
    // Files that cannot be indexed keep their previous facts or stay out of the graph.
    skipped: Skips,
}

// Some(files) is a complete inventory of the notified names only. Never descend through
// a link or use a missing directory as proof that all of its children were deleted.
fn event_files(
    root: &Path,
    excluded: &[PathBuf],
    names: &BTreeSet<String>,
    previous: &Manifest,
) -> WriteResult<Option<(Vec<PathBuf>, bool)>> {
    let skip = documents::filters(root, excluded)?
        .ok_or_else(|| invalid("cannot index a filtered or linked project root"))?;
    let canonical = root.canonicalize()?;
    let mut files = Vec::with_capacity(names.len());
    let mut large = false;
    'file: for name in names {
        let relative = Path::new(name);
        let ext = relative
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if !code::EXTENSIONS
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(&e[1..]))
        {
            return Ok(None);
        }
        if !previous.hashes.contains_key(name) {
            // A file can replace a directory of the same name. Also rediscover go.mod
            // when the first Go file appears or the last one disappears.
            let prefix = format!("{name}/");
            if ext.eq_ignore_ascii_case("go")
                || previous
                    .hashes
                    .range(prefix.clone()..)
                    .next()
                    .is_some_and(|(p, _)| p.starts_with(&prefix))
            {
                return Ok(None);
            }
        }
        let mut path = root.to_owned();
        let mut parts = relative.components().peekable();
        while let Some(part) = parts.next() {
            let std::path::Component::Normal(part) = part else {
                return Ok(None);
            };
            path.push(part);
            if documents::skip_name(part, true) || skip.contains(&path) {
                continue 'file;
            }
            let meta = match path.symlink_metadata() {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if parts.peek().is_some() || ext.eq_ignore_ascii_case("go") {
                        return Ok(None);
                    }
                    continue 'file;
                }
                Err(e) => return Err(e.into()),
            };
            let expected_type = if parts.peek().is_some() {
                meta.is_dir()
            } else {
                // For smaller edits, starting a reader can cost more than decoding the old parse.
                large = names.len() == 1 && (192 * 1024..=code::MAX_BYTES).contains(&meta.len());
                meta.is_file()
            };
            if documents::is_link(&meta) || !expected_type {
                return Ok(None);
            }
        }
        // A case-only rename can leave the old spelling readable.
        if path.canonicalize()? != canonical.join(relative) {
            return Ok(None);
        }
        files.push(path);
    }
    Ok(Some((files, large)))
}

struct ScannedFile {
    name: String,
    stamp: Option<String>,
    // None only for a skipped file that has no previous revision.
    hash: Option<String>,
    hashed: bool,
    facts: Option<(code::Parsed, code::Bindings)>,
    skipped: Option<(Option<String>, String)>,
}

fn scan(
    root: &Path,
    excluded: &[PathBuf],
    previous: &Manifest,
    stamps: &Stamps,
    forced: &BTreeSet<String>,
    full: bool,
    events: bool,
    mut updates: Option<&mut code_index::Files>,
    syntax: Option<&SyntaxCache>,
    checkpoint: Option<&Db<'_>>,
    seed: Option<&std::sync::Mutex<SeedCandidates>>,
    prepare: Option<&mut Prepare<'_>>,
    known: &Known,
) -> WriteResult<Scan> {
    let subset = if events && !full {
        event_files(root, excluded, forced, previous)?
    } else {
        None
    };
    let direct = subset.is_some();
    let (mut files, large) = if let Some(subset) = subset {
        subset
    } else {
        let mut extensions = Vec::from(code::EXTENSIONS.map(String::from));
        extensions.push(".mod".into());
        let files = discover(root, &extensions, excluded, true)?
            .ok_or_else(|| invalid("cannot index a filtered or linked project root"))?;
        (files, false)
    };
    let mut prepare = prepare.filter(|_| large);
    let mut manifest = Manifest::default();
    let mut current = Stamps::new();
    let mut hashed = 0;
    let mut go_mod = None;
    let mut has_go = false;
    files.retain(|file| {
        let ext = file.extension().unwrap().to_str().unwrap();
        if ext.eq_ignore_ascii_case("mod") {
            if file.strip_prefix(root).ok() == Some(Path::new("go.mod")) {
                go_mod = Some(file.clone());
            }
            return false;
        }
        has_go |= ext.eq_ignore_ascii_case("go");
        true
    });
    let parse = updates.is_some();
    let initial = previous.hashes.is_empty();
    let syntax = syntax.filter(|_| initial || (!full && (!events || direct)));
    let read = |file: &PathBuf,
                changed: Option<&SyncSender<()>>,
                prepare: Option<&mut Prepare<'_>>|
     -> WriteResult<ScannedFile> {
        let relative = file
            .strip_prefix(root)
            .map_err(|_| invalid("file outside project"))?;
        let name = relative
            .to_str()
            .ok_or_else(|| invalid("project path is not UTF-8"))?;
        #[cfg(windows)]
        let name = name.replace('\\', "/");
        #[cfg(not(windows))]
        let name = name.to_owned();
        let stamp = file_changes::stamp(file)?;
        let previous_hash = previous.hashes.get(&name);
        // Keep the previous revision, but without a stamp so the next scan retries it.
        let skip = |name: String, hash: Option<String>, error: String| ScannedFile {
            name,
            stamp: None,
            hash: previous_hash.cloned(),
            hashed: true,
            facts: None,
            skipped: Some((hash, error)),
        };
        let cached = previous_hash.filter(|_| {
            !events
                && !full
                && stamp.is_some()
                && stamps.get(&name) == Some(&stamp)
                && !forced.contains(&name)
        });
        let (hash, facts) = if let Some(hash) = cached {
            (hash.clone(), None)
        } else {
            let input = || snapshot(file, Some(code::MAX_BYTES));
            let read = if let Some(prepare) = prepare {
                // Keep the thread-local parser warm. Only the bounded snapshot crosses threads.
                std::thread::scope(|scope| -> WriteResult<_> {
                    let mut worker = None;
                    prepare(Some(&mut || {
                        worker = std::thread::Builder::new().spawn_scoped(scope, input).ok();
                    }));
                    let Some(worker) = worker else {
                        return Ok(input()?);
                    };
                    Ok(worker
                        .join()
                        .map_err(|_| invalid("project reader panicked"))??)
                })
            } else {
                input().map_err(Into::into)
            };
            let (hash, bytes) = match read {
                // Only an oversized file; any other read error may be transient.
                Err(WriteError::Io(e)) if e.kind() == std::io::ErrorKind::InvalidData => {
                    let error = format!("file exceeds {} bytes", code::MAX_BYTES);
                    return Ok(skip(name, None, error));
                }
                read => read?,
            };
            if stamp.is_some() && stamp != file_changes::stamp(file)? {
                return Err(invalid(format!("file changed while reading: {name}")));
            }
            let facts = if parse && previous_hash != Some(&hash) {
                // The same bytes already failed under this parser. A full scan retries them.
                if let Some((_, error)) = known.get(&name).filter(|(h, _)| *h == hash && !full) {
                    return Ok(skip(name, Some(hash), error.clone()));
                }
                if let Some(tx) = changed {
                    // One signal is enough; parsing must not wait for the checkpoint.
                    let _ = tx.try_send(());
                }
                match parse_file(&name, file, bytes, syntax, initial) {
                    Ok(facts) => Some(facts),
                    Err(WriteError::Invalid(error)) => {
                        let error = error.strip_prefix(&format!("{name}: ")).unwrap_or(&error);
                        return Ok(skip(name.clone(), Some(hash), error.to_owned()));
                    }
                    Err(e) => return Err(e),
                }
            } else {
                // Keep only a verified snapshot, not a speculative parse of an idle file.
                if let Some(slot) =
                    seed.filter(|_| (32 * 1024..=1024 * 1024).contains(&bytes.len()))
                {
                    let mut candidates = slot.lock().unwrap();
                    let best = &mut candidates[usize::from(code::seed_size(bytes.len()))];
                    if best.as_ref().is_none_or(|(path, old)| {
                        bytes.len() > old.len()
                            || (bytes.len() == old.len() && relative < path.as_path())
                    }) {
                        *best = Some((relative.to_owned(), bytes));
                    }
                }
                None
            };
            (hash, facts)
        };
        Ok(ScannedFile {
            name,
            stamp,
            hash: Some(hash),
            hashed: cached.is_none(),
            facts,
            skipped: None,
        })
    };
    let mut skipped = BTreeMap::new();
    let mut record = |file: ScannedFile| {
        if let (Some(files), Some(facts)) = (&mut updates, file.facts) {
            files.insert(file.name.clone(), facts);
        }
        hashed += usize::from(file.hashed);
        if let Some(entry) = file.skipped {
            skipped.insert(file.name.clone(), entry);
        }
        if let Some(hash) = file.hash {
            current.insert(file.name.clone(), file.stamp);
            manifest.hashes.insert(file.name, hash);
        }
    };
    // Cold scans parse every file, but each extra lane can hold another full tree.
    let grain = if direct {
        1
    } else if parse && initial {
        6
    } else if parse {
        8
    } else {
        32
    };
    let lanes = (files.len() / grain).clamp(1, 8);
    if lanes > 1 || checkpoint.is_some() {
        // Claim paths in discovery order so a slow parse doesn't hold up a whole stripe.
        let next = AtomicUsize::new(0);
        let paths = || {
            std::iter::from_fn(|| {
                let i = next.fetch_add(1, Ordering::Relaxed);
                files.get(i).map(|file| (i, file))
            })
        };
        std::thread::scope(|scope| -> WriteResult<()> {
            let pending = checkpoint.map(|db| (db, sync_channel(1)));
            let first_worker = usize::from(pending.is_none());
            let mut workers = Vec::with_capacity(lanes - first_worker);
            for _ in first_worker..lanes {
                let paths = paths();
                let changed = pending.as_ref().map(|(_, (tx, _))| tx.clone());
                workers.push(std::thread::Builder::new().spawn_scoped(scope, move || {
                    paths
                        .map(|(i, file)| read(file, changed.as_ref(), None).map_err(|e| (i, e)))
                        .collect::<Result<Vec<_>, _>>()
                })?);
            }
            let mut first = None;
            if let Some((db, (tx, rx))) = pending {
                if let Some(prepare) = prepare {
                    // The checkpoint lane is already reading this file.
                    prepare(None);
                }
                // Backfill only already committed frames, on the owner thread, before BEGIN.
                drop(tx);
                if rx.recv().is_ok() {
                    db.project_checkpoint("PRAGMA main.wal_checkpoint(PASSIVE)")?;
                }
            } else {
                // Reuse the caller's thread-local parser and stream its lane into the maps.
                for (i, file) in paths() {
                    match read(file, None, None) {
                        Ok(file) => record(file),
                        Err(e) => {
                            first = Some((i, e));
                            break;
                        }
                    }
                }
            }
            // Report the first failure in discovery order, not worker order.
            for worker in workers {
                match worker
                    .join()
                    .map_err(|_| invalid("project scan worker panicked"))?
                {
                    Ok(batch) => batch.into_iter().for_each(&mut record),
                    Err((i, e)) if first.as_ref().is_none_or(|(j, _)| i < *j) => {
                        first = Some((i, e))
                    }
                    Err(_) => {}
                }
            }
            first.map_or(Ok(()), |(_, e)| Err(e))
        })?;
    } else {
        for file in &files {
            record(read(file, None, prepare.take())?);
        }
    }
    if let Some(file) = go_mod.filter(|_| has_go) {
        let bytes = crate::documents::read_bytes(&file, Some(code::MAX_BYTES))?;
        let text = document::source_text(&bytes, "go.mod")?;
        for line in text.lines() {
            let mut words = line.split_whitespace();
            if words.next() == Some("module") {
                manifest.go_module = words
                    .next()
                    .filter(|name| {
                        name.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".-_/~".contains(&b))
                    })
                    .map(str::to_owned);
                break;
            }
        }
    }
    Ok(Scan {
        manifest,
        stamps: current,
        hashed,
        direct,
        skipped,
    })
}

fn parse_file(
    path: &str,
    file: &Path,
    mut bytes: Vec<u8>,
    syntax: Option<&SyntaxCache>,
    initial: bool,
) -> WriteResult<(code::Parsed, code::Bindings)> {
    let src = document::source_text(&bytes, path)?;
    let language = code_index::language(Path::new(path))?;
    let (mut parsed, mut bindings) = if let Some(cache) = syntax {
        let bom = bytes.len() - src.len();
        if bom != 0 {
            bytes.drain(..bom);
        }
        code::parse_edit(cache, file, language, bytes, initial)
    } else {
        code::parse_project(language, src.as_bytes())
    }
    .map_err(|e| invalid(format!("{path}: {e}")))?;
    code_index::check_size(&parsed)?;
    // The checkpoint, not just the published graph, is persistent.
    for name in parsed
        .imports
        .iter_mut()
        .map(|i| &mut i.module_path)
        .chain(bindings.imports.iter_mut().map(|b| &mut b.module))
    {
        if let std::borrow::Cow::Owned(redacted) = document::redact(name.as_str().into()) {
            *name = redacted;
        }
    }
    Ok((parsed, bindings))
}

fn impact<'a>(
    reverse: &'a ReverseIndex,
    old: &'a Edges,
    new: &'a Edges,
    mut affected: BTreeSet<&'a str>,
) -> BTreeSet<&'a str> {
    // Every added edge's user is already a seed, so walking prior edges covers both graphs.
    affected.extend(old.symmetric_difference(new).map(|(from, _)| from.as_str()));
    let mut pending: Vec<_> = affected.iter().copied().collect();
    while let Some(path) = pending.pop() {
        for user in reverse.users(path) {
            if affected.insert(user) {
                pending.push(user);
            }
        }
    }
    affected
}

#[derive(Default)]
struct Slice {
    entities: Vec<source::Claim>,
    relations: Vec<source::Claim>,
    edges: Edges,
    calls: usize,
    linked: usize,
}

// A provider edit can select many importers. Equal link indices must still
// identify the same symbols, even if the edited file replaces its last declarations.
fn preview_links(
    cache: &mut Checkpoint,
    updates: &mut code_index::Files,
    paths: &BTreeSet<String>,
    unchanged: &BTreeMap<&str, usize>,
    links: &[Option<code::resolve::Links>],
) -> Option<Vec<Option<code::resolve::Links>>> {
    if updates.len() != 1 {
        return None;
    }
    let (path, update) = updates.iter_mut().next()?;
    let (old, new) = (&cache.files.get(path)?.0, &update.0);
    let prefix = unchanged.get(path.as_str()).copied().unwrap_or(0);
    if old.calls != new.calls || old.imports != new.imports {
        return None;
    }
    // A new enclosing function can change the caller even when the callee is unchanged.
    let last_call = old.calls.iter().map(|c| c.callee_line).max().unwrap_or(0);
    if old.entities[prefix..]
        .iter()
        .chain(&new.entities[prefix..])
        .any(|symbol| symbol.line_start <= last_call)
    {
        return None;
    }
    if prefix < old.entities.len().min(new.entities.len()) {
        let file = cache.files.keys().position(|name| name == path)?;
        if links.iter().flatten().any(|link| {
            link.symbols
                .iter()
                .chain(link.calls.iter().flatten())
                .any(|&(target, index)| target == file && index >= prefix)
        }) {
            return None;
        }
    }
    std::mem::swap(cache.files.get_mut(path)?, update);
    let next = code::resolve::link(
        &cache.files,
        cache.manifest.go_module.as_deref(),
        Some(paths),
    );
    std::mem::swap(cache.files.get_mut(path).unwrap(), update);
    Some(next)
}

impl Slice {
    fn build(
        sid: &str,
        cache: &Checkpoint,
        links: &[Option<code::resolve::Links>],
        unchanged: &BTreeMap<&str, usize>,
        declarations_only: bool,
    ) -> WriteResult<Self> {
        let paths: Vec<_> = cache.files.keys().collect();
        let (entities, relations) =
            code_index::project_evidence(sid, &cache.files, links, unchanged, declarations_only)?;
        let mut slice = Self {
            entities,
            relations,
            ..Self::default()
        };
        for (index, link) in links.iter().enumerate() {
            let Some(link) = link else { continue };
            slice.linked += 1;
            for &target in &link.dependencies {
                slice
                    .edges
                    .insert((paths[index].clone(), paths[target].clone()));
            }
            slice.calls += link
                .calls
                .iter()
                .flatten()
                .filter(|(target, _)| *target != index)
                .count();
        }
        Ok(slice)
    }

    // Stable IDs survive declaration moves. Compare payloads too, including line locations.
    fn diff(&mut self, old: Self, keep: bool) -> (Vec<Value>, Self) {
        let mut retired = Vec::new();
        let mut delta = Self::default();
        for (kind, before, after, additions) in [
            (
                "entity",
                old.entities,
                &mut self.entities,
                &mut delta.entities,
            ),
            (
                "relation",
                old.relations,
                &mut self.relations,
                &mut delta.relations,
            ),
        ] {
            let mut prior: HashMap<_, _> = before.iter().map(|item| (item.id(), item)).collect();
            let mut changed = |item: &source::Claim| {
                let id = item.id();
                match prior.remove(id) {
                    Some(previous) if previous == item => false,
                    Some(_) => {
                        retired.push(json!([kind, id]));
                        true
                    }
                    None => true,
                }
            };
            if keep {
                additions.extend(after.iter().filter(|item| changed(item)).cloned());
            } else {
                after.retain(changed);
                *additions = std::mem::take(after);
            }
            for item in &before {
                let id = item.id();
                if prior.contains_key(id) {
                    retired.push(json!([kind, id]));
                }
            }
        }
        (retired, delta)
    }
}

impl Db<'_> {
    fn project_facts(
        &self,
        sid: &str,
        previous: &Manifest,
        files: &mut code_index::Files,
        paths: impl IntoIterator<Item = String>,
        mut start_reader: Option<&mut dyn FnMut()>,
    ) -> WriteResult<bool> {
        let sql = if crate::graph_common::table_exists(self.conn, "lifecycle_project_facts")? {
            "SELECT CASE WHEN f.facts='' THEN
                (SELECT facts FROM lifecycle_project_facts WHERE source_id=f.source_id AND path=f.path)
             ELSE f.facts END, f.digest FROM lifecycle_project_files f
             WHERE f.source_id=? AND f.path=? AND f.content_hash=?"
        } else {
            "SELECT facts,digest FROM lifecycle_project_files WHERE source_id=? AND path=? AND content_hash=?"
        };
        let mut stmt = self.conn.prepare_cached(sql)?;
        for path in paths {
            let mut rows = stmt.query((sid, &path, &previous.hashes[&path]))?;
            let Some(row) = rows.next()? else {
                return Ok(false);
            };
            let value = row.get_ref(0)?;
            if let Some(start) = start_reader.take() {
                if checkpoint::costly_parse(value) {
                    start();
                }
            }
            let Some(facts) = checkpoint::decode_facts(value) else {
                return Ok(false);
            };
            if row.get_ref(1)?.as_str().ok() != Some(sha256(&facts).as_str()) {
                return Ok(false);
            }
            let Ok(data) = serde_json::from_str(&facts) else {
                return Ok(false);
            };
            files.insert(path, data);
        }
        Ok(true)
    }

    fn watch_seed(
        &self,
        sid: &str,
        location: &Path,
        root: &Path,
        path: PathBuf,
        mut bytes: Vec<u8>,
    ) -> WriteResult<Option<Seed>> {
        let tree = self
            .syntax
            .and_then(|connection| connection.verified_tree(&location.join(&path), &bytes));
        // A dense speculative parse wastes startup CPU and can exceed the node budget.
        // Probe just the selected snapshot at startup; length(BLOB) skips overflow pages.
        if tree.is_none() && !code::seed_size(bytes.len()) {
            let name = path
                .to_str()
                .ok_or_else(|| invalid("project path is not UTF-8"))?;
            #[cfg(windows)]
            let name = name.replace('\\', "/");
            if !crate::graph_common::table_exists(self.conn, "lifecycle_project_facts")?
                || !self
                    .conn
                    .prepare_cached(
                        "SELECT 1 FROM lifecycle_project_facts WHERE source_id=? AND path=?
                     AND typeof(facts)='blob' AND length(facts)<?",
                    )?
                    .exists((sid, name, checkpoint::LARGE_BLOB))?
            {
                return Ok(None);
            }
        }
        if bytes.starts_with(b"\xef\xbb\xbf") {
            bytes.drain(..3);
        }
        let language = code_index::language(&path)?;
        let Some(source) = code::CachedSource::new(bytes) else {
            return Ok(None);
        };
        let file = root.join(&path);
        // Without a thread, the first save simply parses the live file.
        Ok(std::thread::Builder::new()
            .spawn(move || SyntaxCache::seed(file, language, source, tree))
            .ok()
            .map(|warm| Seed { path, warm }))
    }

    pub(super) fn check_index_mode(&self, scope: Option<&str>, other: &str) -> WriteResult<()> {
        if let Some(scope) = scope {
            if self
                .conn
                .prepare_cached("SELECT 1 FROM lifecycle_sources WHERE scope_id=? AND kind=?")?
                .exists((scope, other))?
            {
                return Err(invalid(
                    "cannot mix file and project code indexing in the same scope",
                ));
            }
        }
        Ok(())
    }

    fn project_boundary(
        &self,
        location: &str,
        scope: Option<&str>,
        excluded: &[PathBuf],
    ) -> WriteResult<(String, Vec<PathBuf>)> {
        let row = self
            .one(
                "SELECT scope_id FROM projects WHERE project_hash=? AND project_path=?",
                (sha256(location), location),
            )?
            .ok_or_else(|| invalid("expected the exact registered project root"))?;
        let id = text(&row, "scope_id")?;
        if scope.is_some_and(|s| s != id) {
            return Err(invalid("scope differs from registered project"));
        }
        self.document_scope(Some(id))?;
        self.check_index_mode(Some(id), "local-code")?;
        let mut skip = excluded.to_vec();
        for nested in self.all(
            "SELECT project_path FROM projects WHERE project_path IS NOT NULL AND project_path<>?",
            [location],
        )? {
            let path = Path::new(text(&nested, "project_path")?);
            if path.starts_with(location) {
                skip.push(path.to_owned());
            }
        }
        Ok((id.to_owned(), skip))
    }

    pub(super) fn index_project(
        &self,
        root: &Path,
        requested: Option<&str>,
        channel: &str,
        excluded: &[PathBuf],
        dry_run: bool,
        options: &ScanOptions,
        resident: Option<&mut Resident>,
    ) -> WriteResult<Value> {
        if !root.is_dir() {
            return Err(invalid("expected a registered project directory"));
        }
        let canonical = root.canonicalize()?;
        let location = resolved_name(&canonical).map_err(invalid)?;
        let (scope, skip) = self.project_boundary(&location, requested, excluded)?;
        let sid = format!(
            "local-code-project:{}",
            sha256(&format!("{scope}\0{location}"))
        );
        let watching = resident.is_some();
        let events = watching && !options.full_scan;
        let mut local = Resident::default();
        let state = resident.unwrap_or(&mut local);
        let previous_commit = std::mem::take(&mut state.committed);
        if events {
            state.seed = None;
        }
        if events && !state.source_id.is_empty() && state.source_id != sid {
            return Err(invalid("project registration changed while watching"));
        }
        let hit = events && state.source_id == sid;
        let prior = self.one(
            "SELECT kind,scope_id,source_channel,state,revision,applied_revision,content_hash,
            extractor_version,ontology_version,CASE WHEN ? THEN NULL ELSE checkpoint END AS checkpoint
            FROM lifecycle_sources WHERE source_id=?",
            (hit, &sid),
        )?;
        if hit && (prior.is_none() || self.data_version()? != state.version) {
            return Err(invalid("database changed while loading project"));
        }
        let cache = &mut state.checkpoint;
        let mut revision = 1;
        let mut incremental = false;
        let extractor = prior
            .as_ref()
            .and_then(|row| row["extractor_version"].as_str());
        let inline = extractor == Some(INLINE_EXTRACTOR);
        let mut verified_files = 0;
        let mut stamps = Stamps::new();
        if let Some(row) = &prior {
            if row["kind"] != KIND || row["scope_id"] != scope || row["source_channel"] != channel {
                return Err(invalid("source identity scope/kind/channel cannot change"));
            }
            if row["state"] != "applied" || row["revision"] != row["applied_revision"] {
                return Err(invalid("project source is not applied"));
            }
            revision = row["revision"]
                .as_i64()
                .and_then(|r| r.checked_add(1))
                .ok_or_else(|| invalid("invalid project revision"))?;
            if hit {
                incremental = true;
            } else if let Some(saved) =
                self.load_checkpoint(&sid, row, cache, &mut verified_files)?
            {
                incremental = true;
                stamps = saved;
            }
        }
        let forced = file_changes::hints(root, &options.changed, options.git_changes)?;
        let mut updates = code_index::Files::new();
        let empty = Manifest::default();
        let syntax = if watching {
            Some(&state.syntax)
        } else {
            self.syntax.filter(|_| !dry_run)
        };
        let consecutive = hit && previous_commit;
        // A complete backfill covers the previous commit. Only a verified
        // same-connection batch can consume that observation, and only once.
        let backfilled = consecutive && std::mem::take(&mut state.wal.complete);
        let pending = if incremental && !dry_run && !options.full_scan && !backfilled {
            self.pending_checkpoint(if consecutive && state.wal.short {
                SHORT_CHECKPOINT
            } else {
                IDLE_CHECKPOINT
            })?
        } else {
            None
        };
        // If a batch was already due, parsing is the last chance to overlap backfill.
        let burst = consecutive && pending.is_some_and(|frames| frames < BURST_CHECKPOINT);
        let seed = std::sync::Mutex::new([None, None]);
        let known = self.load_skipped(&sid)?;
        let read = |previous: &Manifest,
                    updates: &mut code_index::Files,
                    reuse: bool,
                    prepare: Option<&mut Prepare<'_>>| {
            let checkpoint = reuse && pending.is_some() && !burst;
            scan(
                root,
                &skip,
                if reuse { previous } else { &empty },
                &stamps,
                &forced,
                options.full_scan || !reuse,
                events,
                Some(updates),
                syntax.filter(|_| reuse || prior.is_none()),
                checkpoint.then_some(self),
                (watching && options.full_scan && reuse).then_some(&seed),
                prepare,
                &known,
            )
        };
        let mut cache_reads = cache.files.len();
        let mut cache_hits = 0;
        let cold = hit
            && !inline
            && forced.len() == 1
            && cache.files.is_empty()
            && forced.first().is_some_and(|path| {
                !state.hot.contains_key(path) && cache.manifest.hashes.contains_key(path)
            });
        let mut prepared = None;
        let mut prepare = |start_reader: Option<&mut dyn FnMut()>| {
            let mut files = code_index::Files::new();
            let intact = self.project_facts(
                &sid,
                &cache.manifest,
                &mut files,
                forced.iter().cloned(),
                start_reader,
            );
            prepared = Some((intact, files));
        };
        let mut scanned = read(
            &cache.manifest,
            &mut updates,
            incremental,
            cold.then_some(&mut prepare),
        )?;
        let deleted = |scan: &Scan| {
            let absent = |p: &&String| !scan.manifest.hashes.contains_key(*p);
            if scan.direct {
                forced
                    .iter()
                    .filter(absent)
                    .filter(|p| cache.manifest.hashes.contains_key(*p))
                    .cloned()
                    .collect::<BTreeSet<_>>()
            } else {
                cache
                    .manifest
                    .hashes
                    .keys()
                    .filter(absent)
                    .cloned()
                    .collect()
            }
        };
        let mut removed = deleted(&scanned);
        let changed = !updates.is_empty()
            || !removed.is_empty()
            || (!scanned.direct && cache.manifest.go_module != scanned.manifest.go_module);
        if incremental && !hit && (watching || changed) {
            state.reverse = ReverseIndex::from_edges(&cache.edges);
        }
        if incremental && !inline && changed {
            let mut load = |files: &mut code_index::Files, mut paths: BTreeSet<String>| {
                paths.retain(|path| {
                    if files.contains_key(path) {
                        return false;
                    }
                    if let Some((key, data)) = state.hot.remove_entry(path) {
                        cache_hits += 1;
                        files.insert(key, data);
                        return false;
                    }
                    true
                });
                if paths.is_empty() {
                    return Ok(true);
                }
                self.project_facts(&sid, &cache.manifest, files, paths, None)
            };
            // Compare the edited files before expanding to importers or whole packages.
            let module_changed =
                !scanned.direct && cache.manifest.go_module != scanned.manifest.go_module;
            // Ignore speculative results (including errors) for unchanged notifications.
            let mut intact = if let Some((intact, files)) = prepared {
                cache.files = files;
                intact?
            } else {
                let edited = updates
                    .keys()
                    .filter(|p| cache.manifest.hashes.contains_key(*p))
                    .cloned()
                    .collect();
                load(&mut cache.files, edited)?
            };
            if intact && (module_changed || !removed.is_empty() || updates != cache.files) {
                let paths = code::resolve::cache_paths(
                    &cache.manifest.hashes,
                    &cache.files,
                    &updates,
                    &removed,
                    &cache.edges,
                    &state.reverse,
                    module_changed,
                );
                intact = load(&mut cache.files, paths)?;
            }
            cache_reads = cache.files.len() - cache_hits;
            if !intact {
                // A missing or damaged derived cache cannot authorize a partial replacement.
                incremental = false;
                updates.clear();
                scanned = read(&cache.manifest, &mut updates, false, None)?;
                removed = deleted(&scanned);
            }
        }
        if !incremental {
            cache.files.clear();
            cache.edges.clear();
            cache.cross_file_calls = 0;
            state.reverse = ReverseIndex::default();
            state.hot.clear();
            if prior.is_some() {
                state.syntax = SyntaxCache::default();
            }
            state.linked = None;
            cache_hits = 0;
        }
        let Scan {
            manifest,
            stamps: current_stamps,
            hashed,
            direct,
            skipped,
        } = scanned;
        let module_changed = !direct && cache.manifest.go_module != manifest.go_module;
        let previous_count = cache.manifest.hashes.len();
        let new_files = if direct {
            updates
                .keys()
                .filter(|p| !cache.manifest.hashes.contains_key(*p))
                .count()
        } else {
            manifest.hashes.len() + removed.len() - previous_count
        };
        let total = previous_count + new_files - removed.len();
        let unchanged = if incremental {
            total - updates.len()
        } else {
            manifest
                .hashes
                .iter()
                .filter(|(path, hash)| cache.manifest.hashes.get(*path) == Some(*hash))
                .count()
        };
        let reset = !incremental || inline;
        if events && !reset {
            let mut saved = self.conn.prepare_cached(
                "SELECT stamp FROM lifecycle_project_files WHERE source_id=? AND path=?",
            )?;
            for path in current_stamps.keys().filter(|p| !updates.contains_key(*p)) {
                stamps.insert(
                    path.clone(),
                    saved.query_row((&sid, path), |row| row.get(0))?,
                );
            }
        }
        let mut stats = json!({"total":total,"new_files":new_files,"changed":total-new_files-unchanged,"unchanged":unchanged,
            "removed":removed.len(),"parsed_files":updates.len(),"skipped":skipped.len(),
            "skipped_files":skipped.iter().map(|(path, (_, error))| json!({"path":path,"error":error})).collect::<Vec<_>>(),
            "entities":0,"relations":0,
            "dependencies":cache.edges.len(),"cross_file_calls":cache.cross_file_calls,"affected":[],
            "relinked_files":0,"retired":0,"hashed_files":hashed,"cache_reads":cache_reads,
            "cache_writes":if reset {total} else {updates.len()},"fact_writes":0});
        if watching {
            stats["manifest_hashed_files"] = verified_files.into();
            stats["graph_cache_hit"] = (hit && incremental).into();
            stats["cache_hits"] = cache_hits.into();
        }
        if events {
            stats["direct"] = direct.into();
        }
        let validate = |expected: &Manifest| -> WriteResult<()> {
            let (_, current) = self.project_boundary(&location, Some(&scope), excluded)?;
            if watching && (self.data_version()? != state.version || current != skip) {
                return Err(invalid(
                    "project registration or database changed while indexing",
                ));
            }
            if root.canonicalize()? != canonical || !root.is_dir() {
                return Err(invalid("project changed while indexing"));
            }
            let verified = scan(
                root,
                &current,
                expected,
                &current_stamps,
                &forced,
                (watching && !direct) || options.full_scan,
                direct,
                None,
                None,
                None,
                None,
                None,
                &Known::new(),
            )?;
            // A skipped file was hashed but is still indexed at its previous revision.
            let indexed = |(path, _): &(&String, &String)| !skipped.contains_key(*path);
            let matches = if verified.direct {
                forced
                    .iter()
                    .filter(|path| !skipped.contains_key(*path))
                    .all(|path| verified.manifest.hashes.get(path) == expected.hashes.get(path))
            } else {
                verified.manifest.go_module == expected.go_module
                    && verified
                        .manifest
                        .hashes
                        .iter()
                        .filter(indexed)
                        .eq(expected.hashes.iter().filter(indexed))
            };
            if !matches {
                return Err(invalid("project changed while indexing"));
            }
            Ok(())
        };
        // Only files this scan visited can change their record.
        let visited = |path: &String| !direct || forced.contains(path);
        let failed = || {
            skipped.iter().filter_map(|(path, (hash, error))| {
                Some((path.as_str(), hash.as_deref()?, error.as_str()))
            })
        };
        let skips_changed = known
            .iter()
            .filter(|(path, _)| visited(path))
            .map(|(path, (hash, error))| (path.as_str(), hash.as_str(), error.as_str()))
            .ne(failed());
        let record_skips = || self.save_skipped(&sid, direct.then_some(&forced), &skipped);
        let touched: Vec<_> = current_stamps
            .iter()
            .filter(|(path, stamp)| {
                stamps.get(*path) != Some(*stamp) && !updates.contains_key(*path)
            })
            .collect();
        let refresh = || -> WriteResult<()> {
            for (path, stamp) in &touched {
                self.write_one(
                    "UPDATE lifecycle_project_files SET stamp=? WHERE source_id=? AND path=?",
                    (*stamp, &sid, *path),
                )?;
            }
            Ok(())
        };
        if !changed && (!reset || revision == 1) {
            // The record is keyed by content hash, so it needs no source revision check.
            if !dry_run && skips_changed {
                self.transaction(false, record_skips)?;
            }
            if !dry_run && !touched.is_empty() {
                self.transaction(false,|| {
                    validate(&cache.manifest)?;
                    if self.one("SELECT 1 FROM lifecycle_sources WHERE source_id=? AND revision=? AND state='applied'", (&sid,revision-1))?.is_none() {
                        return Err(invalid("concurrent project cache update"));
                    }
                    refresh()
                })?;
            }
            if watching && !hit && incremental {
                state.source_id = sid;
                for (path, bytes) in seed.into_inner().unwrap().into_iter().flatten() {
                    state.seed = self.watch_seed(
                        &state.source_id,
                        Path::new(location.as_ref()),
                        root,
                        path,
                        bytes,
                    )?;
                    if state.seed.is_some() {
                        break;
                    }
                }
            }
            return Ok(stats);
        }
        // File bytes can change without changing any parse or binding used by the linker.
        let mut edits = Vec::with_capacity(updates.len());
        updates.retain(|path, facts| {
            let write_facts = reset || cache.files.get(path) != Some(facts);
            edits.push(FileEdit {
                path: path.clone(),
                write_facts,
            });
            write_facts
        });
        stats["fact_writes"] = if reset { total } else { updates.len() }.into();
        let selected = incremental.then(|| {
            code::resolve::relink_set(
                &cache.files,
                &updates,
                &removed,
                &state.reverse,
                module_changed,
            )
        });
        // Only stable IDs and paths survive a batch, never snapshot-local link indices.
        let single = selected
            .as_ref()
            .filter(|paths| {
                watching && direct && paths.len() == 1 && removed.is_empty() && new_files == 0
            })
            .and_then(BTreeSet::first);
        // An identical prefix has identical occurrence IDs, payloads and defines edges.
        let reuse_slice = state
            .linked
            .as_ref()
            .is_some_and(|(path, _)| Some(path) == single);
        let mut unchanged_declarations = BTreeMap::new();
        if let Some(paths) = selected.as_ref().filter(|_| !reuse_slice) {
            for path in paths {
                let Some((old, _)) = cache.files.get(path) else {
                    continue;
                };
                let count = match updates.get(path) {
                    Some((new, _)) => old
                        .entities
                        .iter()
                        .zip(&new.entities)
                        .take_while(|(a, b)| a == b)
                        .count(),
                    None if !removed.contains(path) => old.entities.len(),
                    None => continue,
                };
                if count != 0 {
                    unchanged_declarations.insert(path.as_str(), count);
                }
            }
        }
        let mut declarations_only = false;
        let mut next_links = None;
        let before = if let Some(paths) = selected.as_ref().filter(|paths| !paths.is_empty()) {
            match state.linked.take() {
                Some((_, slice)) if reuse_slice => slice,
                _ => {
                    let links = code::resolve::link(
                        &cache.files,
                        cache.manifest.go_module.as_deref(),
                        Some(paths),
                    );
                    if !module_changed && new_files == 0 && removed.is_empty() {
                        next_links = preview_links(
                            cache,
                            &mut updates,
                            paths,
                            &unchanged_declarations,
                            &links,
                        );
                        declarations_only = next_links.as_ref() == Some(&links);
                    }
                    // Only complete slices can serve as the next watcher baseline.
                    if single.is_some() && !declarations_only {
                        unchanged_declarations.clear();
                    }
                    Slice::build(
                        &sid,
                        cache,
                        &links,
                        &unchanged_declarations,
                        declarations_only,
                    )?
                }
            }
        } else {
            Slice::default()
        };
        for path in &removed {
            cache.files.remove(path);
            state.hot.remove(path);
        }
        cache.files.extend(updates);
        if direct {
            for path in &removed {
                cache.manifest.hashes.remove(path);
            }
            cache.manifest.hashes.extend(manifest.hashes);
        } else {
            cache.manifest = manifest;
        }
        let mut after = if selected.as_ref().is_some_and(BTreeSet::is_empty) {
            Slice::default()
        } else {
            let links = next_links.unwrap_or_else(|| {
                code::resolve::link(
                    &cache.files,
                    cache.manifest.go_module.as_deref(),
                    selected.as_ref(),
                )
            });
            Slice::build(
                &sid,
                cache,
                &links,
                &unchanged_declarations,
                declarations_only,
            )?
        };
        let mut affected: BTreeSet<_> = edits
            .iter()
            .map(|edit| edit.path.as_str())
            .chain(removed.iter().map(String::as_str))
            .collect();
        if module_changed {
            affected.extend(
                cache
                    .files
                    .keys()
                    .filter(|p| p.to_ascii_lowercase().ends_with(".go"))
                    .map(String::as_str),
            );
        }
        stats["affected"] = if incremental {
            json!(impact(
                &state.reverse,
                &before.edges,
                &after.edges,
                affected
            ))
        } else {
            json!(affected)
        };
        let upgrade = !reset && extractor == Some(FILE_EXTRACTOR);
        let mut rewired = BTreeSet::new();
        for edge in &before.edges {
            if !cache.edges.contains(edge) {
                return Err(invalid("inconsistent project dependencies"));
            }
            if !after.edges.contains(edge) {
                cache.edges.remove(edge);
                if !upgrade && !removed.contains(&edge.0) {
                    rewired.insert(edge.0.clone());
                }
                if watching {
                    state.reverse.remove(&edge.0, &edge.1);
                }
            }
        }
        if incremental {
            for edge in after.edges.difference(&before.edges) {
                if !reset && !upgrade {
                    rewired.insert(edge.0.clone());
                }
                if watching {
                    state.reverse.insert(&edge.0, &edge.1);
                }
                cache.edges.insert(edge.clone());
            }
        } else {
            cache.edges = std::mem::take(&mut after.edges);
            if watching {
                state.reverse = ReverseIndex::from_edges(&cache.edges);
            }
        }
        if reset || !rewired.is_empty() || !removed.is_empty() {
            cache.edge_hash = None;
        }
        cache.cross_file_calls = cache
            .cross_file_calls
            .checked_sub(before.calls)
            .ok_or_else(|| invalid("inconsistent project call count"))?
            + after.calls;
        stats["relinked_files"] = after.linked.into();
        let (retired, delta) = if incremental {
            let keep = single.filter(|_| {
                !declarations_only && after.entities.len() + after.relations.len() <= 4096
            });
            let changes = after.diff(before, keep.is_some());
            if let Some(path) = keep {
                state.linked = Some((path.clone(), after));
            }
            changes
        } else {
            (Vec::new(), after)
        };
        stats["dependencies"] = cache.edges.len().into();
        stats["cross_file_calls"] = cache.cross_file_calls.into();
        stats["entities"] = delta.entities.len().into();
        stats["relations"] = delta.relations.len().into();
        stats["retired"] = retired.len().into();
        if dry_run {
            return Ok(stats);
        }
        let stable_paths = !reset && new_files == 0 && removed.is_empty();
        let (hash, manifest_hashed) = cache.project_hash(stable_paths.then_some(&edits))?;
        if watching {
            stats["manifest_hashed_files"] = (verified_files + manifest_hashed).into();
        }
        let mut req = json!({"action":"replace","job_id":format!("{sid}:{revision}"),"source_id":sid,"revision":revision,
            "source_version":hash,"content_hash":hash,"extractor_version":EXTRACTOR,"ontology_version":ONTOLOGY,
            "location":location,"kind":KIND,"scope_id":scope,"source_channel":channel,"complete":true});
        if incremental {
            req["complete"] = false.into();
            req["retired"] = Value::Array(retired);
        }
        req["checkpoint"] = json!({
            "go_module":cache.manifest.go_module,
            "cross_file_calls":cache.cross_file_calls,
            "graph_digest":cache.digest_graph()?,
        });
        self.commit_index(req, [delta.entities, delta.relations], burst, || {
            validate(&cache.manifest)?;
            self.save_project_files(
                &sid,
                cache,
                &current_stamps,
                &edits,
                &removed,
                reset,
                upgrade,
                rewired,
            )?;
            // Release full-build parses before evidence normalization and projection.
            if !watching || state.hot.len() + cache.files.len() > MAX_HOT_FILES {
                state.hot.clear();
            }
            if !watching || cache.files.len() > MAX_HOT_FILES {
                cache.files.clear();
            }
            if !reset {
                refresh()?;
            }
            if skips_changed {
                record_skips()?;
            }
            Ok(())
        })?;
        if watching {
            state.source_id = sid;
            state.hot.extend(std::mem::take(&mut cache.files));
            state.committed = true;
            state.deferred = burst;
        }
        Ok(stats)
    }
}
