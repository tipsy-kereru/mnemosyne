//! Project-only facts. Keep names, never syntax snippets or expression values.
use super::*;
use std::collections::BTreeSet;

#[derive(Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct Bindings {
    pub imports: Vec<Binding>,
    pub exports: Vec<(String, String)>,
    pub shadowed: BTreeSet<String>,
    pub package: Option<String>,
}

#[derive(Serialize, Deserialize, PartialEq)]
pub(crate) struct Binding {
    pub module: String,
    pub name: Option<String>,
    pub alias: String,
    pub line: usize,
}

pub(super) fn token(node: Node<'_>, kind: &str) -> bool {
    node.children(&mut node.walk())
        .any(|child| child.kind() == kind)
}

impl Bindings {
    pub(super) fn import(&mut self, node: Node<'_>, module: &str, name: Option<&str>, alias: &str) {
        self.imports.push(Binding {
            module: module.to_owned(),
            name: name.map(str::to_owned),
            alias: alias.to_owned(),
            line: node.start_position().row + 1,
        });
    }

    pub(super) fn export(&mut self, public: &str, local: &str) {
        self.exports.push((public.to_owned(), local.to_owned()));
    }

    pub(super) fn shadow(&mut self, name: &str) {
        if !name.is_empty() && !self.shadowed.contains(name) {
            self.shadowed.insert(name.to_owned());
        }
    }

    // A file-wide veto is deliberately conservative: we don't claim lexical scope resolution.
    pub(super) fn definition(&mut self, node: Node<'_>, name: &str, language: &str) {
        if matches!(
            node.kind(),
            "method_declaration"
                | "method_definition"
                | "method_signature"
                | "abstract_method_signature"
                | "method_elem"
                | "field_definition"
                | "public_field_definition"
                | "pair"
        ) {
            return;
        }
        let mut outer = node;
        while let Some(parent) = outer.parent() {
            match parent.kind() {
                "decorated_definition"
                | "lexical_declaration"
                | "variable_declaration"
                | "export_statement"
                | "type_declaration"
                | "var_declaration"
                | "var_spec_list" => outer = parent,
                "module" | "program" | "source_file" => break,
                "declaration_list"
                    if parent
                        .parent()
                        .is_some_and(|p| matches!(p.kind(), "impl_item" | "trait_item")) =>
                {
                    return
                }
                "block"
                    if parent
                        .parent()
                        .is_some_and(|p| p.kind() == "class_definition") =>
                {
                    return
                }
                _ => {
                    self.shadow(name);
                    return;
                }
            }
        }
        match language {
            "python" => self.export(name, name),
            "go" if name.starts_with(char::is_uppercase) => self.export(name, name),
            "rust"
                if node
                    .named_children(&mut node.walk())
                    .any(|n| n.kind() == "visibility_modifier" && !token(n, "self")) =>
            {
                self.export(name, name)
            }
            _ if outer.kind() == "export_statement" && !token(outer, "type") => {
                self.export(
                    if token(outer, "default") {
                        "default"
                    } else {
                        name
                    },
                    name,
                );
            }
            _ => {}
        }
    }

    pub(super) fn observe(&mut self, node: Node<'_>, src: &[u8]) {
        let field_name = match node.kind() {
            "package_clause" => {
                self.package = node
                    .named_children(&mut node.walk())
                    .find(|n| n.kind() == "package_identifier")
                    .map(|n| text(n, src).to_owned());
                return;
            }
            "mod_item" => {
                if let Some(name) = field(node, "name", src) {
                    if node.child_by_field_name("body").is_none()
                        && node.parent().is_some_and(|p| p.kind() == "source_file")
                        && !custom_path(node, src)
                    {
                        self.imports.push(Binding {
                            module: format!("self::{name}"),
                            name: None,
                            alias: name.to_owned(),
                            line: node.start_position().row + 1,
                        });
                    } else {
                        self.shadow(name);
                    }
                }
                return;
            }
            "export_statement" => {
                if let Some(value) = node
                    .child_by_field_name("value")
                    .filter(|v| v.kind() == "identifier")
                {
                    if token(node, "default") {
                        self.export("default", text(value, src));
                    }
                }
                return;
            }
            "export_specifier" => {
                if !token(node, "type")
                    && !node
                        .parent()
                        .and_then(|p| p.parent())
                        .is_some_and(|p| token(p, "type"))
                {
                    if let Some(name) = node
                        .child_by_field_name("name")
                        .filter(|n| n.kind() == "identifier")
                    {
                        let alias = node.child_by_field_name("alias").unwrap_or(name);
                        if matches!(alias.kind(), "identifier" | "default") {
                            self.export(text(alias, src), text(name, src));
                        }
                    }
                }
                return;
            }
            "parameters" | "lambda_parameters" | "formal_parameters" | "closure_parameters"
            | "delete_statement" => {
                self.pattern(node, src);
                return;
            }
            "as_pattern" | "except_clause" | "type_switch_statement" => "alias",
            "function_expression" | "generator_function"
                if node
                    .parent()
                    .is_some_and(|p| p.kind() == "export_statement") =>
            {
                return
            }
            "named_expression"
            | "variable_declarator"
            | "function_expression"
            | "generator_function"
            | "const_spec"
            | "var_spec"
            | "parameter_declaration"
            | "variadic_parameter_declaration"
            | "static_item"
            | "const_item" => "name",
            "arrow_function" | "catch_clause" => "parameter",
            "let_declaration" | "let_condition" | "for_expression" | "match_arm" => "pattern",
            "assignment"
            | "augmented_assignment"
            | "for_in_clause"
            | "for_statement"
            | "for_in_statement"
            | "assignment_expression"
            | "augmented_assignment_expression"
            | "compound_assignment_expr"
            | "short_var_declaration"
            | "assignment_statement"
            | "range_clause"
            | "receive_statement" => "left",
            "case_pattern" => {
                if let Some(n) = node
                    .named_child(0)
                    .filter(|n| n.kind() == "dotted_name" && n.named_child_count() == 1)
                {
                    self.shadow(text(n, src));
                }
                return;
            }
            _ => return,
        };
        for target in node.children_by_field_name(field_name, &mut node.walk()) {
            self.pattern(target, src);
        }
    }

