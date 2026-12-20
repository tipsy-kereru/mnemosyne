use super::*;
use crate::Result;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv6Addr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAX_BODY: usize = 4 * 1024 * 1024;
const MAX_URL: usize = 8192;

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => !matches!(
            v.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
                | [168, 63, 129, 16]
        ),
        // Global unicast only, excluding transition, documentation and protocol ranges.
        IpAddr::V6(v) => {
            matches!(v.segments()[0], 0x2000..=0x3fff)
                && !matches!(
                    v.segments(),
                    [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..]
                )
        }
    }
}

fn target(url: &str) -> Result<(&str, u16)> {
    if url.len() > MAX_URL
        || url.contains('\\')
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("invalid source URL".into());
    }
    let (scheme, rest) = url.split_once("://").ok_or("expected HTTP(S) URL")?;
    let default = match scheme.to_ascii_lowercase().as_str() {
        "https" => 443,
        "http" => 80,
        _ => return Err("only HTTP(S) sources are allowed".into()),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap();
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (host, tail) = v6.split_once(']').ok_or("invalid IPv6 authority")?;
        host.parse::<Ipv6Addr>()?;
        (
            host,
            if tail.is_empty() {
                None
            } else {
                Some(tail.strip_prefix(':').ok_or("invalid port")?)
            },
        )
    } else {
        let (host, port) = authority
            .split_once(':')
            .map_or((authority, None), |(h, p)| (h, Some(p)));
        if host.parse::<std::net::Ipv4Addr>().is_err() {
            let name = host.trim_end_matches('.');
            if host.len() > 253
                || !name.contains('.')
                || host.ends_with("..")
                || !name
                    .rsplit('.')
                    .next()
                    .unwrap()
                    .starts_with(|c: char| c.is_ascii_alphabetic())
                || name.split('.').any(|s| {
                    s.is_empty()
                        || s.len() > 63
                        || s.starts_with('-')
                        || s.ends_with('-')
                        || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
                || matches!(
                    name.rsplit('.')
                        .next()
                        .unwrap()
                        .to_ascii_lowercase()
                        .as_str(),
                    "localhost" | "local" | "internal" | "onion"
                )
            {
                return Err("invalid or non-public source host".into());
            }
        }
        (host, port)
    };
    let port = match port {
        Some(s) if s.bytes().all(|b| b.is_ascii_digit()) => s.parse::<u16>()?,
        Some(_) => return Err("invalid source port".into()),
        None => default,
    };
    if port == 0 {
        return Err("invalid source port".into());
    }
    Ok((host, port))
}

fn resolve(host: &str, port: u16, timeout: Duration) -> Result<IpAddr> {
    if let Ok(ip) = host.parse() {
        return public(ip)
            .then_some(ip)
            .ok_or_else(|| "non-public source address".into());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let name = host.to_owned();
    std::thread::Builder::new().spawn(move || {
        let _ = tx.send((name.as_str(), port).to_socket_addrs());
    })?;
    let mut addresses = rx.recv_timeout(timeout.min(Duration::from_secs(5)))??;
    let first = addresses.next().ok_or("source host has no address")?.ip();
    if !public(first) || addresses.any(|a| !public(a.ip())) {
        return Err("non-public source address".into());
    }
    Ok(first)
}

fn request(url: &str, ip: IpAddr, port: u16, seconds: u64) -> Command {
    // Pin the socket, not the URL: TLS certificate matching and SNI still use the URL host.
    let address = std::net::SocketAddr::new(ip, port);
    let mut cmd = Command::new("curl");
    cmd.args([
        "--disable",
        "--silent",
        "--globoff",
        "--noproxy",
        "*",
        "--proto",
        "=http,https",
        "--tlsv1.2",
        "--connect-timeout",
        "5",
        "--max-time",
        &seconds.to_string(),
        "--max-filesize",
        &MAX_BODY.to_string(),
        "--connect-to",
        &format!("::{address}"),
        "--write-out",
        "\n%{http_code}\n%{content_type}\n%{redirect_url}",
        "--url",
        url,
    ])
    .env_remove("SSLKEYLOGFILE")
    .stdin(Stdio::null())
    .stderr(Stdio::null())
    .stdout(Stdio::piped());
    cmd
}

fn destination(url: &str, require_tls: bool, timeout: Duration) -> Result<(IpAddr, u16)> {
    let (host, port) = target(url)?;
    if require_tls && !url[..5].eq_ignore_ascii_case("https") {
        return Err("insecure HTTPS redirect".into());
    }
    Ok((resolve(host, port, timeout)?, port))
}

pub(super) fn fetch(url: &str) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut current = std::borrow::Cow::Borrowed(url);
    let mut require_tls = false;
    for _ in 0..=5 {
        let (ip, port) = destination(
            &current,
            require_tls,
            deadline.saturating_duration_since(Instant::now()),
        )?;
        let seconds = deadline.saturating_duration_since(Instant::now()).as_secs();
        if seconds == 0 {
            return Err("URL fetch timed out".into());
        }
        let mut child = request(&current, ip, port, seconds)
            .spawn()
            .map_err(|e| format!("cannot start curl: {e}"))?;
        // Older curl versions only enforce --max-filesize for known Content-Length.
        let limit = MAX_BODY + 2 * MAX_URL;
        let mut data = Vec::new();
        let read = child
            .stdout
            .take()
            .unwrap()
            .take(limit as u64 + 1)
            .read_to_end(&mut data);
        if read.is_err() || data.len() > limit {
            let _ = child.kill();
        }
        let status = child.wait()?;
        read?;
        if data.len() > limit {
            return Err("URL response too large".into());
        }
        if !status.success() {
            return Err(format!("curl fetch failed ({status})").into());
        }
        let mut fields = data.rsplitn(4, |&b| b == b'\n');
        let redirect = std::str::from_utf8(fields.next().unwrap())?;
        let mime = std::str::from_utf8(fields.next().ok_or("missing content type")?)?;
        let code =
            std::str::from_utf8(fields.next().ok_or("missing HTTP status")?)?.parse::<u16>()?;
        let body = fields.next().ok_or("missing HTTP body")?;
        if body.len() > MAX_BODY {
            return Err("URL response too large".into());
        }
        match code {
            200..=299 => return decode(mime, body),
            301..=303 | 307 | 308 => {
                // curl resolves relative Location values but never follows them itself.
                require_tls = current[..5].eq_ignore_ascii_case("https");
                current = std::borrow::Cow::Owned(redirect.to_owned());
            }
            _ => return Err(format!("URL returned HTTP {code}").into()),
        }
    }
    Err("too many URL redirects".into())
}

fn decode(mime: &str, body: &[u8]) -> Result<String> {
    let mime = mime.split(';').next().unwrap().trim().to_ascii_lowercase();
    if !(mime.is_empty()
        || mime.starts_with("text/")
        || matches!(
            mime.as_str(),
            "application/xhtml+xml" | "application/json" | "application/xml"
        ))
        || body.contains(&0)
    {
        return Err("expected a text or HTML source".into());
    }
    let raw = std::str::from_utf8(body)?.trim_start_matches('\u{feff}');
    let text = if matches!(mime.as_str(), "text/html" | "application/xhtml+xml")
        || (mime.is_empty() && raw.trim_start().starts_with('<'))
    {
        let hidden = regex::Regex::new(
            r"(?is)<!--.*?(?:-->|\z)|<script\b.*?(?:</script\s*>|\z)|<style\b.*?(?:</style\s*>|\z)",
        )?;
        let tags = regex::Regex::new(r"</?[a-zA-Z!][^<>]*>")?;
        let visible = hidden.replace_all(raw, " ");
        let visible = tags.replace_all(&visible, " ");
        let entities =
            regex::Regex::new(r"&(?:amp|lt|gt|quot|apos|nbsp|#[0-9]{1,7}|#[xX][0-9a-fA-F]{1,6});")?;
        let decoded = entities.replace_all(&visible, |m: &regex::Captures<'_>| {
            let s = &m[0];
            match s {
                "&amp;" => '&',
                "&lt;" => '<',
                "&gt;" => '>',
                "&quot;" => '"',
                "&apos;" => '\'',
                "&nbsp;" => ' ',
                _ => {
                    let n = &s[2..s.len() - 1];
                    let code = if n.starts_with(['x', 'X']) {
                        u32::from_str_radix(&n[1..], 16)
                    } else {
                        n.parse()
                    };
                    code.ok()
                        .and_then(char::from_u32)
                        .filter(|&c| c != '\0')
                        .unwrap_or(char::REPLACEMENT_CHARACTER)
                }
            }
            .to_string()
        });
        regex::Regex::new(r"\s+")?
            .replace_all(decoded.trim(), " ")
            .into_owned()
    } else {
        raw.to_owned()
    };
    if text.trim().is_empty() {
        return Err("empty URL source".into());
    }
    Ok(text)
}

