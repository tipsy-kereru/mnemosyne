use super::*;
use std::borrow::Cow;
use std::collections::HashSet;

fn docstring<'a>(node: Node<'_>, src: &'a [u8]) -> Option<&'a str> {
    let first = node.child_by_field_name("body")?.child(0)?;
    let inner = first.child(0)?;
    if first.kind() != "expression_statement" || inner.kind() != "string" {
        return None;
    }
    let mut value = text(inner, src);
    for quote in ["\"\"\"", "'''"] {
        if let Some(body) = value
            .strip_prefix(quote)
            .and_then(|s| s.strip_suffix(quote))
        {
            value = body;
            break;
        }
    }
    let value = value.trim();
    (!value.is_empty()).then_some(value)
}

fn decorators(wrapper: Node<'_>, src: &[u8], extended: bool) -> Vec<String> {
    let mut names = Vec::new();
    let mut cursor = wrapper.walk();
    for child in wrapper.named_children(&mut cursor) {
        if child.kind() != "decorator" {
            continue;
        }
        let mut children = child.walk();
        for expr in child.named_children(&mut children) {
            let name = if extended {
                let target = expr.child_by_field_name("function").unwrap_or(expr);
                match target.kind() {
                    "identifier" => text(target, src),
                    "attribute" => field(target, "attribute", src).unwrap_or_default(),
                    _ => continue,
                }
            } else if matches!(expr.kind(), "identifier" | "attribute") {
                let raw = text(expr, src);
                let before_args = raw.split_once('(').map_or(raw, |(head, _)| head);
                before_args.rsplit('.').next().unwrap_or_default().trim()
            } else {
                continue;
            };
            if !name.is_empty() {
                names.push(name.to_owned());
            }
            break;
        }
    }
    names
}

fn properties(node: Node<'_>, src: &[u8], parent: Option<&str>, extended: bool) -> Properties {
    let mut props = Properties::default();
    let function = node.kind() == "function_definition";
    if function {
        let is_async = if extended {
            node.child(0).is_some_and(|first| first.kind() == "async")
        } else {
            // PythonExtractor looks for the substring in the first 30 Unicode characters.
            let raw = text(node, src);
            let end = raw.char_indices().nth(30).map_or(raw.len(), |(i, _)| i);
            raw[..end].contains("async")
        };
        props.is_async = Some(is_async);
    }
    if function || extended {
        if let Some(name) = parent.filter(|name| !name.is_empty()) {
            props.parent = Some(name.into());
        }
    }
    // The structural index must not persist literals in defaults, annotations or docs.
    if !extended {
        if function {
            props.extra.insert(
                "parameters".into(),
                field(node, "parameters", src).unwrap_or_default().into(),
            );
            props
                .extra
                .insert("return_type".into(), field(node, "return_type", src).into());
        } else {
            let mut bases = Vec::new();
            if let Some(args) = node.child_by_field_name("superclasses") {
                let mut cursor = args.walk();
                for base in args.named_children(&mut cursor) {
                    if matches!(base.kind(), "identifier" | "attribute" | "subscript") {
                        bases.push(Value::from(text(base, src)));
                    }
                }
            }
            props.extra.insert("bases".into(), Value::Array(bases));
        }
        if let Some(doc) = docstring(node, src) {
            props.extra.insert("docstring".into(), doc.into());
        }
    }
    props
}

