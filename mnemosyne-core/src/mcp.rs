//! MCP stdio transport. Never write diagnostics or unsolicited messages to stdout.
use mnemosyne_core::{GraphTools, Result};
use serde_json::{json, Value};
use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;

const MAX_LINE: u64 = 8 * 1024 * 1024;
const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

fn tools() -> Vec<Value> {
    let mut tools = Vec::new();
    let mut add = |name: &str,
                   description: &str,
                   required: &[&str],
                   optional: &[&str],
                   scoped: bool| {
        let mut properties = json!({});
        let scope = ["scope_id", "project", "source_channel"];
        for &field in required
            .iter()
            .chain(optional)
            .chain(scope.iter().filter(|_| scoped))
        {
            properties[field] = match field {
                "limit" => {
                    json!({"type":"integer", "minimum":1, "default":if name=="search" {50} else {100}})
                }
                "properties" => json!({"type":"object"}),
                "domain" => json!({"type":"string","enum":["coding","daily","legal"]}),
                "dry_run" | "prune" | "incremental" | "apply_tombstones" => {
                    json!({"type":"boolean","default":false})
                }
                "auto_write" => {
                    json!({"type":"boolean", "default":false,"description":"Only set true with explicit approval for a curated record."})
                }
                _ => json!({"type":"string", "minLength":1}),
            };
        }
        tools.push(json!({"name":format!("mnemosyne_{name}"),"description":description,
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}));
    };
    add(
        "search",
        "Search visible graph entities using ranked full-text search.",
        &["term"],
        &["limit"],
        true,
    );
    add(
        "query",
        "Run entity:TYPE[NAME], relation:TYPE, path:FROM,TO, search:TERM or scope:NAME.",
        &["query"],
        &[],
        true,
    );
    add(
        "get_entity",
        "Fetch an entity and its version history by ID.",
        &["entity_id"],
        &[],
        false,
    );
    add(
        "list_entities",
        "List visible entities, optionally filtered by type and scope.",
        &[],
        &["type", "limit"],
        true,
    );
    add(
        "stats",
        "Get graph statistics and database size.",
        &[],
        &[],
        false,
    );
    add(
        "create_entity",
        "Create an entity. Curated records require approval.",
        &["id", "type", "name"],
        &["properties", "auto_write"],
        true,
    );
    add(
        "update_entity",
        "Append an entity version. Omitted values, scope and channel are preserved.",
        &["entity_id"],
        &["type", "name", "properties", "auto_write"],
        true,
    );
    add(
        "create_relation",
        "Create a relation between two visible entities in the same scope.",
        &["id", "source_id", "target_id", "relation_type"],
        &["properties"],
        true,
    );
    add("ask", "Ask a natural-language question about visible graph and document evidence. Returns an answer, checked citations and a retrieval plan.", &["question"], &[], true);
    add("chat", "Persist a conversation turn. Supply session_id to resume with the original scope and channel.", &["message"], &["session_id"], true);
    add("add", "Ingest a local file, directory, public HTTP(S) URL or inline text. Supply target or text, not both.", &[], &["target","text","domain","dry_run","wiki_root"], true);
    add(
        "extract",
        "Extract entities and relations using local rules or the host-configured model.",
        &["source"],
        &["domain", "incremental"],
        true,
    );
    add(
        "update",
        "Scan changed files. Prune removes stale cache entries only.",
        &[],
        &[
            "path",
            "domain",
            "raw_root",
            "wiki_root",
            "prune",
            "dry_run",
        ],
        true,
    );
    add(
        "wiki_status",
        "Inspect local Wiki health.",
        &[],
        &["wiki_root"],
        false,
    );
    add(
        "wiki_lint",
        "Check links, metadata and graph drift.",
        &[],
        &["wiki_root"],
        false,
    );
    add(
        "wiki_rebuild",
        "Rebuild generated Wiki sections without replacing manual notes.",
        &[],
        &["wiki_root", "dry_run"],
        false,
    );
    add(
        "wiki_prune",
        "Plan stale pages or record tombstones without deleting graph rows or pages.",
        &[],
        &["wiki_root", "apply_tombstones"],
        false,
    );
    tools
}