fn header(source: &str) -> String {
    let quoted = json!(source);
    format!("---\ntitle: {quoted}\nsource_url: {quoted}\n---\n")
}

pub(super) fn archived_text(source: &str, content: &str) -> String {
    header(source) + content
}

pub(super) fn body(raw: &str) -> &str {
    if let Some((title, rest)) = raw
        .strip_prefix("---\ntitle: ")
        .and_then(|s| s.split_once("\nsource_url: "))
    {
        if let Some((url, content)) = rest.split_once("\n---\n") {
            if title == url && serde_json::from_str::<String>(url).is_ok_and(|s| target(&s).is_ok())
            {
                return content;
            }
        }
    }
    raw
}

fn check_directory(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("raw directory cannot be a reparse point".into());
        }
    }
    if !meta.is_dir() {
        return Err("invalid raw directory".into());
    }
    Ok(())
}

pub(super) fn archive(root: &Path, source: &str, content: &str, domain: &str) -> Result<PathBuf> {
    if domain.is_empty()
        || domain.len() > 128
        || domain.starts_with('.')
        || domain.ends_with('.')
        || !domain
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err("invalid raw domain".into());
    }
    let dir = root.join(domain);
    fs::create_dir_all(root)?;
    check_directory(root)?;
    match fs::create_dir(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e.into()),
        _ => {}
    }
    check_directory(&dir)?;
    let (slug, prefix) = if source
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("http://"))
        || source
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
    {
        target(source)?;
        let mut slug = String::new();
        for b in source.bytes().take_while(|&b| !matches!(b, b'?' | b'#')) {
            if slug.len() == 60 {
                break;
            }
            if b.is_ascii_alphanumeric() {
                slug.push(b.to_ascii_lowercase() as char);
            } else if !slug.ends_with('_') {
                slug.push('_');
            }
        }
        (slug, header(source))
    } else {
        ("text".to_owned(), String::new())
    };
    let hash = Sha256::new()
        .chain_update(source.as_bytes())
        .chain_update([0])
        .chain_update(content.as_bytes())
        .finalize();
    let path = dir.join(format!("{}_{hash:x}.md", slug.trim_end_matches('_')));
    let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
    temp.write_all(prefix.as_bytes())?;
    temp.write_all(content.as_bytes())?;
    temp.as_file().sync_all()?;
    if let Err(e) = temp.persist_noclobber(&path) {
        if e.error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(e.error.into());
        }
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file()
            || meta.len() != (prefix.len() + content.len()) as u64
            || fs::read(&path)?.strip_prefix(prefix.as_bytes()) != Some(content.as_bytes())
        {
            return Err("raw snapshot conflicts with an existing file".into());
        }
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_ambiguous_and_local_targets_without_dns() {
        for url in [
            "file:///etc/passwd",
            "http://localhost",
            "http://127.1",
            "http://2130706433",
            "http://0x7f000001",
            "http://example.org@localhost/",
            "http://a.com%00",
            "http://a.com\\@example.com",
            "https://[::1]evil/",
            "https://a.org:0",
            "https://a.org/\r\n",
        ] {
            assert!(target(url).is_err(), "{url}");
        }
        for ip in [
            "127.0.0.1",
            "10.1.1.1",
            "100.64.1.2",
            "169.254.169.254",
            "168.63.129.16",
            "192.168.1.1",
            "::1",
            "::ffff:127.0.0.1",
            "fc00::1",
            "fe80::1",
            "2002:7f00:1::",
            "64:ff9b::7f00:1",
        ] {
            assert!(resolve(ip, 443, Duration::ZERO).is_err(), "{ip}");
        }
        assert_eq!(
            target("https://[2606:4700:4700::1111]:8443/foo").unwrap(),
            ("2606:4700:4700::1111", 8443)
        );
        assert!(public("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn redirects_recheck_scheme_host_and_ip() {
        for next in [
            "http://8.8.8.8/other",
            "file:///outside",
            "https://user@other.org/",
            "https://169.254.169.254/",
        ] {
            assert!(destination(next, true, Duration::ZERO).is_err());
        }
        assert!(destination("https://8.8.8.8", true, Duration::ZERO).is_ok());
    }

    #[test]
    fn html_preserves_visible_text_only() {
        let html = b"<title>Hi</title><STYLE>hidden</STYLE><!-- secret --><p>A&nbsp;&amp; B&#33;</p><script>secret";
        assert_eq!(
            decode("text/html; charset=utf-8", html).unwrap(),
            "Hi A & B!"
        );
        assert_eq!(decode("text/plain", b"a <b>\n").unwrap(), "a <b>\n");
        assert!(decode("application/pdf", b"%PDF").is_err());
        assert!(decode("text/plain", b"a\0b").is_err());
    }

    #[test]
    fn snapshots_are_idempotent_and_never_replace_edits() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let save = |content| archive(temp.path(), "https://example.org/a?b=1", content, "daily");
        let first = save("one")?;
        assert_eq!(save("one")?, first);
        assert_ne!(save("two")?, first);
        let raw = fs::read_to_string(&first)?;
        assert_eq!(raw, archived_text("https://example.org/a?b=1", "one"));
        assert_eq!(body(&raw), "one");
        fs::write(&first, "user edit")?;
        assert!(save("one").is_err());
        assert_eq!(fs::read_to_string(first)?, "user edit");
        let inline = archive(temp.path(), "text://id", "exact\n", "daily")?;
        assert_eq!(fs::read_to_string(inline)?, "exact\n");
        for domain in ["..", "../escape", "a/b", "a\\b", "C:temp"] {
            assert!(archive(temp.path(), "text://id", "x", domain).is_err());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn snapshots_refuse_linked_domains() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        std::os::unix::fs::symlink(outside.path(), temp.path().join("daily"))?;
        assert!(archive(temp.path(), "text://id", "private", "daily").is_err());
        assert!(outside.path().read_dir()?.next().is_none());
        Ok(())
    }
}