fn imports<'a>(
    node: Node<'_>,
    src: &'a [u8],
    extended: bool,
    top_level: bool,
    seen: &mut HashSet<(Cow<'a, str>, Cow<'a, str>)>,
    out: &mut Vec<Import>,
    mut bindings: Option<&mut Bindings>,
) {
    let module = node.child_by_field_name("module_name");
    let local = module.is_some_and(|m| m.kind() == "relative_import");
    let mut push = |path: &'a str, name: &'a str, line: usize| {
        if seen.insert((path.into(), name.into())) {
            out.push(Import {
                module_path: path.to_owned(),
                imported_names: if name.is_empty() {
                    Vec::new()
                } else {
                    vec![name.to_owned()]
                },
                is_local: local,
                line_number: line + 1,
            });
        }
    };
    let from = match module {
        Some(m) if local && !extended => {
            // The legacy relative-import query captures the module only.
            push(text(m, src), "", m.start_position().row);
            return;
        }
        Some(m) => Some((text(m, src), m.start_position().row)),
        None if node.kind() == "future_import_statement" && extended => {
            Some(("__future__", node.start_position().row))
        }
        None if node.kind() == "import_statement" => None,
        None => return,
    };
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if Some(child) == module {
            continue;
        }
        let name = match child.kind() {
            "dotted_name" => text(child, src),
            "aliased_import" if extended => field(child, "name", src).unwrap_or_default(),
            "wildcard_import" if extended => "*",
            _ => continue,
        };
        let (path, line) = from.unwrap_or_else(|| (name, child.start_position().row));
        if let Some(b) = bindings.as_deref_mut() {
            // A dotted_name may contain line continuations and comments between identifiers.
            if [path, name]
                .iter()
                .any(|s| s.contains(['#', '\\', '\r', '\n']))
            {
                continue;
            }
            if node.kind() != "future_import_statement" {
                let alias = field(child, "alias", src).unwrap_or(name);
                if name == "*" {
                    b.import(node, path, None, "");
                } else {
                    if !top_level {
                        b.shadow(alias.split('.').next().unwrap_or(alias));
                    }
                    b.import(node, path, from.map(|_| name), alias);
                }
            }
        }
        push(path, name, line);
    }
}

fn callee(
    node: Node<'_>,
    src: &[u8],
    extended: bool,
    bindings: Option<&mut Bindings>,
) -> Option<(String, bool)> {
    let mut target = node.child_by_field_name("function")?;
    if !extended || target.kind() == "identifier" {
        let raw = text(target, src);
        return (!raw.is_empty()).then(|| (raw.to_owned(), raw.contains('.')));
    }
    // Keep only the static suffix of a dynamic receiver (factory(secret).obj.run).
    let mut parts = Vec::new();
    loop {
        match target.kind() {
            "attribute" => {
                parts.push(field(target, "attribute", src)?);
                target = target.child_by_field_name("object")?;
            }
            "parenthesized_expression" => target = target.named_child(0)?,
            _ => break,
        }
    }
    let method = !parts.is_empty();
    if target.kind() == "identifier" {
        parts.push(text(target, src));
    }
    if parts.is_empty() {
        return None;
    }
    parts.reverse();
    let name = parts.join(".");
    if target.kind() != "identifier" && name.contains('.') {
        if let Some(b) = bindings {
            b.shadow(&name);
        }
    }
    Some((name, method))
}

enum Frame<'tree, 'src> {
    Other,
    Module,
    ClassBody,
    Decorated(Node<'tree>),
    Call,
    Definition {
        parent: Option<&'src str>,
        caller: &'src str,
        index: usize,
        branches: usize,
    },
}

// Cache only complete top-level statements, where lexical and complexity state resets.
pub(super) const MIN_PREFIX: usize = 32 * 1024;
pub(super) enum Reuse<'a> {
    Warm(usize),
    Edit(usize, &'a mut Option<Box<Prefix>>),
}

pub(super) struct Prefix {
    end: usize,
    parsed: Parsed,
    bindings: Bindings,
}

impl Prefix {
    pub(super) fn warm(root: Node<'_>, src: &[u8]) -> Option<Box<Self>> {
        // No live file access during debounce: a read handle can block atomic saves.
        let mut cursor = root.walk();
        cursor.goto_first_child_for_byte(MIN_PREFIX - 1)?;
        let end = cursor.node().end_byte();
        let mut parsed = Parsed::default();
        let mut bindings = Bindings::default();
        extract(
            root,
            src,
            true,
            &mut parsed,
            Some(&mut bindings),
            Some(Reuse::Warm(end)),
        );
        Self::fits(end, &parsed, &bindings).then(|| {
            Box::new(Self {
                end,
                parsed,
                bindings,
            })
        })
    }