    // Descend binding patterns, not the expressions in defaults, annotations or computed keys.
    fn pattern(&mut self, root: Node<'_>, src: &[u8]) {
        other::walk(root, |node, depth| {
            if depth > 0 {
                let parent = node.parent().unwrap();
                let key = match parent.kind() {
                    "default_parameter" | "typed_default_parameter" => "name",
                    "required_parameter" | "optional_parameter" | "parameter" => {
                        if parent.child_by_field_name("pattern").is_some() {
                            "pattern"
                        } else {
                            "name"
                        }
                    }
                    "assignment_pattern" | "object_assignment_pattern" => "left",
                    "pair_pattern" => "value",
                    "attribute" | "member_expression" | "subscript_expression" => "object",
                    "subscript" | "field_expression" => "value",
                    _ => "",
                };
                if !key.is_empty() && parent.child_by_field_name(key) != Some(node) {
                    return false;
                }
            }
            match node.kind() {
                "identifier"
                | "shorthand_property_identifier_pattern"
                | "shorthand_field_identifier" => self.shadow(text(node, src)),
                "default_parameter"
                | "typed_default_parameter"
                | "required_parameter"
                | "optional_parameter"
                | "parameter"
                | "assignment_pattern"
                | "object_assignment_pattern"
                | "pair_pattern"
                | "attribute"
                | "member_expression"
                | "subscript_expression"
                | "subscript"
                | "field_expression"
                | "parameters"
                | "lambda_parameters"
                | "closure_parameters"
                | "formal_parameters"
                | "typed_parameter"
                | "pattern_list"
                | "expression_list"
                | "parenthesized_expression"
                | "delete_statement"
                | "as_pattern_target"
                | "tuple_pattern"
                | "list_pattern"
                | "list_splat_pattern"
                | "dictionary_splat_pattern"
                | "rest_pattern"
                | "object_pattern"
                | "array_pattern"
                | "mut_pattern"
                | "reference_pattern"
                | "ref_pattern"
                | "slice_pattern"
                | "tuple_struct_pattern"
                | "struct_pattern"
                | "field_pattern"
                | "match_pattern"
                | "or_pattern"
                | "captured_pattern" => return true,
                _ => {}
            }
            false
        });
    }
}

