//! Link only indexed files and explicit bindings. File and entity indices refer to
//! the original sorted project and parser output, never to hash table iteration.
use super::{Binding, Bindings, Call, Parsed};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Bound::{Included, Unbounded};

type Symbol = (usize, usize);
type Names<'a, T> = HashMap<&'a str, Option<T>>;

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Links {
    pub dependencies: BTreeSet<usize>,
    pub calls: Vec<Option<Symbol>>,
    pub symbols: BTreeSet<Symbol>,
}

// Preserve negative entries: a conflicting or unresolved import must not fall
// through to another definition of the same name.
fn bind<'a, T: Copy + Eq>(names: &mut Names<'a, T>, name: &'a str, target: Option<T>) {
    let entry = names.entry(name).or_insert(target);
    if *entry != target {
        *entry = None;
    }
}

struct File<'a> {
    path: &'a str,
    parsed: &'a Parsed,
    facts: &'a Bindings,
    local: Names<'a, Symbol>,
    public: Names<'a, Symbol>,
}

#[derive(Default)]
struct Package<'a> {
    name: Option<&'a str>,
    files: Vec<usize>,
    local: Names<'a, Symbol>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Target<'a> {
    Definition(Symbol),
    Module(usize),
    Package(&'a str),
}

struct Project<'a> {
    files: Vec<File<'a>>,
    paths: HashMap<&'a str, usize>,
    python: Names<'a, usize>,
    go: HashMap<&'a str, Package<'a>>,
    children: HashMap<(usize, &'a str), usize>,
    parents: HashMap<usize, Option<usize>>,
}

fn dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

fn append(path: &mut String, part: &str) {
    if !path.is_empty() {
        path.push('/');
    }
    path.push_str(part);
}

type Files = BTreeMap<String, (Parsed, Bindings)>;

fn names(
    id: usize,
    (parsed, facts): &(Parsed, Bindings),
) -> (Names<'_, Symbol>, Names<'_, Symbol>) {
    let mut local = Names::new();
    for (i, entity) in parsed.entities.iter().enumerate() {
        if entity.properties.get("parent").is_none() {
            let target = (!facts.shadowed.contains(&entity.name)).then_some((id, i));
            bind(&mut local, entity.name.as_str(), target);
        }
    }
    let mut public = Names::new();
    for (export, name) in &facts.exports {
        let target = local.get(name.as_str()).copied().flatten();
        bind(&mut public, export.as_str(), target);
    }
    (local, public)
}

// Compare the stable identities behind exports, not offsets in the parser's entity vector.
// Go also exposes unexported declarations to the other files in the package.
fn same_surface(old: &(Parsed, Bindings), new: &(Parsed, Bindings)) -> bool {
    let (old_local, old_public) = names(0, old);
    let (new_local, new_public) = names(0, new);
    let same = |before: &Names<Symbol>, after: &Names<Symbol>| {
        before.len() == after.len()
            && before
                .iter()
                .all(|(name, target)| match (target, after.get(*name)) {
                    (None, Some(None)) => true,
                    (Some((_, a)), Some(Some((_, b)))) => {
                        let a = &old.0.entities[*a];
                        let b = &new.0.entities[*b];
                        a.kind == b.kind && a.name == b.name
                    }
                    _ => false,
                })
    };
    same(&old_public, &new_public) && (old.1.package.is_none() || same(&old_local, &new_local))
}

fn python_module(path: &str) -> Option<&str> {
    let stem = path.strip_suffix(".py")?;
    Some(if stem == "__init__" {
        ""
    } else {
        stem.strip_suffix("/__init__").unwrap_or(stem)
    })
}

fn rust_children(facts: &Bindings) -> impl Iterator<Item = &str> {
    facts.imports.iter().filter_map(|binding| {
        let child = binding.module.strip_prefix("self::")?;
        (binding.name.is_none()
            && child == binding.alias
            && !child.contains("::")
            && !matches!(child, "lib" | "main" | "mod"))
        .then_some(child)
    })
}

// An unresolved import has no edge. Keep competing ES paths together, or a
// sparse project could turn `./x` into a unique match for x.ts or x/index.js.
fn js_group(path: &str) -> &str {
    match path.rsplit_once('.') {
        Some((stem, "ts" | "tsx" | "js" | "jsx")) => stem.trim_end_matches("/index"),
        _ => path,
    }
}

#[derive(Default)]
pub(crate) struct ReverseIndex(HashMap<String, BTreeSet<String>>);

impl ReverseIndex {
    pub(crate) fn from_edges(edges: &BTreeSet<(String, String)>) -> Self {
        let mut index = Self::default();
        for (user, provider) in edges {
            index.insert(user, provider);
        }
        index
    }

    pub(crate) fn users(&self, provider: &str) -> impl Iterator<Item = &str> {
        self.0
            .get(provider)
            .into_iter()
            .flatten()
            .map(String::as_str)
    }

    pub(crate) fn insert(&mut self, user: &str, provider: &str) {
        if let Some(users) = self.0.get_mut(provider) {
            users.insert(user.to_owned());
        } else {
            self.0
                .insert(provider.to_owned(), BTreeSet::from([user.to_owned()]));
        }
    }

    pub(crate) fn remove(&mut self, user: &str, provider: &str) {
        if let Some(users) = self.0.get_mut(provider) {
            users.remove(user);
            if users.is_empty() {
                self.0.remove(provider);
            }
        }
    }
}

pub(crate) fn cache_paths(
    hashes: &BTreeMap<String, String>,
    old: &Files,
    updates: &Files,
    removed: &BTreeSet<String>,
    edges: &BTreeSet<(String, String)>,
    reverse: &ReverseIndex,
    go_module_changed: bool,
) -> BTreeSet<String> {
    if hashes.is_empty() || (updates.is_empty() && removed.is_empty() && !go_module_changed) {
        return BTreeSet::new();
    }

    // Changes to the set of paths can affect users without old edges. Rust
    // module trees and Go packages also depend on implicit relationships.
    let (mut all_py, mut all_js, mut rust, mut go) = (false, false, false, go_module_changed);
    for path in updates.keys().chain(removed) {
        let path_changed = removed.contains(path) || !hashes.contains_key(path);
        match path.rsplit('.').next().unwrap() {
            "py" => all_py |= path_changed,
            "rs" => rust = true,
            ext if ext.eq_ignore_ascii_case("go") => go = true,
            _ => all_js |= path_changed,
        }
    }

    let mut users = BTreeSet::new();
    let mut packages = BTreeSet::new();
    for (provider, facts) in updates {
        let mut users_of = reverse.users(provider).peekable();
        if users_of.peek().is_none()
            || old
                .get(provider)
                .is_some_and(|prior| same_surface(prior, facts))
        {
            continue;
        }
        for user in users_of {
            users.insert(user);
            go |= user.rsplit('.').next().unwrap().eq_ignore_ascii_case("go");
            // A removed package export can redirect `from pkg import x` to
            // pkg/x.py, even though the old edge only pointed to __init__.
            if provider.rsplit('/').next() == Some("__init__.py") {
                packages.insert(dir(provider));
            }
        }
    }
    // Mixed-case Go extensions participate in package lookup but use the
    // default import resolver. A JS path change can create their first edge.
    if all_js && !go {
        go = hashes.keys().any(|path| {
            let ext = path.rsplit('.').next().unwrap();
            ext != "go" && ext.eq_ignore_ascii_case("go")
        });
    }
    let mut paths = BTreeSet::new();
    if all_py || all_js || rust || go || !packages.is_empty() {
        for path in hashes.keys() {
            let include = match path.rsplit('.').next().unwrap() {
                "py" => all_py || packages.contains(dir(python_module(path).unwrap())),
                "rs" => rust,
                ext if ext.eq_ignore_ascii_case("go") => {
                    if go && ext != "go" {
                        users.insert(path.as_str());
                    }
                    go
                }
                _ => all_js,
            };
            if include {
                paths.insert(path.clone());
            }
        }
    }

    // Forward edges are ordered by user, then provider. Only the edited
    // files and their direct users need their prior imports reconstructed.
    let mut python = BTreeSet::new();
    let mut es = BTreeSet::new();
    users.extend(updates.keys().map(String::as_str));
    let mut lower = (String::new(), String::new());
    for user in users {
        match user.rsplit('.').next().unwrap() {
            "rs" | "go" => continue,
            "py" if all_py => continue,
            "py" => (),
            _ if all_js => continue,
            _ => (),
        }
        user.clone_into(&mut lower.0);
        let dependencies = edges
            .range((Included(&lower), Unbounded))
            .take_while(|(source, _)| source == user)
            .map(|(_, provider)| provider.as_str());
        for path in std::iter::once(user).chain(dependencies) {
            if let Some(module) = python_module(path) {
                python.insert(module.to_owned());
            } else if !path.rsplit('.').next().unwrap().eq_ignore_ascii_case("go") {
                es.insert(js_group(path));
            }
        }
    }

    // Only edited users can introduce new import paths.
    for (path, (_, facts)) in updates {
        for binding in &facts.imports {
            match path.rsplit('.').next().unwrap() {
                "py" if !all_py => {
                    if let Some(mut base) = python_path(path, &binding.module) {
                        if let Some(name) = &binding.name {
                            python.insert(base.clone());
                            append(&mut base, name);
                        }
                        python.insert(base);
                    }
                }
                "py" | "rs" | "go" => (),
                _ if !all_js => {
                    if let Some(target) = js(path, &binding.module, |p| hashes.get_key_value(p)) {
                        es.insert(js_group(target.0));
                    }
                }
                _ => (),
            }
        }
    }

    // All competitors, including nested index files, share the group prefix.
    for group in es {
        for (path, _) in hashes
            .range::<str, _>((Included(group), Unbounded))
            .take_while(|(path, _)| path.starts_with(group))
        {
            let ext = path.rsplit('.').next().unwrap();
            if !matches!(ext, "py" | "rs")
                && !ext.eq_ignore_ascii_case("go")
                && js_group(path) == group
            {
                paths.insert(path.clone());
            }
        }
    }

    for module in python {
        let file = format!("{module}.py");
        if python_module(&file) == Some(module.as_str()) && hashes.contains_key(&file) {
            paths.insert(file);
        }
        // An ambiguous package blocks child lookup. Omitting both parents
        // would instead make a loaded child look like a namespace member.
        let mut parent = dir(&module);
        while !parent.is_empty() {
            let file = format!("{parent}.py");
            let init = format!("{parent}/__init__.py");
            if !hashes.contains_key(&file) || !hashes.contains_key(&init) {
                break;
            }
            paths.insert(file);
            paths.insert(init);
            parent = dir(parent);
        }
        let mut init = module;
        append(&mut init, "__init__.py");
        if hashes.contains_key(&init) {
            paths.insert(init);
        }
    }
    paths
}

pub(crate) fn relink_set(
    old: &Files,
    updates: &Files,
    removed: &BTreeSet<String>,
    reverse: &ReverseIndex,
    go_module_changed: bool,
) -> BTreeSet<String> {
    let mut selected: BTreeSet<_> = updates.keys().chain(removed).cloned().collect();
    if old.is_empty() {
        return selected;
    }

    let mut python_paths = BTreeSet::new();
    let mut js_paths_changed = false;
    let mut go_dirs = BTreeSet::new();
    let mut go = go_module_changed;
    let mut rust = false;
    for path in updates.keys().chain(removed) {
        let ext = path.rsplit('.').next().unwrap();
        if let (Some(before), Some(after)) = (old.get(path), updates.get(path)) {
            if ext == "rs" && rust_children(&before.1).ne(rust_children(&after.1)) {
                rust = true;
            }
            if before.1.package != after.1.package {
                go = true;
            }
            if same_surface(before, after) {
                continue;
            }
            selected.extend(reverse.users(path).map(str::to_owned));
            // Qualified Rust calls and implicit Go package calls can lack an old edge.
            if ext == "rs" {
                rust = true;
            } else if ext.eq_ignore_ascii_case("go") && !path.ends_with("_test.go") {
                go_dirs.insert(dir(path));
            }
        } else if let Some(module) = python_module(path) {
            python_paths.insert(module);
        } else if ext.eq_ignore_ascii_case("go") {
            go = true;
        } else if ext == "rs" {
            rust = true;
        } else {
            js_paths_changed = true;
        }
    }
    if !rust && !go && go_dirs.is_empty() && python_paths.is_empty() && !js_paths_changed {
        return selected;
    }

    // Path changes can create or disambiguate an import that had no dependency.
    let prior = |path: &str| old.get_key_value(path).map(|(key, _)| key);
    let current = |path: &str| {
        if removed.contains(path) {
            None
        } else {
            updates
                .get_key_value(path)
                .map(|(key, _)| key)
                .or_else(|| prior(path))
        }
    };
    for (path, (_, facts)) in old {
        if selected.contains(path) {
            continue;
        }
        let js_changed = || {
            js_paths_changed
                && facts.imports.iter().any(|binding| {
                    js(path, &binding.module, prior) != js(path, &binding.module, current)
                })
        };
        let affected = match path.rsplit('.').next().unwrap() {
            "rs" => rust,
            ext if ext.eq_ignore_ascii_case("go") => {
                go || go_dirs.contains(dir(path)) || (ext != "go" && js_changed())
            }
            "py" => {
                !python_paths.is_empty()
                    && facts.imports.iter().any(|binding| {
                        let Some(mut base) = python_path(path, &binding.module) else {
                            return false;
                        };
                        if python_paths.contains(base.as_str()) {
                            return true;
                        }
                        binding.name.as_deref().is_some_and(|name| {
                            append(&mut base, name);
                            python_paths.contains(base.as_str())
                        })
                    })
            }
            _ => js_changed(),
        };
        if affected {
            selected.insert(path.clone());
        }
    }
    selected
}

pub(crate) fn link(
    files: &Files,
    go_module: Option<&str>,
    selected: Option<&BTreeSet<String>>,
) -> Vec<Option<Links>> {
    let mut project = Project {
        files: Vec::with_capacity(files.len()),
        paths: HashMap::with_capacity(files.len()),
        python: Names::new(),
        go: HashMap::new(),
        children: HashMap::new(),
        parents: HashMap::new(),
    };
    for (id, (path, data)) in files.iter().enumerate() {
        let (parsed, facts) = data;
        let (local, public) = names(id, data);
        if let Some(package) = facts
            .package
            .as_deref()
            .filter(|_| !path.ends_with("_test.go"))
        {
            let p = project.go.entry(dir(path)).or_default();
            if p.files.is_empty() {
                p.name = Some(package);
            } else if p.name != Some(package) {
                p.name = None;
            }
            p.files.push(id);
            for (&name, &target) in &local {
                bind(&mut p.local, name, target);
            }
        }
        if let Some(module) = python_module(path) {
            bind(&mut project.python, module, Some(id));
        } else {
            project.paths.insert(path, id);
        }
        project.files.push(File {
            path,
            parsed,
            facts,
            local,
            public,
        });
    }
    project.rust_modules();
    project
        .files
        .iter()
        .enumerate()
        .map(|(id, file)| {
            selected
                .is_none_or(|paths| paths.contains(file.path))
                .then(|| project.links(id, go_module))
        })
        .collect()
}

fn unique<T>(
    path: &mut String,
    suffixes: &[&str],
    lookup: impl Fn(&str) -> Option<T>,
) -> Option<T> {
    let n = path.len();
    let mut found = None;
    for suffix in suffixes {
        path.push_str(suffix);
        let candidate = lookup(path);
        path.truncate(n);
        if let Some(id) = candidate {
            if found.replace(id).is_some() {
                return None;
            }
        }
    }
    found
}

fn js<T>(source: &str, module: &str, lookup: impl Fn(&str) -> Option<T>) -> Option<T> {
    if !matches!(module.split('/').next()?, "." | "..") {
        return None;
    }
    let mut path = dir(source).to_owned();
    for part in module.split('/') {
        match part {
            "" | "." => (),
            ".." if path.is_empty() => return None,
            ".." => path.truncate(dir(&path).len()),
            _ => append(&mut path, part),
        }
    }
    const EXT: &[&str] = &[".ts", ".tsx", ".js", ".jsx"];
    if EXT.iter().any(|ext| path.ends_with(ext)) {
        if let Some(id) = lookup(&path) {
            return Some(id);
        }
        // TypeScript sources can refer to their emitted .js paths.
        if path.ends_with(".js") || path.ends_with(".jsx") {
            path.truncate(path.rfind('.')?);
            return unique(&mut path, &[".ts", ".tsx"], lookup);
        }
        return None;
    }
    if path.is_empty() || matches!(module.rsplit('/').next()?, "" | "." | "..") {
        append(&mut path, "index");
        return unique(&mut path, EXT, lookup);
    }
    unique(
        &mut path,
        &[
            ".ts",
            ".tsx",
            ".js",
            ".jsx",
            "/index.ts",
            "/index.tsx",
            "/index.js",
            "/index.jsx",
        ],
        lookup,
    )
}

fn python_path(source: &str, module: &str) -> Option<String> {
    let rest = module.trim_start_matches('.');
    let dots = module.len() - rest.len();
    let mut base = if dots == 0 { "" } else { dir(source) };
    for _ in 1..dots {
        if base.is_empty() {
            return None;
        }
        base = dir(base);
    }
    let mut path = base.to_owned();
    if !rest.is_empty() {
        for part in rest.split('.') {
            append(&mut path, part);
        }
    }
    Some(path)
}

impl<'a> Project<'a> {
    fn python(&self, source: &str, import: &Binding, links: &mut Links) -> Option<Target<'a>> {
        let mut path = python_path(source, &import.module)?;
        let module = match self.python.get(path.as_str()) {
            Some(None) => return None,
            Some(&id) => id,
            None => None,
        };
        links.dependencies.extend(module);
        let Some(name) = import.name.as_deref() else {
            return module.map(Target::Module);
        };
        if let Some(id) = module {
            let file = &self.files[id];
            if let Some(target) = file.public.get(name) {
                return target.map(Target::Definition);
            }
            if !file.path.ends_with("/__init__.py") && file.path != "__init__.py" {
                return None;
            }
        }
        // `from . import x` may name a child of a namespace package (no __init__).
        append(&mut path, name);
        self.python.get(path.as_str())?.map(Target::Module)
    }

    // Follow mod declarations, not shared directories: src/main.rs and src/lib.rs
    // are separate roots, and an orphaned .rs file is not evidence of a module.
    fn rust_modules(&mut self) {
        for (id, file) in self.files.iter().enumerate() {
            let Some(stem) = file.path.strip_suffix(".rs") else {
                continue;
            };
            let base = match stem.rsplit('/').next() {
                Some("mod" | "lib" | "main") => dir(stem),
                _ => stem,
            };
            for child in rust_children(file.facts) {
                let mut path = base.to_owned();
                append(&mut path, child);
                if let Some(target) = unique(&mut path, &[".rs", "/mod.rs"], |p| {
                    self.paths.get(p).copied()
                }) {
                    self.children.insert((id, child), target);
                    let parent = self.parents.entry(target).or_insert(Some(id));
                    if *parent != Some(id) {
                        *parent = None;
                    }
                }
            }
        }
    }

    fn rust_module(&self, id: usize, path: &str, aliases: Option<&Names<Target>>) -> Option<usize> {
        let mut parts = path.split("::");
        let mut module = match parts.next()? {
            "crate" => {
                let mut root = id;
                while let Some(parent) = self.parents.get(&root) {
                    root = (*parent)?;
                }
                root
            }
            "self" | "" => id,
            "super" => (*self.parents.get(&id)?)?,
            name => match aliases.and_then(|map| map.get(name)) {
                Some(Some(Target::Module(child))) => *child,
                Some(_) => return None,
                None => *self.children.get(&(id, name))?,
            },
        };
        for part in parts {
            module = if part == "super" {
                (*self.parents.get(&module)?)?
            } else {
                *self.children.get(&(module, part))?
            };
        }
        Some(module)
    }

    fn member(&self, id: usize, module: usize, name: &str) -> Option<Symbol> {
        let file = &self.files[module];
        let scope = if id == module {
            &file.local
        } else {
            &file.public
        };
        scope.get(name).copied().flatten()
    }

    fn import(
        &self,
        id: usize,
        binding: &'a Binding,
        go_module: Option<&str>,
        links: &mut Links,
    ) -> Option<Target<'a>> {
        let source = self.files[id].path;
        let path = binding.module.as_str();
        let module = match source.rsplit('.').next()? {
            "py" => return self.python(source, binding, links),
            "go" => {
                let suffix = path.strip_prefix(go_module?.trim_end_matches('/'))?;
                let directory = if suffix.is_empty() {
                    ""
                } else {
                    suffix.strip_prefix('/')?
                };
                let package = self.go.get(directory)?;
                package.name?;
                links.dependencies.extend(&package.files);
                return Some(Target::Package(directory));
            }
            "rs" => self.rust_module(id, path, None)?,
            _ => js(source, path, |p| self.paths.get(p).copied())?,
        };
        let Some(name) = binding.name.as_deref() else {
            return Some(Target::Module(module));
        };
        if let Some(&child) = self.children.get(&(module, name)) {
            return Some(Target::Module(child));
        }
        links.dependencies.insert(module);
        self.member(id, module, name).map(Target::Definition)
    }

    fn call(&self, id: usize, call: &Call, aliases: &Names<Target>) -> Option<Symbol> {
        let file = &self.files[id];
        let name = call.callee_name.as_str();
        let head = name.split(['.', ':']).next()?;
        let shadowed = &file.facts.shadowed;
        if shadowed.contains(head)
            || shadowed.contains(name)
            || ((head != name || aliases.contains_key(head)) && file.local.contains_key(head))
        {
            return None;
        }
        let target = if let Some((alias, member)) = name.rsplit_once('.') {
            if shadowed.contains(alias) {
                return None;
            }
            match aliases.get(alias)? {
                Some(Target::Module(module)) => self.member(id, *module, member)?,
                Some(Target::Package(directory)) => {
                    let symbol = (*self.go.get(directory)?.local.get(member)?)?;
                    self.member(id, symbol.0, member)?
                }
                _ => return None,
            }
        } else if let Some((path, member)) = name.rsplit_once("::") {
            let module = self.rust_module(id, path, Some(aliases))?;
            self.member(id, module, member)?
        } else if call.call_type != "function_call" {
            return None;
        } else if let Some(import) = aliases.get(name) {
            match import {
                Some(Target::Definition(target)) => *target,
                _ => return None,
            }
        } else if let Some(package) = self
            .go
            .get(dir(file.path))
            .filter(|p| p.name.is_some() && p.name == file.facts.package.as_deref())
        {
            (*package.local.get(name).or_else(|| file.local.get(name))?)?
        } else {
            (*file.local.get(name)?)?
        };
        (self.files[target.0].parsed.entities[target.1].kind == "function").then_some(target)
    }

    fn links(&self, id: usize, go_module: Option<&str>) -> Links {
        let file = &self.files[id];
        let mut aliases = Names::new();
        let mut links = Links {
            calls: Vec::with_capacity(file.parsed.calls.len()),
            ..Links::default()
        };
        for binding in &file.facts.imports {
            let target = self.import(id, binding, go_module, &mut links);
            let mut alias = binding.alias.as_str();
            match target {
                Some(Target::Definition(symbol)) if symbol.0 != id => {
                    links.symbols.insert(symbol);
                }
                Some(Target::Module(module)) => {
                    links.dependencies.insert(module);
                }
                Some(Target::Package(directory)) if alias.is_empty() => {
                    alias = self.go[directory].name.unwrap();
                }
                _ => (),
            }
            if !alias.is_empty() {
                bind(&mut aliases, alias, target);
            }
        }
        for call in &file.parsed.calls {
            let target = self.call(id, call, &aliases);
            if let Some((module, _)) = target {
                links.dependencies.insert(module);
            }
            links.calls.push(target);
        }
        links.dependencies.remove(&id);
        links
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::{language, parse_project};

    // Fixtures are in BTreeMap order so the expected indices are visible here.
    fn parse(files: &[(&str, &str)]) -> Files {
        files
            .iter()
            .map(|&(path, src)| {
                let lang = language(path.rsplit('.').next().unwrap()).unwrap();
                (
                    path.to_owned(),
                    parse_project(lang, src.as_bytes()).unwrap(),
                )
            })
            .collect()
    }

    fn resolve(files: &[(&str, &str)], go: Option<&str>) -> Vec<Links> {
        link(&parse(files), go, None)
            .into_iter()
            .map(Option::unwrap)
            .collect()
    }

    // Compare stable file identities, not snapshot-local vector offsets.
    fn compare_sparse(full: &Files, sparse: &Files, selected: &BTreeSet<String>, go: Option<&str>) {
        let ids: Vec<_> = full
            .keys()
            .enumerate()
            .filter_map(|(i, path)| sparse.contains_key(path).then_some(i))
            .collect();
        let symbol = |(file, entity): Symbol| (ids[file], entity);
        let mut actual: Vec<_> = (0..full.len()).map(|_| None).collect();
        for (&id, links) in ids.iter().zip(link(sparse, go, Some(selected))) {
            actual[id] = links.map(|links| Links {
                dependencies: links.dependencies.into_iter().map(|i| ids[i]).collect(),
                calls: links
                    .calls
                    .into_iter()
                    .map(|call| call.map(symbol))
                    .collect(),
                symbols: links.symbols.into_iter().map(symbol).collect(),
            });
        }
        assert_eq!(actual, link(full, go, Some(selected)));
    }

    fn incremental(
        before: &[(&str, &str)],
        changes: &[(&str, &str)],
        deleted: &[&str],
        expected: &[&str],
    ) -> Vec<Option<Links>> {
        let mut files = parse(before);
        let updates = parse(changes);
        let removed = deleted.iter().map(|s| s.to_string()).collect();
        let go = Some("example.org/p");
        let mut edges = BTreeSet::new();
        {
            let paths: Vec<_> = files.keys().collect();
            for (id, links) in link(&files, go, None).into_iter().enumerate() {
                for target in links.unwrap().dependencies {
                    edges.insert((paths[id].clone(), paths[target].clone()));
                }
            }
        }
        let reverse = ReverseIndex::from_edges(&edges);
        let selected = relink_set(&files, &updates, &removed, &reverse, false);
        assert_eq!(selected, expected.iter().map(|s| s.to_string()).collect());
        let hashes = files
            .keys()
            .map(|path| (path.clone(), String::new()))
            .collect();
        let load = cache_paths(&hashes, &files, &updates, &removed, &edges, &reverse, false);
        let mut sparse = parse(before);
        sparse.retain(|path, _| load.contains(path));
        assert_eq!(
            relink_set(&sparse, &updates, &removed, &reverse, false),
            selected
        );
        compare_sparse(&files, &sparse, &selected, go);
        sparse.retain(|path, _| !removed.contains(path));
        sparse.extend(parse(changes));
        files.retain(|path, _| !removed.contains(path));
        files.extend(updates);
        compare_sparse(&files, &sparse, &selected, go);
        let partial = link(&files, go, Some(&selected));
        assert_eq!(partial.len(), files.len());
        for ((path, actual), full) in files.keys().zip(&partial).zip(link(&files, go, None)) {
            assert_eq!(
                actual.as_ref(),
                full.as_ref().filter(|_| selected.contains(path)),
                "{path}"
            );
        }
        partial
    }

    #[test]
    fn cache_loads_only_direct_users_and_their_old_and_new_providers() {
        let hashes = [
            "app.py",
            "client.py",
            "old.py",
            "new.py",
            "peer.py",
            "lib.py",
            "idle.py",
        ]
        .into_iter()
        .map(|p| (p.to_owned(), String::new()))
        .collect();
        let edges = [
            ("app.py", "client.py"),
            ("client.py", "lib.py"),
            ("client.py", "peer.py"),
            ("lib.py", "old.py"),
            ("peer.py", "idle.py"),
        ]
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .into();
        let updates = parse(&[("lib.py", "from new import run\nrun()\n")]);
        assert_eq!(
            cache_paths(
                &hashes,
                &Files::new(),
                &updates,
                &BTreeSet::new(),
                &edges,
                &ReverseIndex::from_edges(&edges),
                false
            ),
            BTreeSet::from(
                ["client.py", "lib.py", "new.py", "old.py", "peer.py"].map(str::to_owned)
            )
        );
    }

    #[test]
    fn reverse_deltas_redirect_users_without_losing_other_importers() {
        let edges = [("first.py", "old.py"), ("second.py", "old.py")]
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .into();
        let mut reverse = ReverseIndex::from_edges(&edges);
        reverse.remove("first.py", "old.py");
        reverse.insert("first.py", "new.py");
        let files = parse(&[("old.py", "pass\n"), ("new.py", "pass\n")]);
        for (provider, user) in [("old.py", "second.py"), ("new.py", "first.py")] {
            let updates = parse(&[(provider, "def run(): pass\n")]);
            assert_eq!(
                relink_set(&files, &updates, &BTreeSet::new(), &reverse, false),
                BTreeSet::from([provider.to_owned(), user.to_owned()])
            );
        }
        reverse.remove("second.py", "old.py");
        assert!(!reverse.0.contains_key("old.py"));
    }

    #[test]
    fn sparse_child_edit_does_not_turn_ambiguous_parents_into_a_namespace() {
        let links = incremental(
            &[
                (
                    "app.py",
                    "from pkg import work\nimport pkg.work as direct\nwork.run()\ndirect.run()\n",
                ),
                ("pkg.py", "pass\n"),
                ("pkg/__init__.py", "pass\n"),
                ("pkg/work.py", "pass\n"),
            ],
            &[("pkg/work.py", "def run(): pass\n")],
            &[],
            &["app.py", "pkg/work.py"],
        );
        assert_eq!(links[0].as_ref().unwrap().calls, [None, Some((3, 0))]);
    }

    #[test]
    fn mixed_case_go_keeps_explicit_targets_and_relinks_missing_imports() {
        let files = [
            (
                "a.Go",
                "package main\nimport lib \"./lib\"\nfunc main() { lib.Run() }\n",
            ),
            ("b.go", "package main\n"),
        ];
        let links = incremental(
            &files,
            &[("lib.ts", "export function Run() {}")],
            &[],
            &["a.Go", "lib.ts"],
        );
        assert_eq!(links[0].as_ref().unwrap().calls, [Some((2, 0))]);
        incremental(
            &[files[0], files[1], ("lib.ts", "export function Run() {}")],
            &[("b.go", "package main\nfunc helper() {}\n")],
            &[],
            &["a.Go", "b.go"],
        );
    }

    #[test]
    fn sparse_package_redirects_and_ambiguous_imports_preserve_full_links() {
        incremental(
            &[
                (
                    "a.py",
                    "from pkg import work\nfrom other import task\nwork.run()\ntask.run()\n",
                ),
                ("idle.py", "pass\n"),
                ("other.py", "pass\n"),
                ("other/__init__.py", "pass\n"),
                ("other/task.py", "def run(): pass\n"),
                ("pkg/__init__.py", "def work(): pass\n"),
                ("pkg/work.py", "def run(): pass\n"),
            ],
            &[("pkg/__init__.py", "import other.task\nother.task.run()\n")],
            &[],
            &["a.py", "pkg/__init__.py"],
        );
        incremental(
            &[
                (
                    "a.ts",
                    "import {run} from './lib.js'; import * as x from './lib'; run(); x.run();",
                ),
                ("idle.ts", "export function idle() {}"),
                ("lib.ts", "export function run() {}"),
                ("lib/index.js", "export function run() {}"),
                ("new/index.ts", "export function run() {}"),
                ("tools.tsx", "export function run() {}"),
            ],
            &[(
                "lib.ts",
                "import * as a from './new'; import * as b from './tools.js'; a.run(); b.run();",
            )],
            &[],
            &["a.ts", "lib.ts"],
        );
    }

    #[test]
    fn provider_changes_stop_at_direct_users_and_ignore_locations_and_private_names() {
        let files = [
            ("a.py", "from b import entry\nentry()\n"),
            ("b.py", "from c import run\ndef entry(): run()\n"),
            ("c.py", "def run(): pass\n"),
            ("d.ts", "import {run} from './e'; run();"),
            ("e.ts", "export function run() {}"),
        ];
        incremental(
            &files,
            &[
                ("c.py", "\n\ndef run():\n    local = 1\n"),
                (
                    "e.ts",
                    "function helper() {}\nexport function run() { helper(); }",
                ),
            ],
            &[],
            &["c.py", "e.ts"],
        );
        let links = incremental(
            &files,
            &[
                ("c.py", "def start(): pass\n"),
                ("e.ts", "export class run {}"),
            ],
            &[],
            &["b.py", "c.py", "d.ts", "e.ts"],
        );
        assert_eq!(links[1].as_ref().unwrap().calls, [None]);
        assert_eq!(links[3].as_ref().unwrap().calls, [None]);
        for source in [
            "def run(): pass\ndef run(): pass\n",
            "def run(): pass\nrun = 1\n",
        ] {
            let links = incremental(&files, &[("c.py", source)], &[], &["b.py", "c.py"]);
            assert_eq!(links[1].as_ref().unwrap().calls, [None]);
        }
    }

    #[test]
    fn path_changes_resolve_missing_and_ambiguous_imports_without_old_edges() {
        let links = incremental(
            &[
                ("a.ts", "import {run} from './lib'; run();"),
                ("b.tsx", "import {run} from './lib.js'; run();"),
                ("lib.ts", "export function run() {}"),
                ("lib/index.jsx", "export function run() {}"),
                ("pkg/client.py", "from . import work\nwork.run()\n"),
            ],
            &[("pkg/work.py", "def run(): pass\n")],
            &["lib/index.jsx"],
            &["a.ts", "lib/index.jsx", "pkg/client.py", "pkg/work.py"],
        );
        assert_eq!(links[0].as_ref().unwrap().calls, [Some((2, 0))]);
        assert_eq!(links[3].as_ref().unwrap().calls, [Some((4, 0))]);
    }

    #[test]
    fn package_creation_redirects_python_namespace_imports_and_js_emitted_paths() {
        let links = incremental(
            &[
                ("app.js", "import {run} from './lib.js'; run();"),
                ("app.py", "from pkg import work\nwork.run()\n"),
                ("lib.ts", "export function run() {}"),
                ("pkg/work.py", "def run(): pass\n"),
            ],
            &[
                ("lib.js", "export function run() {}"),
                ("pkg/__init__.py", "def work(): pass\n"),
            ],
            &[],
            &["app.js", "app.py", "lib.js", "pkg/__init__.py"],
        );
        assert_eq!(links[0].as_ref().unwrap().calls, [Some((2, 0))]);
        assert_eq!(links[1].as_ref().unwrap().dependencies, BTreeSet::from([4]));
        assert_eq!(links[1].as_ref().unwrap().calls, [None]);
    }

    #[test]
    fn previously_missing_qualified_and_package_local_calls_are_relinked() {
        let links = incremental(
            &[
                ("a.go", "package main\nfunc main() { helper() }\n"),
                ("b.go", "package main\n"),
                (
                    "lib.rs",
                    "mod worker; pub fn entry() { crate::worker::run(); }",
                ),
                ("other/lib.go", "package lib\n"),
                ("worker.rs", "fn run() {}"),
            ],
            &[
                ("b.go", "package main\nfunc helper() {}\n"),
                ("worker.rs", "pub fn run() {}"),
            ],
            &[],
            &["a.go", "b.go", "lib.rs", "worker.rs"],
        );
        assert_eq!(links[0].as_ref().unwrap().calls, [Some((1, 0))]);
        assert_eq!(links[2].as_ref().unwrap().calls, [Some((4, 0))]);
    }

    #[test]
    fn rust_tree_and_go_package_changes_reach_previously_unresolved_users() {
        let links = incremental(
            &[
                (
                    "app.go",
                    "package main\nimport \"example.org/p/lib\"\nfunc main() { api.Run() }\n",
                ),
                ("client.rs", "pub fn entry() { crate::worker::run(); }"),
                ("lib.rs", "mod client;"),
                ("lib/a.go", "package api\nfunc Run() {}\n"),
                ("lib/b.go", "package other\n"),
                ("worker.rs", "pub fn run() {}"),
            ],
            &[
                ("lib.rs", "mod client; mod worker;"),
                ("lib/b.go", "package api\n"),
            ],
            &[],
            &[
                "app.go",
                "client.rs",
                "lib.rs",
                "lib/a.go",
                "lib/b.go",
                "worker.rs",
            ],
        );
        assert_eq!(links[0].as_ref().unwrap().calls, [Some((3, 0))]);
        assert_eq!(links[1].as_ref().unwrap().calls, [Some((5, 0))]);
    }

    #[test]
    fn python_root_relative_packages_and_namespace_imports() {
        let links = resolve(
            &[
                (
                    "app.py",
                    "from pkg import start as begin\nimport pkg.work\nbegin()\npkg.work.run()\n",
                ),
                ("pkg/__init__.py", "def start(): pass\n"),
                (
                    "pkg/sub/client.py",
                    "from .. import work as w\nfrom ..work import run as f\nw.run()\nf()\n",
                ),
                ("pkg/work.py", "def run(): pass\n"),
            ],
            None,
        );
        assert_eq!(links[0].dependencies, BTreeSet::from([1, 3]));
        assert_eq!(links[0].symbols, BTreeSet::from([(1, 0)]));
        assert_eq!(links[0].calls, [Some((1, 0)), Some((3, 0))]);
        assert_eq!(links[2].calls, [Some((3, 0)), Some((3, 0))]);
    }

    #[test]
    fn missing_export_still_depends_on_file_but_shadowed_and_duplicate_calls_do_not_link() {
        let links = resolve(&[
            ("a.py", "from . import b\nfrom b import gone, dup, run\nfrom external import other\ndef here(): pass\ndef test(run):\n here()\n run()\n b.run()\n gone()\n dup()\n other()\n"),
            ("b.py", "def run(): pass\ndef dup(): pass\ndef dup(): pass\n"),
            ("c.py", "def gone(): pass\ndef other(): pass\n"),
            ("d.py", "from b import gone\ngone()\n"),
        ], None);
        assert_eq!(
            links[0].calls,
            [Some((0, 0)), None, Some((1, 0)), None, None, None]
        );
        assert_eq!(links[0].dependencies, BTreeSet::from([1]));
        assert_eq!(links[3].dependencies, BTreeSet::from([1]));
        assert!(links[3].symbols.is_empty());
        assert_eq!(links[3].calls, [None]);
    }

    #[test]
    fn es_relative_exports_index_and_emitted_extension() {
        let links = resolve(&[
            ("a/client.ts", "import go, { exposed as f, hidden } from '../lib'; import * as ns from './tools.js'; go(); f(); hidden(); ns.run();"),
            ("a/tools.ts", "export const run = () => 1;"),
            ("lib/index.js", "export default function start() {} function local() {} export {local as exposed}; function hidden() {}"),
        ], None);
        assert_eq!(
            links[0].calls,
            [Some((2, 0)), Some((2, 1)), None, Some((1, 0))]
        );
        assert_eq!(links[0].symbols, BTreeSet::from([(2, 0), (2, 1)]));
        assert_eq!(links[0].dependencies, BTreeSet::from([1, 2]));
    }

    #[test]
    fn ambiguous_external_escaping_and_dynamic_receivers_are_not_guesses() {
        let links = resolve(&[
            ("a.js", "import * as ns from './b.js'; import {run} from './b'; import {run as escape} from '../b.js'; import {run as ext} from 'b'; run(); escape(); ext(); make().ns.run();"),
            ("b.js", "export function run() {}"),
            ("b.ts", "export function run() {}"),
        ], None);
        assert!(links[0].calls.iter().all(Option::is_none));
        assert!(links[0].symbols.is_empty());
        assert_eq!(links[0].dependencies, BTreeSet::from([1]));
    }

    #[test]
    fn rust_module_tree_and_distinct_crate_roots() {
        let links = resolve(&[
            ("src/lib.rs", "mod tools; use crate::tools::run as invoke; pub fn entry() { invoke(); tools::run(); }"),
            ("src/main.rs", "fn main() { crate::tools::run(); }"),
            ("src/tools/mod.rs", "mod part; pub fn run() { self::part::go(); }"),
            ("src/tools/part.rs", "use super::run as r; pub fn go() { r(); super::run(); crate::entry(); }"),
        ], None);
        assert_eq!(links[0].calls, [Some((2, 0)), Some((2, 0))]);
        assert_eq!(links[0].symbols, BTreeSet::from([(2, 0)]));
        assert_eq!(links[1].calls, [None]);
        assert_eq!(links[2].calls, [Some((3, 0))]);
        assert_eq!(links[3].calls, [Some((2, 0)), Some((2, 0)), Some((0, 0))]);
        assert_eq!(links[3].dependencies, BTreeSet::from([0, 2]));
    }

    #[test]
    fn go_package_names_visibility_and_module_boundary() {
        let links = resolve(&[
            ("app.go", "package main\nimport \"example.org/p/lib\"\nimport x \"example.org/p/lib\"\nimport y \"example.org/plus/lib\"\nfunc main() { helper(); api.Run(); x.Run(); x.hidden(); y.Run() }\n"),
            ("helper.go", "package main\nfunc helper() {}\n"),
            ("lib/one.go", "package api\nfunc hidden() {}\n"),
            ("lib/two.go", "package api\nfunc Run() { hidden() }\n"),
        ], Some("example.org/p"));
        assert_eq!(
            links[0].calls,
            [Some((1, 0)), Some((3, 0)), Some((3, 0)), None, None]
        );
        assert_eq!(links[0].dependencies, BTreeSet::from([1, 2, 3]));
        assert_eq!(links[3].calls, [Some((2, 0))]);
    }

    #[test]
    fn go_nested_closures_are_not_package_functions() {
        let links = resolve(
            &[
                ("a.go", "package p\nfunc caller() { local(); shared() }\n"),
                (
                    "b.go",
                    "package p\nfunc shared() { local := func() {}; local() }\n",
                ),
            ],
            None,
        );
        assert_eq!(links[0].calls, [None, Some((1, 0))]);
    }
}