    pub(super) fn matches(&self, old: &Tree, new: &Tree, start: usize) -> bool {
        // Identical bytes can acquire a new enclosing statement. Conversely, a
        // rename can preserve syntax, so neither changed_ranges nor bytes alone suffice.
        let mut cursor = new.root_node().walk();
        self.end < start
            && cursor.goto_first_child_for_byte(self.end - 1).is_some()
            && cursor.node().end_byte() == self.end
            && old
                .changed_ranges(new)
                .next()
                .is_none_or(|r| self.end < r.start_byte)
    }

    pub(super) fn end(&self) -> usize {
        self.end
    }

    pub(super) fn items(&self) -> usize {
        self.parsed.entities.len() + self.parsed.calls.len() + self.parsed.imports.len()
    }

    // Bytes before `start` are unchanged. The rest can be parsed alone only when the
    // prefix line ends in a comment and the next statement cannot extend the prefix.
    pub(super) fn resumes(&self, src: &[u8], start: usize) -> bool {
        if self.end >= start || self.end > src.len() {
            return false;
        }
        let mut lines = src[self.end..].split(|&b| b == b'\n');
        let tail = lines.next().unwrap_or_default().trim_ascii();
        if !tail.is_empty() && tail[0] != b'#' {
            return false;
        }
        for line in lines {
            let text = line.trim_ascii();
            if text.is_empty() || text[0] == b'#' {
                continue;
            }
            let word = text
                .iter()
                .position(|&b| !(b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80))
                .map_or(text, |end| &text[..end]);
            return !line[0].is_ascii_whitespace()
                && text[0] != b'\\'
                && !matches!(word, b"else" | b"elif" | b"except" | b"finally");
        }
        true
    }

