use super::*;

// Preorder, with pruning for subtrees (notably import clauses) already consumed.
fn walk<'t>(root: Node<'t>, mut visit: impl FnMut(Node<'t>, usize) -> bool) {
    let mut cursor = root.walk();
    let mut depth = 0;
    loop {
        let node = cursor.node();
        if node.is_named() && visit(node, depth) && cursor.goto_first_child() {
            depth += 1;
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
            depth -= 1;
        }
    }
}

fn go_type(node: Node<'_>) -> &'static str {
    match node.child_by_field_name("type").map(|t| t.kind()) {
        Some("interface_type") => "interface",
        Some("struct_type") => "struct",
        _ => "class",
    }
}

fn legacy(root: Node<'_>, src: &[u8], language: &'static str, out: &mut Parsed) {
    let (lang, fallback) = match language {
        "go" | "rust" => (language, "<unknown>"),
        _ => ("javascript", "<anonymous>"),
    };
    let params = |node| field(node, "parameters", src).unwrap_or("");
    walk(root, |node, _| {
        let mut emit = |node: Node<'_>, kind, fields: Value| {
            let name = field(node, "name", src).unwrap_or(fallback);
            let Value::Object(extra) = fields else {
                unreachable!()
            };
            let properties = Properties {
                extra,
                ..Properties::default()
            };
            out.entities
                .push(symbol(node, kind, name, lang, properties));
        };
        match node.kind() {
            "function_declaration" | "function_item" => {
                emit(node, "function", json!({"parameters": params(node)}));
            }
            "method_declaration" => emit(
                node,
                "function",
                json!({
                    "parameters": params(node), "receiver": field(node, "receiver", src)
                }),
            ),
            "class_declaration" => emit(
                node,
                "class",
                json!({"extends": field(node, "parent", src)}),
            ),
            "struct_item" | "enum_item" | "trait_item" => {
                emit(
                    node,
                    "class",
                    json!({"kind": node.kind().trim_end_matches("_item")}),
                );
            }
            "type_declaration" => {
                for spec in node.named_children(&mut node.walk()) {
                    if spec.kind() == "type_spec" {
                        emit(spec, "class", json!({"kind": go_type(spec)}));
                    }
                }
            }
            // The Python walker emits impl methods up front and again on descent.
            "impl_item" => {
                if let Some(body) = node.child_by_field_name("body") {
                    for item in body.named_children(&mut body.walk()) {
                        if item.kind() == "function_item" {
                            emit(item, "function", json!({"parameters": params(item)}));
                        }
                    }
                }
            }
            "lexical_declaration" => {
                for var in node.named_children(&mut node.walk()) {
                    if var.kind() == "variable_declarator"
                        && matches!(
                            var.child_by_field_name("value").map(|v| v.kind()),
                            Some("arrow_function" | "function_expression")
                        )
                    {
                        if let Some(name) = var.child_by_field_name("name") {
                            out.entities.push(symbol(
                                name,
                                "function",
                                text(name, src),
                                lang,
                                Properties::default(),
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
        true
    });
}

// Never copy a whole expression into the index: even a method's receiver can
// contain arguments, comments, computed keys or literal data.
fn identifier<'a>(node: Node<'_>, src: &'a [u8]) -> Option<&'a str> {
    match node.kind() {
        "identifier"
        | "type_identifier"
        | "property_identifier"
        | "private_property_identifier"
        | "field_identifier"
        | "package_identifier"
        | "this"
        | "self"
        | "super"
        | "crate"
        | "primitive_type"
        | "default" => Some(text(node, src)),
        _ => None,
    }
}

fn type_name<'a>(mut node: Node<'_>, src: &'a [u8]) -> Option<&'a str> {
    loop {
        node = match node.kind() {
            "parameter_list" => node.named_child(0)?,
            "pointer_type" | "reference_type" | "generic_type" | "parameter_declaration" => node
                .child_by_field_name("type")
                .or_else(|| node.named_child(0))?,
            "scoped_type_identifier" | "scoped_identifier" => node.child_by_field_name("name")?,
            _ => return identifier(node, src),
        };
    }
}

fn declaration<'a>(node: Node<'_>, src: &'a [u8]) -> Option<(&'static str, &'a str)> {
    let mut key = "name";
    let kind = match node.kind() {
        "function_declaration"
        | "generator_function_declaration"
        | "function_signature"
        | "function_item"
        | "function_signature_item" => "function",
        "method_definition"
        | "method_signature"
        | "abstract_method_signature"
        | "method_declaration"
        | "method_elem" => "method",
        "class_declaration" | "abstract_class_declaration" => "class",
        "interface_declaration" => "interface",
        "type_spec" => go_type(node),
        "type_alias" | "type_alias_declaration" | "type_item" => "type",
        "struct_item" => "struct",
        "trait_item" => "trait",
        "enum_item" | "enum_declaration" => "enum",
        "variable_declarator"
        | "field_definition"
        | "public_field_definition"
        | "pair"
        | "export_statement"
        | "let_declaration"
        | "var_spec"
        | "short_var_declaration" => {
            key = match node.kind() {
                "field_definition" => "property",
                "pair" => "key",
                "let_declaration" => "pattern",
                "short_var_declaration" => "left",
                _ => "name",
            };
            let mut value =
                node.child_by_field_name(if key == "left" { "right" } else { "value" })?;
            while matches!(
                value.kind(),
                "parenthesized_expression"
                    | "as_expression"
                    | "satisfies_expression"
                    | "expression_list"
            ) {
                value = value.named_child(0)?;
            }
            let kind = match value.kind() {
                "arrow_function"
                | "function_expression"
                | "generator_function"
                | "closure_expression"
                | "func_literal" => {
                    if matches!(
                        node.kind(),
                        "field_definition" | "public_field_definition" | "pair"
                    ) {
                        "method"
                    } else {
                        "function"
                    }
                }
                "class" => "class",
                "object" => "object",
                _ => return None,
            };
            if node.kind() == "export_statement" {
                let name = value
                    .child_by_field_name("name")
                    .and_then(|n| identifier(n, src));
                return Some((kind, name.unwrap_or("default")));
            }
            kind
        }
        _ => return None,
    };
    let mut name = node.child_by_field_name(key)?;
    if name.kind() == "expression_list" {
        name = name.named_child(0)?;
    }
    Some((kind, identifier(name, src)?))
}

fn qualified(
    mut node: Node<'_>,
    src: &[u8],
    bindings: Option<&mut Bindings>,
) -> Option<(String, bool)> {
    let mut suffix = Vec::new();
    let mut member = false;
    let mut name = loop {
        let (base, key, sep) = match node.kind() {
            "member_expression" => ("object", "property", "."),
            "selector_expression" => ("operand", "field", "."),
            "field_expression" => ("value", "field", "."),
            "scoped_identifier" => ("path", "name", "::"),
            "generic_function" | "generic_type" => {
                node = node.child_by_field_name(if node.kind() == "generic_type" {
                    "type"
                } else {
                    "function"
                })?;
                continue;
            }
            "parenthesized_expression" | "non_null_expression" => {
                node = node.named_child(0)?;
                continue;
            }
            _ => break identifier(node, src).unwrap_or("").to_owned(),
        };
        member |= sep == ".";
        suffix.push((sep, identifier(node.child_by_field_name(key)?, src)?));
        let Some(parent) = node.child_by_field_name(base) else {
            break String::new();
        };
        node = parent;
    };
    let dynamic = name.is_empty() && node.kind() != "scoped_identifier";
    for (sep, part) in suffix.into_iter().rev() {
        if !name.is_empty() {
            name.push_str(sep);
        }
        name.push_str(part);
    }
    // A bare method suffix is already excluded by call_type.
    if dynamic && name.contains(['.', ':']) {
        if let Some(b) = bindings {
            b.shadow(&name);
        }
    }
    (!name.is_empty()).then_some((name, member))
}

fn dependency(node: Node<'_>, module_path: String, imported_names: Vec<String>, out: &mut Parsed) {
    let is_local = module_path.starts_with('.')
        || matches!(
            module_path.split("::").next(),
            Some("crate" | "self" | "super")
        );
    out.imports.push(Import {
        module_path,
        imported_names,
        is_local,
        line_number: node.start_position().row + 1,
    });
}

fn import(node: Node<'_>, src: &[u8], out: &mut Parsed, mut bindings: Option<&mut Bindings>) {
    let path = match node.kind() {
        "import_spec" => node.child_by_field_name("path"),
        "call_expression" => node
            .child_by_field_name("arguments")
            .and_then(|a| a.named_child(0)),
        _ => node.child_by_field_name("source"),
    };
    let Some(path) = path.filter(|p| {
        matches!(
            p.kind(),
            "string" | "interpreted_string_literal" | "raw_string_literal"
        )
    }) else {
        return;
    };
    let raw = text(path, src);
    let mut module = &raw[1..raw.len() - 1];
    if bindings.is_some() {
        module = module.split(['?', '#']).next().unwrap_or_default();
        if module.trim().is_empty()
            || module.contains("://")
            || module.starts_with("data:")
            || module.contains(char::is_control)
        {
            return;
        }
    }
    let mut names = Vec::new();
    let before = bindings.as_ref().map_or(0, |b| b.imports.len());
    match node.kind() {
        "import_spec" => {
            let alias = field(node, "name", src).unwrap_or("");
            if !alias.is_empty() {
                names.push(alias.to_owned());
            }
            if let Some(b) = bindings.as_deref_mut() {
                b.import(node, module, None, alias);
            }
        }
        "call_expression" => {}
        _ => {
            let type_only = bindings.is_some() && bindings::token(node, "type");
            walk(node, |item, _| {
                match item.kind() {
                    "import_statement"
                    | "import_require_clause"
                    | "export_statement"
                    | "import_clause"
                    | "named_imports"
                    | "namespace_import"
                    | "export_clause" => return true,
                    "import_specifier" | "export_specifier" => {
                        if let Some(name) = item
                            .child_by_field_name("name")
                            .and_then(|n| identifier(n, src))
                        {
                            names.push(name.to_owned());
                            if let Some(b) = bindings
                                .as_deref_mut()
                                .filter(|_| !type_only && !bindings::token(item, "type"))
                            {
                                let alias = if item.kind() == "export_specifier" {
                                    ""
                                } else {
                                    field(item, "alias", src).unwrap_or(name)
                                };
                                b.import(node, module, Some(name), alias);
                            }
                        }
                    }
                    "identifier" => {
                        let alias = text(item, src);
                        names.push(alias.to_owned());
                        if let Some(b) = bindings.as_deref_mut().filter(|_| !type_only) {
                            let default =
                                item.parent().is_some_and(|p| p.kind() == "import_clause");
                            b.import(node, module, default.then_some("default"), alias);
                        }
                    }
                    _ => {}
                }
                false
            });
        }
    }
    if let Some(b) = bindings.filter(|b| b.imports.len() == before) {
        b.import(node, module, None, "");
    }
    dependency(node, module.to_owned(), names, out);
}

fn rust_use(node: Node<'_>, src: &[u8], out: &mut Parsed, mut bindings: Option<&mut Bindings>) {
    let Some(arg) = node.child_by_field_name("argument") else {
        return;
    };
    let nested = bindings.is_some() && !node.parent().is_some_and(|p| p.kind() == "source_file");
    let public = bindings.is_some() && !nested && bindings::token(node, "visibility_modifier");
    let mut stack = vec![(arg, 0)];
    let mut path = String::new();
    while let Some((item, len)) = stack.pop() {
        path.truncate(len);
        match item.kind() {
            "use_list" => {
                let start = stack.len();
                stack.extend(
                    item.named_children(&mut item.walk())
                        .map(|child| (child, len)),
                );
                stack[start..].reverse();
            }
            "scoped_use_list" => {
                if let Some((prefix, _)) = item
                    .child_by_field_name("path")
                    .and_then(|p| qualified(p, src, None))
                {
                    path.push_str(&prefix);
                    path.push_str("::");
                }
                if let Some(list) = item.child_by_field_name("list") {
                    stack.push((list, path.len()));
                }
            }
            "use_as_clause" => {
                if let Some(target) = item.child_by_field_name("path") {
                    stack.push((target, len));
                }
            }
            _ => {
                if item.kind() == "use_wildcard" {
                    if let Some((prefix, _)) =
                        item.named_child(0).and_then(|p| qualified(p, src, None))
                    {
                        path.push_str(&prefix);
                        path.push_str("::");
                    }
                    path.push('*');
                } else if item.kind() == "self" && len > 0 {
                    if let Some(b) = bindings.as_deref_mut() {
                        let module = &path[..len - 2];
                        let alias = item
                            .parent()
                            .filter(|p| p.kind() == "use_as_clause")
                            .and_then(|p| field(p, "alias", src))
                            .unwrap_or_else(|| module.rsplit("::").next().unwrap_or(""));
                        if nested {
                            b.shadow(alias);
                        }
                        b.import(node, module, None, alias);
                    }
                    dependency(node, path[..len - 2].to_owned(), Vec::new(), out);
                    continue;
                } else if let Some((tail, _)) = qualified(item, src, None) {
                    path.push_str(&tail);
                } else {
                    continue;
                }
                if let Some(b) = bindings.as_deref_mut() {
                    let (module, name, local) = match (item.kind(), path.rsplit_once("::")) {
                        ("use_wildcard", Some((prefix, _))) => (prefix, None, ""),
                        (_, None) => (path.as_str(), None, path.as_str()),
                        (_, Some((prefix, name))) => (prefix, Some(name), name),
                    };
                    let alias = item
                        .parent()
                        .filter(|p| p.kind() == "use_as_clause")
                        .and_then(|p| field(p, "alias", src))
                        .unwrap_or(local);
                    if nested {
                        b.shadow(alias);
                    } else if public && !alias.is_empty() && alias != "_" {
                        b.export(alias, alias);
                    }
                    b.import(node, module, name, alias);
                }
                let module = if stack.is_empty() {
                    std::mem::take(&mut path)
                } else {
                    path.clone()
                };
                dependency(node, module, Vec::new(), out);
            }
        }
    }
}

pub(super) fn extract(
    root: Node<'_>,
    src: &[u8],
    language: &'static str,
    extended: bool,
    out: &mut Parsed,
    mut bindings: Option<&mut Bindings>,
) {
    if !extended {
        return legacy(root, src, language, out);
    }
    let mut scopes = Vec::new();
    walk(root, |node, depth| {
        while scopes.last().is_some_and(|&(d, _, _)| d >= depth) {
            scopes.pop();
        }
        let (_, caller, owner) = scopes.last().copied().unwrap_or((0, "<module>", None));
        match node.kind() {
            "import_statement" | "import_spec" | "import_require_clause" | "export_statement"
                if node.kind() != "export_statement"
                    || node.child_by_field_name("source").is_some() =>
            {
                import(node, src, out, bindings.as_deref_mut());
                return node.kind() == "import_statement"
                    && node.child_by_field_name("source").is_none();
            }
            "use_declaration" => {
                rust_use(node, src, out, bindings.as_deref_mut());
                return false;
            }
            "call_expression" | "new_expression" => {
                let key = if node.kind() == "new_expression" {
                    "constructor"
                } else {
                    "function"
                };
                if let Some(target) = node.child_by_field_name(key) {
                    if target.kind() == "import" {
                        import(node, src, out, bindings.as_deref_mut());
                    } else if let Some((callee_name, member)) =
                        qualified(target, src, bindings.as_deref_mut())
                    {
                        out.calls.push(Call {
                            caller_name: caller.to_owned(),
                            callee_name,
                            callee_line: node.start_position().row + 1,
                            call_type: if member {
                                "method_call"
                            } else {
                                "function_call"
                            },
                        });
                    }
                }
            }
            "impl_item" => {
                let parent = node
                    .child_by_field_name("type")
                    .and_then(|t| type_name(t, src));
                scopes.push((depth, caller, parent));
            }
            _ => {
                let Some((kind, name)) = declaration(node, src) else {
                    if let Some(b) = bindings.as_deref_mut() {
                        b.observe(node, src);
                    }
                    return true;
                };
                if let Some(b) = bindings.as_deref_mut() {
                    if kind == "object" {
                        b.shadow(name);
                    } else {
                        b.definition(node, name, language);
                    }
                }
                if kind == "object" {
                    scopes.push((depth, caller, Some(name)));
                    return true;
                }
                let mut props = Properties::default();
                let category = if matches!(kind, "method" | "function") {
                    let parent = if node.kind() == "method_declaration" {
                        node.child_by_field_name("receiver")
                            .and_then(|r| type_name(r, src))
                    } else {
                        owner
                    };
                    props.parent = parent.map(Into::into);
                    scopes.push((depth, name, None));
                    "function"
                } else {
                    scopes.push((depth, caller, Some(name)));
                    props.kind = Some(kind.into());
                    "class"
                };
                out.entities
                    .push(symbol(node, category, name, language, props));
            }
        }
        true
    });
}
