//! OpenAI-compatible chat completions. No implicit cloud selection, proxies or redirects.
use super::*;
use std::{env, process::Command};

fn setting(name: &str) -> Option<String> {
    env::var(name).ok().filter(|s| !s.is_empty())
}

pub(super) fn endpoint() -> Option<String> {
    let base = setting("MNEMOSYNE_LLM_BASE_URL");
    match setting("MNEMOSYNE_LLM").as_deref() {
        Some("local") => Some(base.unwrap_or_else(|| "http://127.0.0.1:8080/v1".into())),
        None => base,
        _ => None,
    }
}

fn url(base: &str) -> Result<String> {
    let (scheme, rest) = base.split_once("://").ok_or("invalid model URL")?;
    if !matches!(scheme, "http" | "https")
        || rest.starts_with('/')
        || rest.is_empty()
        || rest.contains(['@', '?', '#', '\\'])
        || rest.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("invalid model URL".into());
    }
    Ok(format!("{}/chat/completions", base.trim_end_matches('/')))
}

pub(super) fn complete(base: &str, question: &str, context: &Value) -> Result<String> {
    let url = url(base)?;
    let timeout = model::timeout();
    let tokens = setting("MNEMOSYNE_LLM_MAX_TOKENS")
        .and_then(|n| n.parse::<u32>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(8192);
    let request = json!({
        "model":setting("MNEMOSYNE_LLM_MODEL").unwrap_or_else(||"local".into()),
        "max_tokens":tokens,"stream":false,
        "messages":[{"role":"system","content":format!("{SYSTEM}\nEvidence JSON:\n{context}")},{"role":"user","content":question}]
    });
    // Pass both the key and the JSON through stdin, not the process list. Encode the
    // complete JSON line as one quoted curl option so embedded newlines cannot add flags.
    let mut config = String::new();
    if let Some(key) = setting("MNEMOSYNE_LLM_API_KEY") {
        if !key
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\'))
        {
            return Err("invalid model API key".into());
        }
        writeln!(config, "header = \"Authorization: Bearer {key}\"")?;
    }
    writeln!(
        config,
        "data-binary = {}",
        serde_json::to_string(&request.to_string())?
    )?;
    let mut curl = Command::new("curl");
    curl.args([
        "--disable",
        "--silent",
        "--globoff",
        "--noproxy",
        "*",
        "--proto",
        "=http,https",
        "--max-time",
        &timeout.as_secs().to_string(),
        "--header",
        "Content-Type: application/json",
        "--header",
        "Accept: application/json",
        "--url",
        &url,
        "--write-out",
        "\n%{http_code}",
        "--config",
        "-",
    ])
    .env_remove("SSLKEYLOGFILE")
    .env_remove("MNEMOSYNE_LLM_API_KEY");
    let bytes = model::exchange(curl, config.into_bytes(), timeout)?;
    let (body, status) = std::str::from_utf8(&bytes)?
        .rsplit_once('\n')
        .ok_or("missing model HTTP status")?;
    if !status.starts_with('2') {
        return Err("model endpoint failed".into());
    }
    let mut response: Value = serde_json::from_str(body)?;
    match response
        .get_mut("choices")
        .and_then(|v| v.get_mut(0))
        .and_then(|v| v.get_mut("message"))
        .and_then(|v| v.get_mut("content"))
        .map(Value::take)
    {
        Some(Value::String(answer)) => Ok(answer),
        _ => Err("missing completion".into()),
    }
}

#[cfg(test)]
#[test]
fn only_explicit_http_bases_without_credentials() {
    assert_eq!(
        url("http://127.0.0.1:9000/v1/").unwrap(),
        "http://127.0.0.1:9000/v1/chat/completions"
    );
    for base in [
        "file:///tmp/a",
        "http://user:pass@example.org",
        "https:///path",
        "http://host\nheader=x",
        "http://host?x=y",
    ] {
        assert!(url(base).is_err());
    }
}
