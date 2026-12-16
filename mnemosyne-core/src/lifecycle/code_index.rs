//! A file owns its declarations and references. Never merge symbols on spelling alone.
use super::*;
use crate::code;
use serde::Serialize;
use source::Claim;
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

pub(super) type Files = BTreeMap<String, (code::Parsed, code::Bindings)>;

struct Ids {
    module: String,
    symbols: Vec<String>,
}

#[derive(Default)]
struct External {
    module: String,
    symbols: HashMap<usize, String>,
}

#[derive(Default)]
struct ProjectIds {
    selected: HashMap<usize, Ids>,
    external: HashMap<usize, External>,
}

impl ProjectIds {
    fn module(&self, file: usize) -> &str {
        match self.selected.get(&file) {
            Some(ids) => &ids.module,
            None => &self.external[&file].module,
        }
    }

    fn symbol(&self, file: usize, symbol: usize) -> &str {
        match self.selected.get(&file) {
            Some(ids) => &ids.symbols[symbol],
            None => &self.external[&file].symbols[&symbol],
        }
    }
}

// Occurrences are local to the module, even when only a later overload is linked.
fn numbered_symbols(parsed: &code::Parsed) -> impl Iterator<Item = (&code::Symbol, usize)> {
    let mut counts = HashMap::new();
    parsed.entities.iter().map(move |symbol| {
        let key = (
            symbol.kind,
            &symbol.name,
            symbol.properties.parent.as_deref().unwrap_or_default(),
        );
        let count = counts.entry(key).or_insert(0);
        *count += 1;
        (symbol, *count)
    })
}

fn symbol_id(module: &str, symbol: &code::Symbol, occurrence: usize) -> String {
    let parent = symbol.properties.parent.as_deref().unwrap_or_default();
    let hash = Sha256::new()
        .chain_update(module)
        .chain_update([0])
        .chain_update(parent)
        .chain_update([0])
        .chain_update(&symbol.name)
        .finalize();
    format!("code:{}:{hash:x}:{occurrence}", symbol.kind)
}

// Field order is part of both evidence digests. Emit the same lexical order
// as a JSON map without allocating keys or cloning names and endpoints.
#[derive(Serialize)]
struct Entity<'a, P> {
    id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    locator: Option<String>,
    name: &'a str,
    properties: P,
    #[serde(rename = "type")]
    kind: &'a str,
}

#[derive(Serialize)]
struct SymbolProperties<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    complexity: Option<usize>,
    extraction_method: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    is_async: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'a str>,
    language: &'a str,
    line_end: usize,
    line_start: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<&'a str>,
}

#[derive(Serialize)]
struct Empty {}

#[derive(Serialize)]
struct ImportProperties<'a> {
    imported_names: &'a [String],
    is_local: bool,
    line: usize,
}

#[derive(Serialize)]
struct CallProperties<'a> {
    call_type: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    callee: Option<&'a str>,
    line: usize,
}

#[derive(Default)]
struct Graph {
    entities: Vec<Claim>,
    relations: Vec<Claim>,
    occurrences: HashMap<(&'static str, [u8; 32]), usize>,
    references: HashMap<(&'static str, String), String>,
}

impl Graph {
    fn edge(
        &mut self,
        kind: &'static str,
        source: &str,
        target: &str,
        properties: impl Serialize,
    ) -> WriteResult<()> {
        #[derive(Serialize)]
        struct Relation<'a, P> {
            id: &'a str,
            properties: P,
            relation_type: &'a str,
            source_id: &'a str,
            target_id: &'a str,
        }
        let hash = Sha256::new()
            .chain_update(source)
            .chain_update([0])
            .chain_update(target)
            .finalize();
        // Each definition already has a unique ordinal in its target ID.
        let count = if kind == "defines" {
            1
        } else {
            let count = self.occurrences.entry((kind, hash.into())).or_default();
            *count += 1;
            *count
        };
        let id = format!("code:{kind}:{hash:x}:{count}");
        self.relations.push(Claim::generated(
            &id,
            &Relation {
                id: &id,
                properties,
                relation_type: kind,
                source_id: source,
                target_id: target,
            },
        )?);
        Ok(())
    }

    fn reference(&mut self, sid: &str, kind: &'static str, name: &str) -> WriteResult<String> {
        use std::collections::hash_map::Entry;
        let id = match self.references.entry((kind, name.to_owned())) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let hash = Sha256::new()
                    .chain_update(sid)
                    .chain_update([0])
                    .chain_update(name)
                    .finalize();
                let id = format!("code:{kind}:{hash:x}");
                self.entities.push(Claim::reference(&id, kind, name)?);
                entry.insert(id)
            }
        };
        Ok(id.clone())
    }
}

