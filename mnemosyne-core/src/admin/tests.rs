use super::*;

#[test]
fn settings_preserve_other_values_and_reject_invalid_files() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("nested/config.json");
    assert_eq!(settings(&path, Config::List)?, json!({}));
    assert!(!path.exists());
    let set = |key: &str, value: &str| {
        settings(
            &path,
            Config::Set {
                key: key.into(),
                value: value.into(),
            },
        )
    };
    set("extractor.model", "local")?;
    set("wiki.default_root", temp.path().to_str().unwrap())?;
    assert_eq!(
        settings(
            &path,
            Config::Get {
                key: "extractor.model".into()
            }
        )?["value"],
        "local"
    );
    fs::write(&path, "invalid")?;
    assert!(set("graph.db_path", "new.db").is_err());
    assert_eq!(fs::read_to_string(path)?, "invalid");
    Ok(())
}

#[test]
fn snippets_merge_only_on_request_without_discarding_clients() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("client.json");
    let snippet = |client: &str, apply: Option<PathBuf>, force| {
        install(Install {
            client: client.into(),
            apply,
            force,
        })
    };
    let hermes = snippet("hermes", None, false)?;
    assert_eq!(
        hermes["mcp"]["mnemosyne"],
        json!({"command":"mnemosyne","args":["mcp","serve"],"transport":"stdio"})
    );
    let original = r#"{"mcpServers":{"local":{"command":"local"}},"theme":"dark"}"#;
    fs::write(&path, original)?;
    assert!(snippet("openclaw", Some(path.clone()), false).is_err());
    assert_eq!(fs::read_to_string(&path)?, original);
    snippet("claude-desktop", Some(path.clone()), true)?;
    let data = object(read_file(&path)?.as_deref())?;
    assert_eq!(data["mcpServers"]["local"]["command"], "local");
    assert_eq!(data["theme"], "dark");
    assert_eq!(
        data["mcpServers"]["mnemosyne"],
        json!({"command":"mnemosyne","args":["mcp","serve"]})
    );
    Ok(())
}

#[test]
fn skill_update_protects_local_edits() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let options = |force| SkillOptions {
        path: Some(temp.path().to_owned()),
        target: "agents".into(),
        force,
    };
    let file = temp.path().join("mnemosyne/SKILL.md");
    skill(options(false))?;
    let original = fs::read_to_string(&file)?;
    fs::write(&file, "edited")?;
    assert!(config(Config::Skill(Skill::Update(options(false)))).is_err());
    assert_eq!(fs::read_to_string(&file)?, "edited");
    skill(options(true))?;
    assert_eq!(fs::read_to_string(file)?, original);
    Ok(())
}
