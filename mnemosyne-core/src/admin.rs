//! Native CLI settings and opt-in client integration.
mod hooks;

use clap::{Args, Subcommand};
use mnemosyne_core::Result;
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Subcommand)]
pub enum Config {
    /// Read one persisted setting.
    Get { key: String },
    /// Store a setting, e.g. graph.db_path or wiki.default_root.
    Set { key: String, value: String },
    /// List persisted settings.
    List,
    /// Install or refresh the bundled agent skill.
    #[command(subcommand)]
    Skill(Skill),
    /// Manage local automatic ingestion hooks.
    #[command(subcommand)]
    Hook(hooks::Hook),
}

#[derive(Subcommand)]
pub enum Skill {
    Install(SkillOptions),
    Update(SkillOptions),
}

#[derive(Args)]
pub struct SkillOptions {
    #[arg(long, default_value="claude", value_parser=["claude", "agents"])]
    target: String,
    /// Skills directory; overrides --target.
    #[arg(long)]
    path: Option<PathBuf>,
    /// Replace a locally modified skill.
    #[arg(long)]
    force: bool,
}

#[derive(Args)]
pub struct Install {
    #[arg(long, value_parser=["claude-desktop", "hermes", "openclaw"])]
    client: String,
    /// Write to this file instead of only printing the snippet.
    #[arg(long)]
    apply: Option<PathBuf>,
    /// Merge into an existing JSON file, replacing the mnemosyne entry.
    #[arg(long)]
    force: bool,
}

fn home() -> Result<PathBuf> {
    env::home_dir().ok_or_else(|| "no home directory; specify an explicit path".into())
}

fn expand(path: PathBuf) -> Result<PathBuf> {
    match path.strip_prefix("~") {
        Ok(rest) => Ok(home()?.join(rest)),
        Err(_) => Ok(path),
    }
}

fn settings_path() -> Result<PathBuf> {
    let root = match env::var_os("MNEMOSYNE_HOME").filter(|v| !v.is_empty()) {
        Some(path) => expand(path.into())?,
        None => home()?.join(".mnemosyne"),
    };
    Ok(root.join("config.json"))
}

fn read_file(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display()).into()),
    }
}

fn object(raw: Option<&str>) -> Result<Value> {
    let value: Value = serde_json::from_str(raw.unwrap_or("{}"))?;
    if !value.is_object() {
        return Err("expected a JSON object".into());
    }
    Ok(value)
}

// Stage beside the destination. Never replace a link, a new file, or a concurrent edit.
fn save(path: &Path, previous: Option<&str>, bytes: &[u8], executable: bool) -> Result<()> {
    let dir = path.parent().ok_or("expected a file path")?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    if let Some(old) = previous {
        let meta = path.symlink_metadata()?;
        if !meta.is_file() || meta.permissions().readonly() || fs::read(path)? != old.as_bytes() {
            return Err(format!(
                "refusing to replace changed, linked or read-only file: {}",
                path.display()
            )
            .into());
        }
        tmp.as_file().set_permissions(meta.permissions())?;
    }
    #[cfg(unix)]
    if executable {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    if previous.is_some() {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    Ok(())
}

fn save_json(path: &Path, previous: Option<&str>, value: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    save(path, previous, &bytes, false)
}

pub fn setting(key: &str) -> Result<Option<PathBuf>> {
    if key == "graph.db_path" {
        if let Some(path) = env::var_os("MNEMOSYNE_DB_PATH").filter(|s| !s.is_empty()) {
            return expand(path.into()).map(Some);
        }
    }
    let Some(raw) = read_file(&settings_path()?)? else {
        return Ok(None);
    };
    let settings = object(Some(&raw))?;
    let Some(value) = settings.get(key) else {
        return Ok(None);
    };
    let path = value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("invalid path for {key}"))?;
    expand(path.into()).map(Some)
}

pub fn config(action: Config) -> Result<Value> {
    match action {
        Config::Hook(action) => hooks::run(action),
        Config::Skill(Skill::Install(options) | Skill::Update(options)) => skill(options),
        action => settings(&settings_path()?, action),
    }
}

fn settings(path: &Path, action: Config) -> Result<Value> {
    let raw = read_file(path)?;
    let mut data = object(raw.as_deref())?;
    match action {
        Config::List => Ok(data),
        Config::Get { key } => {
            let value = data
                .get(&key)
                .ok_or_else(|| format!("setting not found: {key}"))?;
            Ok(json!({"key":key,"value":value}))
        }
        Config::Set { key, value } => {
            if key.split('.').any(|s| {
                s.is_empty()
                    || !s
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            }) || value.trim().is_empty()
            {
                return Err("expected a dotted setting name and nonempty value".into());
            }
            let value = if matches!(key.as_str(), "graph.db_path" | "wiki.default_root") {
                serde_json::to_value(std::path::absolute(expand(value.into())?)?)?
            } else {
                Value::String(value)
            };
            data[&key] = value;
            save_json(path, raw.as_deref(), &data)?;
            Ok(json!({"key":key,"value":data[&key]}))
        }
        _ => unreachable!(),
    }
}

fn skill(options: SkillOptions) -> Result<Value> {
    const CONTENT: &str = include_str!("admin/SKILL.md");
    let root = match options.path {
        Some(path) => expand(path)?,
        None => home()?.join(format!(".{}/skills", options.target)),
    };
    let path = root.join("mnemosyne/SKILL.md");
    let raw = read_file(&path)?;
    if !options.force {
        match raw.as_deref() {
            Some(CONTENT) => return Ok(json!({"status":"unchanged","path":path})),
            Some(_) => {
                return Err(format!("{} differs; use --force to replace it", path.display()).into())
            }
            None => (),
        }
    }
    save(&path, raw.as_deref(), CONTENT.as_bytes(), false)?;
    Ok(json!({"status":if raw.is_some() {"updated"} else {"installed"},"path":path}))
}

pub fn install(options: Install) -> Result<Value> {
    let path = options.apply.map(expand).transpose()?;
    let raw = path.as_deref().map(read_file).transpose()?.flatten();
    if raw.is_some() && !options.force {
        return Err("config exists; use --force to merge".into());
    }
    let mut data = object(raw.as_deref())?;
    let mut server = json!({"command":"mnemosyne","args":["mcp","serve"]});
    let key = if options.client == "hermes" {
        server["transport"] = "stdio".into();
        "mcp"
    } else {
        "mcpServers"
    };
    if data.get(key).is_some_and(|v| !v.is_object()) {
        return Err(format!("expected an object under {key}").into());
    }
    data[key]["mnemosyne"] = server;
    if let Some(path) = path {
        save_json(&path, raw.as_deref(), &data)?;
        return Ok(json!({"status":"written","path":path}));
    }
    Ok(data)
}

#[cfg(test)]
mod tests;
