use super::*;
use mnemosyne_core::{project, GraphTools, Project};
use std::path::Component;

const TARGETS: [&str; 5] = ["git", "claude", "codex", "gemini", "copilot"];
const COMMAND: &str = "mnemosyne config hook event";
const POST_COMMIT: &str = "#!/bin/sh\n# mnemosyne-hook: managed\ncommand -v mnemosyne >/dev/null 2>&1 || exit 0\nmnemosyne config hook event --git >/dev/null\n";

#[derive(Subcommand)]
pub enum Hook {
    /// Install local hooks (default: git and claude). Set graph.db_path or MNEMOSYNE_DB_PATH to enable ingestion.
    Install {
        #[arg(value_parser=["git", "claude", "codex", "gemini", "copilot", "all"])]
        targets: Vec<String>,
        #[arg(long)]
        force: bool,
    },
    /// Remove unmodified hooks. Unrelated entries are retained.
    Remove {
        #[arg(value_parser=["git", "claude", "codex", "gemini", "copilot", "all"])]
        targets: Vec<String>,
        #[arg(long)]
        all: bool,
    },
    Status,
    #[command(hide = true)]
    Event {
        #[arg(long)]
        git: bool,
    },
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Install,
    Force,
    Remove,
    Status,
}

pub(super) fn run(cmd: Hook) -> Result<Value> {
    let (action, targets, all) = match cmd {
        Hook::Install { targets, force } => (
            if force {
                Action::Force
            } else {
                Action::Install
            },
            targets,
            false,
        ),
        Hook::Remove { targets, all } => (Action::Remove, targets, all),
        Hook::Status => (Action::Status, vec![], true),
        Hook::Event { git } => return event(git),
    };
    let mut results = json!({});
    for target in TARGETS {
        if !(all
            || targets.iter().any(|s| s == "all" || s == target)
            || (targets.is_empty() && matches!(target, "git" | "claude")))
        {
            continue;
        }
        let path = match target {
            "git" => PathBuf::from(env::var_os("GIT_DIR").unwrap_or_else(|| ".git".into()))
                .join("hooks/post-commit"),
            "claude" => ".claude/settings.json".into(),
            "codex" => ".codex/hooks.json".into(),
            "gemini" => ".gemini/settings.json".into(),
            "copilot" => ".github/hooks/mnemosyne.json".into(),
            _ => unreachable!(),
        };
        let status = manage(&path, target, action)?;
        results[target] = json!({"path":path,"status":status,"installed":matches!(status,"installed"|"unchanged"|"updated")});
    }
    Ok(results)
}

