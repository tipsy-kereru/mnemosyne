//! Offline text rules and an explicitly selected, one-request-per-process model.
use super::*;
use crate::Result;
use indexmap::IndexMap;
use regex::Regex;
use std::{borrow::Cow, sync::LazyLock};

pub(super) mod model;

#[derive(serde::Serialize)]
#[serde(untagged)]
pub(super) enum Model<'a> {
    Command(&'a str),
    Local { base: String, name: String },
}

impl<'a> Model<'a> {
    pub(super) fn configured(command: Option<&'a str>) -> Option<Self> {
        command.map(Self::Command).or_else(|| {
            answer::local::endpoint().map(|base| Self::Local {
                base,
                name: std::env::var("MNEMOSYNE_LLM_MODEL").unwrap_or_default(),
            })
        })
    }
}

pub(super) fn text(content: &str, domain: &str, model: Option<&Model>) -> Result<Value> {
    let hint = match domain {
        "coding" => "function, class, module, api, bug, feature, test, dependency",
        "daily" => "task, person, place, event, habit, preference, note",
        "legal" => "statute, clause, case, party, obligation, deadline, contract",
        _ => return Err("expected daily, legal or coding domain".into()),
    };
    let mut graph = Graph::default();
    if !content.trim().is_empty() {
        // Secrets can straddle chunk boundaries.
        let content = document::redact(Cow::Borrowed(content));
        let mut headings = Vec::new();
        for chunk in chunks(&content) {
            if let Some(provider) = model {
                model::extract(&mut graph, provider, domain, hint, chunk)?;
            } else {
                graph.rules(chunk, domain, &mut headings);
            }
        }
    }
    graph.finish()
}

// Match document_chunks in the host-sqlite adapter; never split UTF-8 bytes.
fn chunks(mut text: &str) -> impl Iterator<Item = &str> {
    const SIZE: usize = 3000;
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let Some((end, _)) = text.char_indices().nth(SIZE) else {
            let tail = std::mem::take(&mut text);
            return (!tail.trim().is_empty()).then_some(tail);
        };
        let window = &text[..end];
        let at = window
            .rfind("\n\n")
            .filter(|&i| window[..i].chars().count() >= SIZE / 2)
            .or_else(|| window.rfind('\n'))
            .filter(|&i| i > 0)
            .unwrap_or(end);
        let (chunk, rest) = text.split_at(at);
        text = rest;
        Some(chunk)
    })
}

#[derive(Default)]
struct Graph {
    entities: IndexMap<String, Value>,
    relations: IndexMap<String, Value>,
}

impl Graph {
    fn finish(self) -> Result<Value> {
        // A model may mention an endpoint defined in another chunk, but never
        // resolve arbitrary IDs against another source or scope in the database.
        for edge in self.relations.values() {
            for key in ["source_id", "target_id"] {
                if !self.entities.contains_key(edge[key].as_str().unwrap()) {
                    return Err("extraction relation references an unknown entity".into());
                }
            }
        }
        Ok(Value::Object(
            [
                (
                    "entities".into(),
                    Value::Array(self.entities.into_values().collect()),
                ),
                (
                    "relations".into(),
                    Value::Array(self.relations.into_values().collect()),
                ),
            ]
            .into_iter()
            .collect(),
        ))
    }

    fn entity(&mut self, kind: &str, name: &str) -> String {
        let id = format!("{kind}_{}", &sha256(name)[..24]);
        if !self.entities.contains_key(&id) {
            self.entities.insert(
                id.clone(),
                json!({"id":id, "type":kind, "name":name, "properties":{}}),
            );
        }
        id
    }

    fn edge(&mut self, from: &str, kind: &str, to: &str, properties: Value) {
        let id = format!("{from}__{kind}__{to}");
        self.relations.entry(id.clone()).or_insert_with(|| json!({
            "id":id, "source_id":from, "target_id":to, "relation_type":kind, "properties":properties
        }));
    }