pub(super) fn evidence(
    sid: &str,
    file: &Path,
    text: &str,
) -> WriteResult<(Vec<Claim>, Vec<Claim>)> {
    let lang = language(file)?;
    let parsed = code::parse(lang, text.as_bytes(), true)
        .map_err(|error| invalid(format!("{}: {error}", file.display())))?;
    check_size(&parsed)?;
    let mut graph = Graph::default();
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| invalid("invalid code path"))?;
    let ids = graph.declare(sid.to_owned(), name, lang, &parsed, false, 0)?;
    graph.connect(&ids, &parsed, None)?;
    Ok((graph.entities, graph.relations))
}

pub(super) fn language(file: &Path) -> WriteResult<&'static str> {
    code::language(
        file.extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default(),
    )
    .map_err(invalid)
}

pub(super) fn check_size(parsed: &code::Parsed) -> WriteResult<()> {
    if parsed.entities.len() + parsed.imports.len() + parsed.calls.len() > 5000 {
        return Err(invalid(
            "code file exceeds 5000 declarations, imports and calls",
        ));
    }
    Ok(())
}

pub(super) fn project_evidence(
    sid: &str,
    files: &Files,
    links: &[Option<code::resolve::Links>],
    unchanged: &BTreeMap<&str, usize>,
    declarations_only: bool,
) -> WriteResult<(Vec<Claim>, Vec<Claim>)> {
    let mut graph = Graph::default();
    let mut ids = ProjectIds::default();
    if !declarations_only && links.iter().any(Option::is_none) {
        for resolved in links.iter().flatten() {
            for &target in &resolved.dependencies {
                if links[target].is_none() {
                    ids.external.entry(target).or_default();
                }
            }
            for &(target, symbol) in resolved
                .symbols
                .iter()
                .chain(resolved.calls.iter().flatten())
            {
                if links[target].is_none() {
                    ids.external
                        .entry(target)
                        .or_default()
                        .symbols
                        .entry(symbol)
                        .or_default();
                }
            }
        }
    }
    let module_id = |path: &str| format!("code:module:{}", sha256(&format!("{sid}\0{path}")));
    let mut connections = 0;
    for (index, (path, (parsed, _))) in files.iter().enumerate() {
        if let Some(resolved) = &links[index] {
            connections += parsed.calls.len()
                + parsed.imports.len()
                + resolved.dependencies.len()
                + resolved.symbols.len();
            let file = graph.declare(
                module_id(path),
                path,
                language(Path::new(path))?,
                parsed,
                true,
                unchanged.get(path.as_str()).copied().unwrap_or(0),
            )?;
            ids.selected.insert(index, file);
        } else if let Some(target) = ids.external.get_mut(&index) {
            target.module = module_id(path);
            if let Some(&last) = target.symbols.keys().max() {
                for (i, (symbol, occurrence)) in numbered_symbols(parsed).take(last + 1).enumerate()
                {
                    if let Some(id) = target.symbols.get_mut(&i) {
                        *id = symbol_id(&target.module, symbol, occurrence);
                    }
                }
            }
        }
    }
    if declarations_only {
        return Ok((graph.entities, graph.relations));
    }
    // Definition edges already exist. Only filtered import paths can overestimate the rest.
    graph.relations.reserve_exact(connections);
    for (index, ((parsed, _), resolved)) in files.values().zip(links).enumerate() {
        let Some(resolved) = resolved else { continue };
        let file = &ids.selected[&index];
        graph.connect(file, parsed, Some((resolved, &ids)))?;
        for &target in &resolved.dependencies {
            graph.edge("depends_on", &file.module, ids.module(target), Empty {})?;
        }
        for &(target, symbol) in &resolved.symbols {
            graph.edge(
                "imports_symbol",
                &file.module,
                ids.symbol(target, symbol),
                Empty {},
            )?;
        }
    }
    Ok((graph.entities, graph.relations))
}