fn validate(schema: &Value, args: &Value) -> Result<()> {
    let fields = args.as_object().ok_or("expected arguments object")?;
    for key in schema["required"].as_array().unwrap() {
        if !fields.contains_key(key.as_str().unwrap()) {
            return Err(format!("missing {key}").into());
        }
    }
    for (key, value) in fields {
        let valid = match schema["properties"][key]["type"].as_str() {
            Some("string") => value.as_str().is_some_and(|s| !s.trim().is_empty()),
            Some("integer") => value
                .as_u64()
                .is_some_and(|n| n > 0 && n <= i64::MAX as u64),
            Some("object") => value.is_object(),
            Some("boolean") => value.is_boolean(),
            _ => false,
        };
        if !valid
            || schema["properties"][key]["enum"]
                .as_array()
                .is_some_and(|choices| !choices.contains(value))
        {
            return Err(format!("invalid argument: {key}").into());
        }
    }
    Ok(())
}

#[derive(PartialEq)]
enum Phase {
    New,
    Initializing,
    Ready,
}

struct Server {
    graph: GraphTools,
    tools: Vec<Value>,
    phase: Phase,
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

impl Server {
    fn handle(&mut self, mut request: Value) -> Option<Value> {
        let mut params = request
            .as_object_mut()
            .and_then(|obj| obj.remove("params"))
            .unwrap_or(Value::Null);
        let Some(method) = request["method"].as_str() else {
            return Some(error(&Value::Null, -32600, "Invalid Request"));
        };
        if request["jsonrpc"] != "2.0" {
            return Some(error(&Value::Null, -32600, "Invalid Request"));
        }
        let Some(id) = request.get("id") else {
            if method == "notifications/initialized" && self.phase == Phase::Initializing {
                self.phase = Phase::Ready;
            }
            return None;
        };
        if !(id.is_string() || id.is_i64() || id.is_u64()) {
            return Some(error(&Value::Null, -32600, "Invalid id"));
        }
        let bad = || Some(error(id, -32602, "Invalid params"));
        if !params.is_null() && !params.is_object() {
            return bad();
        }
        let result = match method {
            "ping" => json!({}),
            "initialize" if self.phase == Phase::New => {
                let Some(requested) = params["protocolVersion"].as_str() else {
                    return bad();
                };
                if !params["capabilities"].is_object()
                    || !params["clientInfo"]["name"].is_string()
                    || !params["clientInfo"]["version"].is_string()
                {
                    return bad();
                }
                self.phase = Phase::Initializing;
                let version = if VERSIONS.contains(&requested) {
                    requested
                } else {
                    VERSIONS[0]
                };
                json!({"protocolVersion":version,"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"mnemosyne","version":env!("CARGO_PKG_VERSION")}})
            }
            "initialize" => return Some(error(id, -32600, "Already initialized")),
            _ if self.phase != Phase::Ready => {
                return Some(error(id, -32002, "Server not initialized"))
            }
            "tools/list" => json!({"tools":self.tools}),
            "tools/call" => {
                let Some(name) = params["name"].as_str() else {
                    return bad();
                };
                let Some(tool) = self.tools.iter().find(|t| t["name"] == name) else {
                    return Some(error(id, -32602, "Unknown tool"));
                };
                let args = params
                    .as_object_mut()
                    .and_then(|obj| obj.remove("arguments"))
                    .unwrap_or_else(|| json!({}));
                if let Err(err) = validate(&tool["inputSchema"], &args) {
                    return Some(error(id, -32602, &err.to_string()));
                }
                let (payload, failed) = match self.graph.call(tool["name"].as_str().unwrap(), args)
                {
                    Ok(value) => (value, false),
                    Err(err) => (
                        json!({"error":"GRAPH_ERROR","message":err.to_string()}),
                        true,
                    ),
                };
                json!({"content":[{"type":"text","text":payload.to_string()}],"isError":failed})
            }
            _ => return Some(error(id, -32601, "Method not found")),
        };
        let mut response = json!({"jsonrpc":"2.0","id":id});
        response["result"] = result;
        Some(response)
    }
}

pub fn serve(path: Option<PathBuf>, model: Option<PathBuf>) -> Result<()> {
    let mut server = Server {
        graph: GraphTools::open(path)?.with_answer_model(model),
        tools: tools(),
        phase: Phase::New,
    };
    let mut input = io::stdin().lock();
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = input
            .by_ref()
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(());
        }
        let response = if n as u64 > MAX_LINE {
            if line.last() != Some(&b'\n') {
                input.skip_until(b'\n')?;
            }
            error(&Value::Null, -32600, "Request exceeds 8 MiB")
        } else {
            match serde_json::from_slice(&line) {
                Ok(request) => match server.handle(request) {
                    Some(value) => value,
                    None => continue,
                },
                Err(_) => error(&Value::Null, -32700, "Parse error"),
            }
        };
        serde_json::to_writer(&mut out, &response)?;
        writeln!(out)?;
        out.flush()?;
    }
}