fn manage(path: &Path, target: &str, action: Action) -> Result<&'static str> {
    for part in path.ancestors() {
        if part.is_symlink() && !mnemosyne_core::system_ancestor(part, path) {
            return Err(format!("refusing linked hook path: {}", part.display()).into());
        }
    }
    if target == "git"
        && !path
            .parent()
            .and_then(Path::parent)
            .is_some_and(Path::is_dir)
    {
        return Ok("no_repository");
    }
    let raw = read_file(path)?;
    let installing = matches!(action, Action::Install | Action::Force);
    if raw.is_none() && !installing {
        return Ok("absent");
    }
    if target == "git" {
        if raw.as_deref() == Some(POST_COMMIT) {
            match action {
                Action::Remove => {
                    fs::remove_file(path)?;
                    return Ok("removed");
                }
                Action::Status => return Ok("installed"),
                Action::Install => return Ok("unchanged"),
                Action::Force => (),
            }
        } else if let Some(previous) = raw.as_deref() {
            if action != Action::Force {
                return Ok("unmanaged");
            }
            let backup = path.with_extension("mnemosyne.bak");
            save(&backup, None, previous.as_bytes(), true)?;
        }
        save(path, raw.as_deref(), POST_COMMIT.as_bytes(), true)?;
        return Ok("installed");
    }
    let mut data = object(raw.as_deref())?;
    if target == "copilot" && installing {
        if data.get("version").is_some_and(|v| v != 1) {
            return Err("unexpected Copilot hook version".into());
        }
        data["version"] = 1.into();
    }
    let (event, entry) = match target {
        "codex" => (
            None,
            json!({"event":"PostToolUse","matcher":{"tool_name":"write|edit|create"},"command":COMMAND,"_mnemosyne":"mnemosyne-post-tool"}),
        ),
        "copilot" => (
            None,
            json!({"event":"postToolUse","match":{"toolName":"Write|Edit|write|edit"},"type":"command","command":{"bash":COMMAND},"timeoutSec":30}),
        ),
        _ => {
            let (event, matcher, marker) = if target == "gemini" {
                (
                    "AfterTool",
                    "Write|Edit|write_file|edit_file",
                    "mnemosyne-after-tool",
                )
            } else {
                ("PostToolUse", "Write|Edit", "mnemosyne-post-tool")
            };
            (
                Some(event),
                json!({"matcher":matcher,"hooks":[{"type":"command","command":COMMAND}],"_mnemosyne":marker}),
            )
        }
    };
    if data.get("hooks").is_none() {
        data["hooks"] = if event.is_some() {
            json!({})
        } else {
            json!([])
        };
    }
    let list = if let Some(event) = event {
        data["hooks"]
            .as_object_mut()
            .ok_or("expected hooks object")?
            .entry(event)
            .or_insert_with(|| json!([]))
    } else {
        &mut data["hooks"]
    };
    let list = list.as_array_mut().ok_or("expected hook list")?;
    let present = list.contains(&entry);
    let managed = |v: &Value| {
        if target == "copilot" {
            v["command"]["bash"].as_str().is_some_and(|s| {
                s == COMMAND || (s.starts_with("python3 ") && s.ends_with("copilot-post-tool.py"))
            })
        } else {
            v["_mnemosyne"] == entry["_mnemosyne"]
        }
    };
    let modified = list.iter().any(|v| managed(v) && *v != entry);
    if modified && action != Action::Force && !present {
        return Ok("modified");
    }
    match action {
        Action::Status => return Ok(if present { "installed" } else { "absent" }),
        Action::Remove if !present => return Ok("absent"),
        Action::Remove => {
            list.retain(|v| *v != entry);
            if list.is_empty() {
                if let Some(event) = event {
                    data["hooks"].as_object_mut().unwrap().remove(event);
                }
                if event.is_none() || data["hooks"] == json!({}) {
                    data.as_object_mut().unwrap().remove("hooks");
                }
            }
            if target == "copilot" && data == json!({"version":1}) {
                fs::remove_file(path)?;
                return Ok("removed");
            }
        }
        Action::Install if present => return Ok("unchanged"),
        Action::Install | Action::Force => {
            if action == Action::Force {
                list.retain(|v| !managed(v));
            }
            list.push(entry);
        }
    }
    if modified && action == Action::Force {
        save(
            &path.with_extension("mnemosyne.bak"),
            None,
            raw.as_deref().unwrap().as_bytes(),
            false,
        )?;
    }
    save_json(path, raw.as_deref(), &data)?;
    Ok(if installing { "installed" } else { "removed" })
}