    fn rules(&mut self, chunk: &str, domain: &str, headings: &mut Vec<(usize, String)>) {
        static DECL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"^(?:(?:pub|export|default|async|unsafe)\s+)*(def|fn|func|function|class|struct|enum|trait|interface|mod|import|from|use|package)\s+([\w.:/]+)"
        ).unwrap()
        });
        static TASK: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)^(?:[-*+]\s+\[[ x]\]|todo:|task:)\s*(.+)$").unwrap());
        static CLAUSE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)^(?:article|section|clause|§|제\s*\d+\s*조)\s*\w+").unwrap()
        });
        static OBLIGATION: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)^(.+?)\s+(?:shall|must|is required to)\s+(.+)$").unwrap()
        });
        for line in chunk.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let title = line.trim_start_matches('#');
            let level = line.len() - title.len();
            if (1..=6).contains(&level)
                && title.starts_with(char::is_whitespace)
                && !title.trim().is_empty()
            {
                while headings.last().is_some_and(|(n, _)| *n >= level) {
                    headings.pop();
                }
                let id = self.entity("section", title.trim());
                if let Some((_, parent)) = headings.last() {
                    self.edge(parent, "contains", &id, json!({}));
                }
                headings.push((level, id));
                continue;
            }
            if line.starts_with("```") || line.starts_with("~~~") || line == "---" {
                continue;
            }
            let id = if let Some(task) = TASK.captures(line) {
                self.entity("task", task[1].trim())
            } else if domain == "legal" {
                if let Some(obligation) = OBLIGATION.captures(line) {
                    let party = self.entity("party", obligation[1].trim());
                    let duty = self.entity("obligation", obligation[2].trim());
                    self.edge(&party, "bound_by", &duty, json!({}));
                    duty
                } else {
                    self.entity(
                        if CLAUSE.is_match(line) {
                            "clause"
                        } else {
                            "contract"
                        },
                        line,
                    )
                }
            } else if domain == "coding" {
                if let Some(decl) = DECL.captures(line) {
                    let kind = match &decl[1] {
                        "fn" | "def" | "func" | "function" => "function",
                        "import" | "from" | "use" => "dependency",
                        "mod" | "package" => "module",
                        other => other,
                    };
                    let name = decl[2].trim_end_matches(':');
                    if name.is_empty() {
                        self.entity("note", line)
                    } else {
                        self.entity(kind, name)
                    }
                } else {
                    self.entity("note", line)
                }
            } else {
                self.entity("note", line)
            };
            if let Some((_, parent)) = headings.last() {
                self.edge(parent, "contains", &id, json!({}));
            }
            self.semantic(line, domain, &id);
        }
    }

    fn semantic(&mut self, line: &str, domain: &str, context: &str) {
        static MENTIONS: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(concat!(
                r"(?P<url>https?://[^\s)\]>]+)|(?P<email>[\w.-]+@[\w.-]+\.\w+)|",
                r"(?P<date>\b(?:\d{4}-\d{2}-\d{2}|\d{1,2}/\d{1,2}/\d{2,4})\b)|",
                r"(?P<phone>\b\d{3}[-.]?\d{3}[-.]?\d{4}\b)|(?P<link>\[\[[^\]]+\]\])|",
                r"(?P<organization>\b(?:[A-Z]\w* ){1,4}(?:Inc|LLC|Corp|Ltd|Company)\b)|",
                r"(?P<person>\b[A-Z][a-z]+ [A-Z][a-z]+\b)"
            ))
            .unwrap()
        });
        static TRIPLE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(concat!(
                r"\b([\w.-]+(?: [A-Z][\w.-]*){0,3})\s+",
                r"(?i:((?:is|was|are|were) (?:an?|the)|works for|employed by|",
                r"(?:is )?(?:located|based) in|owns|has|uses|depends on|is bound by|met|meets))\s+",
                r"(?i:(?:an?|the) )?([\w-]+(?: [A-Z][\w-]*){0,3})"
            ))
            .unwrap()
        });
        for caps in MENTIONS.captures_iter(line) {
            let kind = MENTIONS
                .capture_names()
                .flatten()
                .find(|k| caps.name(k).is_some())
                .unwrap();
            let name = caps[0].trim_end_matches(['.', ',']);
            let (kind, name) = match (domain, kind) {
                (_, "link") => ("section", &name[2..name.len() - 2]),
                ("legal", "date") => ("deadline", name),
                ("legal", "organization" | "person") => ("party", name),
                _ => (kind, name),
            };
            if !name.trim().is_empty() {
                let target = self.entity(kind, name.trim());
                self.edge(
                    context,
                    if kind == "section" {
                        "links_to"
                    } else {
                        "mentions"
                    },
                    &target,
                    json!({}),
                );
            }
        }
        for caps in TRIPLE.captures_iter(line) {
            let (relation, target_kind) = match caps[2].to_ascii_lowercase().as_str() {
                "works for" | "employed by" => ("works_for", "organization"),
                "owns" | "has" => ("owns", "task"),
                "uses" | "depends on" => ("depends_on", "dependency"),
                "is bound by" => ("bound_by", "clause"),
                "met" | "meets" => ("met", "person"),
                value if value.ends_with(" in") => ("located_in", "place"),
                _ => ("is_a", "concept"),
            };
            let source_kind = match domain {
                "coding" => "module",
                "legal" => "party",
                _ => "person",
            };
            let source = self.entity(source_kind, &caps[1]);
            let target = self.entity(target_kind, &caps[3]);
            self.edge(context, "mentions", &source, json!({}));
            self.edge(&source, relation, &target, json!({}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_rules_link_named_entities_and_redact_before_splitting() {
        for (domain, input, kind, name, relation) in [
            (
                "daily",
                "# Sprint\n- [ ] Call John Smith\nJohn Smith works for Acme",
                "organization",
                "Acme",
                "works_for",
            ),
            (
                "legal",
                "Acme LLC shall pay by 2026-11-17",
                "deadline",
                "2026-11-17",
                "bound_by",
            ),
            (
                "coding",
                "# API\npub fn lookup() {}\nSee [[API]]",
                "function",
                "lookup",
                "links_to",
            ),
        ] {
            let result = text(input, domain, None).unwrap();
            assert!(result["entities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["type"] == kind && e["name"] == name));
            assert!(result["relations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["relation_type"] == relation));
        }
        let input = format!("{}ghp_{}", "한".repeat(2995), "x".repeat(36));
        let result = text(&input, "daily", None).unwrap().to_string();
        assert!(!result.contains("ghp_") && !result.contains("xxxxxxxx"));
    }

    #[test]
    fn chunks_prefer_paragraph_boundaries_without_losing_unicode() {
        let input = format!("{}\n\nnext\n{}", "가".repeat(1600), "日".repeat(4300));
        let parts: Vec<_> = chunks(&input).collect();
        assert_eq!(parts[0].chars().count(), 1600);
        assert!(parts.iter().all(|s| s.chars().count() <= 3000));
        assert_eq!(parts.concat(), input);
    }
}