impl Graph {
    fn declare(
        &mut self,
        sid: String,
        name: &str,
        language: &str,
        parsed: &code::Parsed,
        project: bool,
        unchanged: usize,
    ) -> WriteResult<Ids> {
        #[derive(Serialize)]
        struct ModuleProperties<'a> {
            extraction_method: &'static str,
            language: &'a str,
        }
        if name.trim().is_empty() {
            return Err(invalid("name must be a nonempty string"));
        }
        self.entities.push(Claim::generated(
            &sid,
            &Entity {
                id: &sid,
                locator: None,
                name,
                kind: "module",
                properties: ModuleProperties {
                    extraction_method: "tree-sitter",
                    language,
                },
            },
        )?);
        let mut ids = Vec::with_capacity(parsed.entities.len());
        for (symbol, occurrence) in numbered_symbols(parsed) {
            let id = symbol_id(&sid, symbol, occurrence);
            if symbol.name.trim().is_empty() {
                return Err(invalid("name must be a nonempty string"));
            }
            // Calls and imports still need the original symbol indices and overload IDs.
            if ids.len() < unchanged {
                ids.push(id);
                continue;
            }
            let props = &symbol.properties;
            self.entities.push(Claim::generated(
                &id,
                &Entity {
                    id: &id,
                    locator: Some(format!("L{}-L{}", symbol.line_start, symbol.line_end)),
                    name: &symbol.name,
                    kind: symbol.kind,
                    properties: SymbolProperties {
                        complexity: props.complexity,
                        extraction_method: "tree-sitter",
                        file_path: project.then_some(name),
                        is_async: props.is_async,
                        kind: props.kind.as_deref(),
                        language,
                        line_end: symbol.line_end,
                        line_start: symbol.line_start,
                        parent: props.parent.as_deref(),
                    },
                },
            )?);
            self.edge("defines", &sid, &id, Empty {})?;
            ids.push(id);
        }
        Ok(Ids {
            module: sid,
            symbols: ids,
        })
    }

    fn connect(
        &mut self,
        file: &Ids,
        parsed: &code::Parsed,
        project: Option<(&code::resolve::Links, &ProjectIds)>,
    ) -> WriteResult<()> {
        self.occurrences.clear();
        let sid = file.module.as_str();
        let ids = &file.symbols;
        self.references.clear();
        for import in &parsed.imports {
            let path = import
                .module_path
                .split(['?', '#'])
                .next()
                .unwrap_or_default();
            if path.trim().is_empty() || path.contains("://") || path.starts_with("data:") {
                continue;
            }
            let name = document::redact(path.into());
            let id = self.reference(sid, "dependency", &name)?;
            self.edge(
                "imports",
                sid,
                &id,
                ImportProperties {
                    imported_names: &import.imported_names,
                    is_local: import.is_local,
                    line: import.line_number,
                },
            )?;
        }
        let mut functions: HashMap<&str, Vec<usize>> = HashMap::new();
        for (index, symbol) in parsed.entities.iter().enumerate() {
            if symbol.kind == "function" {
                functions.entry(&symbol.name).or_default().push(index);
            }
        }
        for (index, call) in parsed.calls.iter().enumerate() {
            let caller = functions
                .get(call.caller_name.as_str())
                .and_then(|indices| {
                    indices
                        .iter()
                        .copied()
                        .filter(|&i| {
                            let sym = &parsed.entities[i];
                            (sym.line_start..=sym.line_end).contains(&call.callee_line)
                        })
                        .min_by_key(|&i| {
                            parsed.entities[i].line_end - parsed.entities[i].line_start
                        })
                })
                .map_or(sid, |i| ids[i].as_str());
            let mut props = CallProperties {
                call_type: call.call_type,
                callee: None,
                line: call.callee_line,
            };
            let resolved = if let Some((links, all)) = project {
                links.calls[index].map(|(module, symbol)| {
                    props.callee = Some(&call.callee_name);
                    all.symbol(module, symbol)
                })
            } else {
                match functions.get(call.callee_name.as_str()).map(Vec::as_slice) {
                    Some([i])
                        if call.call_type == "function_call"
                            && parsed.entities[*i].properties.parent.is_none() =>
                    {
                        Some(ids[*i].as_str())
                    }
                    _ => None,
                }
            };
            let reference;
            let target = if let Some(id) = resolved {
                id
            } else {
                reference = self.reference(sid, "call_target", &call.callee_name)?;
                &reference
            };
            self.edge("calls", caller, target, props)?;
        }
        Ok(())
    }
}

