//! A file owns its declarations and references. Never merge symbols on spelling alone.
use super::*;
use crate::code;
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
            symbol.properties["parent"].as_str().unwrap_or_default(),
        );
        let count = counts.entry(key).or_insert(0);
        *count += 1;
        (symbol, *count)
    })
}

fn symbol_id(module: &str, symbol: &code::Symbol, occurrence: usize) -> String {
    let parent = symbol.properties["parent"].as_str().unwrap_or_default();
    let hash = sha256(&format!("{module}\0{parent}\0{}", symbol.name));
    format!("code:{}:{hash}:{occurrence}", symbol.kind)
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
        properties: Value,
    ) -> WriteResult<()> {
        let hash = Sha256::new()
            .chain_update(source)
            .chain_update([0])
            .chain_update(target)
            .finalize();
        let count = self.occurrences.entry((kind, hash.into())).or_default();
        *count += 1;
        let id = format!("code:{kind}:{hash:x}:{count}");
        let mut item =
            json!({"id":id, "source_id":source, "target_id":target,"relation_type":kind});
        item["properties"] = properties;
        self.relations.push(Claim::relation(item)?);
        Ok(())
    }

    fn reference(&mut self, sid: &str, kind: &'static str, name: &str) -> WriteResult<String> {
        use std::collections::hash_map::Entry;
        let id = match self.references.entry((kind, name.to_owned())) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let id = format!("code:{kind}:{}", sha256(&format!("{sid}\0{name}")));
                self.entities
                    .push(Claim::entity(json!({"id":id,"type":kind,"name":name}))?);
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
    let ids = graph.declare(sid.to_owned(), name, lang, &parsed, false)?;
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
) -> WriteResult<(Vec<Claim>, Vec<Claim>)> {
    let mut graph = Graph::default();
    let mut ids = ProjectIds::default();
    if links.iter().any(Option::is_none) {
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
    for (index, (path, (parsed, _))) in files.iter().enumerate() {
        if links[index].is_some() {
            let file = graph.declare(
                module_id(path),
                path,
                language(Path::new(path))?,
                parsed,
                true,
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
    for (index, ((parsed, _), resolved)) in files.values().zip(links).enumerate() {
        let Some(resolved) = resolved else { continue };
        let file = &ids.selected[&index];
        graph.connect(file, parsed, Some((resolved, &ids)))?;
        for &target in &resolved.dependencies {
            graph.edge("depends_on", &file.module, ids.module(target), json!({}))?;
        }
        for &(target, symbol) in &resolved.symbols {
            graph.edge(
                "imports_symbol",
                &file.module,
                ids.symbol(target, symbol),
                json!({}),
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
    ) -> WriteResult<Ids> {
        // Only this module can emit edges from its own IDs. Definitions and
        // references also use disjoint relation types, so counts are pass-local.
        self.occurrences.clear();
        self.entities.push(Claim::entity(
            json!({"id":sid, "type":"module", "name":name,
        "properties":{"language":language, "extraction_method":"tree-sitter"}}),
        )?);
        let mut ids = Vec::with_capacity(parsed.entities.len());
        for (symbol, occurrence) in numbered_symbols(parsed) {
            let id = symbol_id(&sid, symbol, occurrence);
            // The extraction API also exposes docstrings and signatures. The index only stores structure.
            let mut props = json!({"language":language, "line_start":symbol.line_start, "line_end":symbol.line_end,
                                "extraction_method":"tree-sitter"});
            for key in ["kind", "parent", "is_async", "complexity"] {
                if let Some(value) = symbol.properties.get(key) {
                    props[key] = value.clone();
                }
            }
            if project {
                props["file_path"] = name.into();
            }
            let mut entity = json!({"id":id, "type":symbol.kind, "name":symbol.name,
            "locator":format!("L{}-L{}", symbol.line_start, symbol.line_end)});
            entity["properties"] = props;
            self.entities.push(Claim::entity(entity)?);
            self.edge("defines", &sid, &id, json!({}))?;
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
                json!({"line":import.line_number, "is_local":import.is_local,
                    "imported_names":import.imported_names}),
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
            let mut props = json!({"line":call.callee_line, "call_type":call.call_type});
            let resolved = if let Some((links, all)) = project {
                links.calls[index].map(|(module, symbol)| {
                    props["callee"] = call.callee_name.as_str().into();
                    all.symbol(module, symbol)
                })
            } else {
                match functions.get(call.callee_name.as_str()).map(Vec::as_slice) {
                    Some([i])
                        if call.call_type == "function_call"
                            && parsed.entities[*i].properties.get("parent").is_none() =>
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
    let (entities, relations) = project_evidence("src", &files, &links).unwrap();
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
    let (entities, relations) = project_evidence("src", &files, &links).unwrap();
    assert_eq!(entities.len(), 1);
    assert_eq!(json!(entities[0])["name"], "a.py");
    assert_eq!(relations.len(), 1);
    links[1] = Some(code::resolve::Links::default());
    let (full, _) = project_evidence("src", &files, &links).unwrap();
    let second = full
        .iter()
        .map(|entity| json!(entity))
        .find(|entity| entity["properties"]["line_start"] == 2)
        .unwrap();
    assert_eq!(json!(relations[0])["target_id"], second["id"]);
}