fn edited_file(data: &Value, root: &Path) -> Result<Option<PathBuf>> {
    let name = data
        .get("tool_name")
        .or_else(|| data.get("toolName"))
        .and_then(Value::as_str);
    if !matches!(
        name,
        Some("Write" | "Edit" | "write" | "edit" | "create" | "write_file" | "edit_file")
    ) {
        return Ok(None);
    }
    let Some(input) = data.get("tool_input").or_else(|| data.get("toolInput")) else {
        return Ok(None);
    };
    let parsed;
    let input = if let Some(s) = input.as_str() {
        parsed = serde_json::from_str::<Value>(s)?;
        &parsed
    } else {
        input
    };
    let Some(file) = input
        .get("file_path")
        .or_else(|| input.get("path"))
        .or_else(|| input.get("filePath"))
        .and_then(Value::as_str)
    else {
        return Ok(None);
    };
    let path = root.join(file);
    if path.components().any(|c| c == Component::ParentDir) || !path.is_file() {
        return Ok(None);
    }
    let root = root.canonicalize()?;
    let path = path.canonicalize()?;
    let Ok(relative) = path.strip_prefix(root) else {
        return Ok(None);
    };
    if relative
        .components()
        .any(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."))
    {
        return Ok(None);
    }
    Ok(Some(path))
}

fn event(git: bool) -> Result<Value> {
    let Some(db) = setting("graph.db_path")? else {
        return Ok(json!({"skipped":"no configured database"}));
    };
    let root = env::current_dir()?;
    let (action, mut args) = if git {
        ("update", json!({"path":root}))
    } else {
        let data = serde_json::from_reader(io::stdin().lock())?;
        let Some(file) = edited_file(&data, &root)? else {
            return Ok(json!({"skipped":"not a local file edit"}));
        };
        ("add", json!({"target":file}))
    };
    let current = project(Some(db.clone()), Project::Show { identifier: None })?;
    args["scope_id"] = current["scope_id"].clone();
    args["source_channel"] = "cli".into();
    args["wiki_root"] = serde_json::to_value(setting("wiki.default_root")?)?;
    GraphTools::open(Some(db))?.ingest(action, args, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_round_trip_preserves_unrelated_entries_and_edited_commands() -> Result<()> {
        let temp = tempfile::tempdir()?;
        for target in ["claude", "codex", "gemini", "copilot"] {
            let path = temp.path().join(target);
            let user = json!({"command":"my-mnemosyne-reminder"});
            let original = match target {
                "claude" => json!({"hooks":{"PostToolUse":[user]},"theme":"light"}),
                "gemini" => json!({"hooks":{"AfterTool":[user]},"theme":"dark"}),
                "codex" => json!({"hooks":[user]}),
                _ => json!({"hooks":[user],"version":1}),
            };
            save_json(&path, None, &original)?;
            manage(&path, target, Action::Install)?;
            assert_eq!(manage(&path, target, Action::Install)?, "unchanged");
            let installed = fs::read_to_string(&path)?;
            assert_eq!(installed.matches(COMMAND).count(), 1);
            let edited = installed.replace(COMMAND, "my-command");
            fs::write(&path, &edited)?;
            manage(&path, target, Action::Remove)?;
            assert_eq!(fs::read_to_string(&path)?, edited);
            fs::write(&path, installed)?;
            manage(&path, target, Action::Remove)?;
            assert_eq!(object(read_file(&path)?.as_deref())?, original);
        }
        Ok(())
    }

    #[test]
    fn git_requires_force_and_preserves_the_original() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("hooks/post-commit");
        let original = "#!/bin/sh\necho mnemosyne\n";
        save(&path, None, original.as_bytes(), true)?;
        manage(&path, "git", Action::Install)?;
        manage(&path, "git", Action::Remove)?;
        assert_eq!(fs::read_to_string(&path)?, original);
        manage(&path, "git", Action::Force)?;
        assert_eq!(
            fs::read_to_string(path.with_extension("mnemosyne.bak"))?,
            original
        );
        manage(&path, "git", Action::Remove)?;
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn events_only_accept_local_file_edits() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("project");
        fs::create_dir(&root)?;
        let file = root.join("note.md");
        fs::write(&file, "note")?;
        fs::write(temp.path().join("private.md"), "private")?;
        let event = |name: &str, path: &str| {
            edited_file(&json!({"tool_name":name,"tool_input":{"path":path}}), &root)
        };
        assert_eq!(event("edit", "note.md")?, Some(file.canonicalize()?));
        assert_eq!(event("Read", "note.md")?, None);
        assert_eq!(event("Write", "../private.md")?, None);
        assert_eq!(event("Write", ".")?, None);
        let other = json!({"toolName":"write_file","toolInput":{"file_path":"note.md"}});
        assert_eq!(edited_file(&other, &root)?, Some(file.canonicalize()?));
        Ok(())
    }
}