#[test]
fn repeated_calls_keep_module_local_ordinals_and_request_shape() {
    let files = Files::from(["a.py", "b.py"].map(|path| {
        (
            path.into(),
            code::parse_project("python", b"f()\nf()\n").unwrap(),
        )
    }));
    let links = code::resolve::link(&files, None, None);
    let (entities, relations) =
        project_evidence("src", &files, &links, &BTreeMap::new(), false).unwrap();
    let targets = json!(entities);
    let calls = json!(relations);
    for (module, path) in ["a.py", "b.py"].into_iter().enumerate() {
        let source = format!("code:module:{}", sha256(&format!("src\0{path}")));
        let target = format!("code:call_target:{}", sha256(&format!("{source}\0f")));
        assert_eq!(
            targets[2 + module],
            json!({"id":target,"name":"f","type":"call_target"})
        );
        let hash = sha256(&format!("{source}\0{target}"));
        for occurrence in 1..=2 {
            let edge = &calls[2 * module + occurrence - 1];
            assert_eq!(edge["id"], format!("code:calls:{hash}:{occurrence}"));
            assert_eq!(edge["target_id"], target);
        }
    }
}

#[test]
fn generated_claims_match_canonical_json_and_checkpoint_bytes() {
    let src = "class 예제:\n    @dec\n    async def run(self):\n        return 외부()\n";
    let facts = code::parse_project("python", src.as_bytes()).unwrap();
    let raw = serde_json::to_string(&facts).unwrap();
    let loaded: (code::Parsed, code::Bindings) = serde_json::from_str(&raw).unwrap();
    assert!(facts == loaded);
    let props = &loaded.0.entities[1].properties;
    assert_eq!(
        serde_json::to_string(props).unwrap(),
        r#"{"complexity":1,"decorators":["dec"],"extraction_method":"tree-sitter","is_async":true,"parent":"예제"}"#
    );
    let files = Files::from([("a\"b.py".into(), loaded)]);
    let links = code::resolve::link(&files, None, None);
    let (entities, relations) =
        project_evidence("src", &files, &links, &BTreeMap::new(), false).unwrap();
    for claim in entities.iter().chain(&relations) {
        let data = json!(claim);
        assert_eq!(serde_json::to_string(claim).unwrap(), data.to_string());
        assert_eq!(data["id"], claim.id());
    }
}

#[test]
fn selected_import_preserves_external_overload_id() {
    let files = Files::from([
        ("a.py".into(), Default::default()),
        (
            "b.py".into(),
            code::parse_project("python", b"def f(): pass\ndef f(): pass\n").unwrap(),
        ),
    ]);
    let mut links = [Some(code::resolve::Links::default()), None];
    links[0].as_mut().unwrap().symbols.insert((1, 1));
    let (entities, relations) =
        project_evidence("src", &files, &links, &BTreeMap::new(), false).unwrap();
    assert_eq!(entities.len(), 1);
    assert_eq!(json!(entities[0])["name"], "a.py");
    assert_eq!(relations.len(), 1);
    links[1] = Some(code::resolve::Links::default());
    let (full, _) = project_evidence("src", &files, &links, &BTreeMap::new(), false).unwrap();
    let second = full
        .iter()
        .map(|entity| json!(entity))
        .find(|entity| entity["properties"]["line_start"] == 2)
        .unwrap();
    assert_eq!(json!(relations[0])["target_id"], second["id"]);
}