    fn fits(end: usize, parsed: &Parsed, bindings: &Bindings) -> bool {
        if end < MIN_PREFIX {
            return false;
        }
        // One long name can be repeated in thousands of calls, methods or imports.
        let repeated = parsed
            .calls
            .iter()
            .map(|c| c.caller_name.len())
            .sum::<usize>()
            + parsed
                .entities
                .iter()
                .filter_map(|s| s.properties.parent.as_ref())
                .map(|p| p.len())
                .sum::<usize>()
            + parsed
                .imports
                .iter()
                .map(|i| i.module_path.len())
                .sum::<usize>()
            + bindings
                .imports
                .iter()
                .map(|i| i.module.len())
                .sum::<usize>();
        repeated <= end.min(MAX_CACHED_SOURCE)
    }
}

pub(super) fn extract(
    root: Node<'_>,
    src: &[u8],
    extended: bool,
    out: &mut Parsed,
    mut bindings: Option<&mut Bindings>,
    reuse: Option<Reuse<'_>>,
) {
    let mut cursor = root.walk();
    let mut stack = Vec::new();
    let mut seen = HashSet::new();
    let mut capture = None;
    let mut stop = None;
    if let Some(mode) = reuse {
        match mode {
            Reuse::Warm(end) => stop = Some(end),
            Reuse::Edit(start, slot) if slot.is_none() => capture = Some((start, slot)),
            Reuse::Edit(start, slot) => {
                let prefix = slot.as_deref().unwrap();
                *out = prefix.parsed.clone();
                *bindings.as_deref_mut().unwrap() = prefix.bindings.clone();
                // Imports are deduplicated across the whole file, including this prefix.
                for import in &prefix.parsed.imports {
                    seen.insert((
                        Cow::Owned(import.module_path.clone()),
                        Cow::Owned(import.imported_names.first().cloned().unwrap_or_default()),
                    ));
                }
                let end = prefix.end;
                if cursor.goto_first_child_for_byte(end).is_none() {
                    return;
                }
                stack.push(Frame::Module);
                // Move the prefix to a repeated edit instead of re-extracting a long gap each time.
                if start.saturating_sub(end) >= MIN_PREFIX {
                    capture = Some((start, slot));
                }
            }
        }
    }
    let mut parent = None;
    let mut caller = "<module>";
    let mut calls_from = 0;
    let mut branches = 0;
    loop {
        let node = cursor.node();
        if stack.len() == 1 {
            if stop.is_some_and(|end| node.start_byte() >= end) {
                return;
            }
            if let Some((_, slot)) = capture.take_if(|(start, _)| node.end_byte() >= *start) {
                if let Some(previous) = node.prev_sibling() {
                    let end = previous.end_byte();
                    let bindings = bindings.as_deref().unwrap();
                    if Prefix::fits(end, out, bindings) {
                        *slot = Some(Box::new(Prefix {
                            end,
                            parsed: out.clone(),
                            bindings: bindings.clone(),
                        }));
                    }
                }
            }
        }
        // Only composite nodes contribute facts; skip kind and binding lookups for tokens.
        if !cursor.goto_first_child() {
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return;
                }
                if let Some(Frame::Definition {
                    parent: outer,
                    caller: owner,
                    index,
                    branches: start,
                }) = stack.pop()
                {
                    parent = outer;
                    caller = owner;
                    // Prefix counts include nested branches without rescanning any function body.
                    let entity = &mut out.entities[index];
                    if entity.kind == "function" {
                        entity.properties.complexity = Some(1 + branches - start);
                    }
                }
            }
            continue;
        }
        let mut frame = Frame::Other;
        let kind = node.kind();
        match kind {
            "module" => frame = Frame::Module,
            "block" => {
                if let Some(Frame::Definition { index, .. }) = stack.last() {
                    if out.entities[*index].kind == "class" {
                        frame = Frame::ClassBody;
                    }
                }
            }
            "decorated_definition" => frame = Frame::Decorated(node),
            "decorator" => calls_from = node.end_byte(),
            "function_definition" | "class_definition" => {
                let function = kind == "function_definition";
                let kind = if function { "function" } else { "class" };
                let name = field(node, "name", src);
                let mut props = properties(node, src, parent, extended);
                let decorated = if let Some(Frame::Decorated(wrapper)) = stack.last() {
                    props.decorators = Some(decorators(*wrapper, src, extended));
                    true
                } else {
                    false
                };
                frame = Frame::Definition {
                    parent,
                    caller,
                    index: out.entities.len(),
                    branches,
                };
                let entity_name = name.unwrap_or("<unknown>");
                if let Some(b) = bindings.as_deref_mut() {
                    // The cursor already knows the lexical parent. Node::parent walks from the root.
                    match stack
                        .iter()
                        .rev()
                        .find(|f| !matches!(f, Frame::Decorated(_)))
                    {
                        Some(Frame::Module) => b.export(entity_name, entity_name),
                        Some(Frame::ClassBody) => {}
                        _ => b.shadow(entity_name),
                    }
                }
                out.entities
                    .push(symbol(node, kind, entity_name, "python", props));
                parent = Some(entity_name);
                // Legacy decorated definitions walked the whole inner node in the outer caller.
                if extended || !decorated {
                    calls_from = node
                        .child_by_field_name("body")
                        .map_or(node.end_byte(), |body| body.start_byte());
                    if function {
                        caller = name.unwrap_or("<anonymous>");
                    }
                }
            }
            "if_statement" | "elif_clause" | "for_statement" | "while_statement"
            | "except_clause" | "with_statement" | "boolean_operator" | "ternary_expression" => {
                branches += 1;
                if let Some(b) = bindings.as_deref_mut() {
                    b.observe(node, kind, src);
                }
            }
            "import_statement" | "import_from_statement" | "future_import_statement" => {
                imports(
                    node,
                    src,
                    extended,
                    matches!(stack.last(), Some(Frame::Module)),
                    &mut seen,
                    &mut out.imports,
                    bindings.as_deref_mut(),
                );
            }
            // Legacy _walk_calls visits grandchildren, not direct call children, of a call.
            "call"
                if node.start_byte() >= calls_from
                    && (extended || !matches!(stack.last(), Some(Frame::Call))) =>
            {
                frame = Frame::Call;
                if let Some((callee_name, method)) =
                    callee(node, src, extended, bindings.as_deref_mut())
                {
                    out.calls.push(Call {
                        caller_name: caller.to_owned(),
                        callee_name,
                        callee_line: node.start_position().row + 1,
                        call_type: if method {
                            "method_call"
                        } else {
                            "function_call"
                        },
                    });
                }
            }
            _ => {
                if let Some(b) = bindings.as_deref_mut().filter(|_| node.is_named()) {
                    b.observe(node, kind, src);
                }
            }
        }
        stack.push(frame);
    }
}