// An explicit #[path] invalidates Rust's conventional filename lookup.
fn custom_path(node: Node<'_>, src: &[u8]) -> bool {
    let mut prev = node.prev_named_sibling();
    while let Some(item) = prev {
        match item.kind() {
            "attribute_item" => {
                if item
                    .named_child(0)
                    .and_then(|a| a.named_child(0))
                    .is_some_and(|n| matches!(text(n, src), "path" | "cfg_attr"))
                {
                    return true;
                }
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        prev = item.prev_named_sibling();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn imports(b: &Bindings) -> Vec<(&str, Option<&str>, &str)> {
        b.imports
            .iter()
            .map(|i| (i.module.as_str(), i.name.as_deref(), i.alias.as_str()))
            .collect()
    }

    #[test]
    fn python_relative_imports_rebindings_and_sanitized_cache() {
        let (parsed, b) = parse_project(
            "python",
            br#"from . import helpers as h
from ..tools import run as start, stop
import pkg.api, pkg.core as core
def entry(stop: int = "private-default"):
    """private-doc"""
    h.run()
    pkg.api.start()
    start, other = factory("private-arg")
    factory().core.run()
"#,
        )
        .unwrap();
        assert_eq!(
            imports(&b),
            [
                (".", Some("helpers"), "h"),
                ("..tools", Some("run"), "start"),
                ("..tools", Some("stop"), "stop"),
                ("pkg.api", None, "pkg.api"),
                ("pkg.core", None, "core"),
            ]
        );
        assert_eq!(b.exports, [("entry".into(), "entry".into())]);
        assert!(b.shadowed.contains("start") && b.shadowed.contains("stop"));
        assert!(b.shadowed.contains("core.run") && !b.shadowed.contains("h"));
        assert_eq!(parsed.calls[1].callee_name, "pkg.api.start");
        let cache = serde_json::to_string(&(parsed, b)).unwrap();
        assert!(!cache.contains("private-"));
        let loaded: (Parsed, Bindings) = serde_json::from_str(&cache).unwrap();
        assert_eq!(loaded.0.entities[0].language, "python");
        assert_eq!(loaded.0.calls[0].call_type, "method_call");
        assert_eq!(loaded.1.imports[1].alias, "start");
    }

    #[test]
    fn es_exports_and_imports_are_not_implicit_locals() {
        let (parsed, b) = parse_project(
            "typescript",
            br#"import task, {run as go, type Context} from './api';
import * as lib from './lib?token=private-token';
export {run as again} from './other';
export const execute = (go: Context) => lib.run(go);
function internal() { return task(); }
export {internal as perform};
export default internal;
"#,
        )
        .unwrap();
        assert_eq!(
            imports(&b),
            [
                ("./api", Some("default"), "task"),
                ("./api", Some("run"), "go"),
                ("./lib", None, "lib"),
                ("./other", Some("run"), ""),
            ]
        );
        assert_eq!(
            b.exports,
            [
                ("execute".into(), "execute".into()),
                ("perform".into(), "internal".into()),
                ("default".into(), "internal".into()),
            ]
        );
        assert!(b.shadowed.contains("go") && !b.shadowed.contains("lib"));
        assert_eq!(parsed.calls[0].callee_name, "lib.run");
        assert!(!serde_json::to_string(&(parsed, b))
            .unwrap()
            .contains("private-token"));
        let (_, b) = parse_project(
            "javascript",
            b"export default function work({key: local}) { local(); }",
        )
        .unwrap();
        assert_eq!(b.exports, [("default".into(), "work".into())]);
        assert!(b.shadowed.contains("local") && !b.shadowed.contains("key"));
    }

    #[test]
    fn rust_group_self_does_not_consume_sibling_prefix() {
        let (parsed, b) = parse_project(
            "rust",
            br#"mod util;
#[path = "private.rs"] mod redirected;
use crate::util::{self as u, run as start, sub::{task, finish as end}};
pub(crate) fn entry() { crate::util::run(); u::run(); start(); }
fn local(start: fn()) { start(); }
"#,
        )
        .unwrap();
        assert_eq!(
            imports(&b),
            [
                ("self::util", None, "util"),
                ("crate::util", None, "u"),
                ("crate::util", Some("run"), "start"),
                ("crate::util::sub", Some("task"), "task"),
                ("crate::util::sub", Some("finish"), "end"),
            ]
        );
        assert_eq!(b.exports, [("entry".into(), "entry".into())]);
        assert!(b.shadowed.contains("start") && b.shadowed.contains("redirected"));
        assert_eq!(parsed.calls[0].callee_name, "crate::util::run");
        assert_eq!(parsed.calls[1].callee_name, "u::run");
    }

    #[test]
    fn go_package_implicit_and_explicit_aliases() {
        let (parsed, b) = parse_project(
            "go",
            br#"package cli
import (
    "example.org/p/api"
    worker `example.org/p/helpers`
    _ "example.org/p/init"
)
func Start() { worker.Run() }
func hidden(a, worker int) {}
"#,
        )
        .unwrap();
        assert_eq!(b.package.as_deref(), Some("cli"));
        assert_eq!(
            imports(&b),
            [
                ("example.org/p/api", None, ""),
                ("example.org/p/helpers", None, "worker"),
                ("example.org/p/init", None, "_"),
            ]
        );
        assert_eq!(b.exports, [("Start".into(), "Start".into())]);
        assert!(b.shadowed.contains("a") && b.shadowed.contains("worker"));
        assert_eq!(parsed.calls[0].callee_name, "worker.Run");
    }
}
