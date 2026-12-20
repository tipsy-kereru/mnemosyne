//! Fetch only from the official release, pin the resolved version and verify before replacing.
use mnemosyne_core::Result;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, Write},
    path::Path,
    process::Command,
};

const RELEASES: &str = "https://github.com/tipsy-kereru/mnemosyne/releases";

#[derive(clap::Args)]
pub struct Options {
    /// Query the published version without writing anything.
    #[arg(long, conflicts_with = "yes")]
    check_only: bool,
    /// Replace the executable after verification, keeping the previous binary.
    #[arg(long, short)]
    yes: bool,
    #[arg(long,default_value="json",value_parser=["json"])]
    format: String,
}

fn version(s: &str) -> Result<[u32; 3]> {
    let mut parts = s.split('.');
    let mut numbers = [0; 3];
    for n in &mut numbers {
        let digits = parts.next().ok_or("invalid release version")?;
        if !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid release version".into());
        }
        *n = digits.parse()?;
    }
    if parts.next().is_some() {
        return Err("invalid release version".into());
    }
    Ok(numbers)
}

fn curl() -> Command {
    let mut command = Command::new("curl");
    command.args([
        "--disable",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-time",
        "120",
    ]);
    command
}

fn download(url: &str) -> Result<Vec<u8>> {
    let output = curl().args(["--max-filesize", "1048576", url]).output()?;
    if !output.status.success() {
        return Err("release download failed".into());
    }
    Ok(output.stdout)
}

fn replace(
    path: &Path,
    asset: &str,
    sums: &str,
    mut staged: tempfile::NamedTempFile,
) -> Result<std::path::PathBuf> {
    let expected = sums
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            let digest = fields.next()?;
            (fields.next()? == asset && fields.next().is_none()).then_some(digest)
        })
        .ok_or("missing release checksum")?;
    let mut hash = Sha256::new();
    io::copy(&mut fs::File::open(staged.path())?, &mut hash)?;
    if format!("{:x}", hash.finalize()) != expected {
        return Err("release checksum mismatch".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staged
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    staged.flush()?;
    staged.as_file().sync_all()?;
    let backup = path.with_extension(format!("{}.bak", env!("CARGO_PKG_VERSION")));
    if backup.try_exists()? {
        return Err(format!("backup already exists: {}", backup.display()).into());
    }
    #[cfg(not(windows))]
    {
        fs::hard_link(path, &backup)?;
        staged.persist(path)?;
    }
    #[cfg(windows)]
    {
        fs::rename(path, &backup)?;
        if let Err(e) = staged.persist_noclobber(path) {
            fs::rename(&backup, path)
                .map_err(|_| format!("restore previous executable from {}", backup.display()))?;
            return Err(e.into());
        }
    }
    Ok(backup)
}

pub fn run(options: Options) -> Result<Value> {
    let current = env!("CARGO_PKG_VERSION");
    let metadata: Value = serde_json::from_slice(&download(
        "https://api.github.com/repos/tipsy-kereru/mnemosyne/releases/latest",
    )?)?;
    let latest = metadata["tag_name"]
        .as_str()
        .and_then(|tag| tag.strip_prefix('v'))
        .ok_or("missing release tag")?;
    let available = version(latest)? > version(current)?;
    let mut result = json!({"current_version":current,"latest_version":latest,"has_update":available,"installed":false});
    if !available || options.check_only {
        return Ok(result);
    }
    let asset = match (env::consts::OS, env::consts::ARCH) {
        ("linux", "x86_64") => "mnemosyne-linux-x86_64",
        ("macos", "aarch64") => "mnemosyne-darwin-arm64",
        ("windows", "x86_64") => "mnemosyne-windows-x86_64.exe",
        _ => return Err("unsupported release platform".into()),
    };
    if !options.yes {
        eprint!("Install mnemosyne {latest}? [y/N] ");
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        if !matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            return Ok(result);
        }
    }
    let base = format!("{RELEASES}/download/v{latest}");
    let sums = String::from_utf8(download(&format!("{base}/SHA256SUMS.txt"))?)?;
    let exe = env::current_exe()?.canonicalize()?;
    let staged = tempfile::NamedTempFile::new_in(exe.parent().ok_or("invalid executable path")?)?;
    if !curl()
        .args(["--max-filesize", "104857600", "--output"])
        .arg(staged.path())
        .arg(format!("{base}/{asset}"))
        .status()?
        .success()
    {
        return Err("executable download failed".into());
    }
    result["backup_path"] = json!(replace(&exe, asset, &sums, staged)?);
    result["installed"] = true.into();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checksum_failure_preserves_original_and_success_keeps_backup() -> Result<()> {
        assert!(version("0.21.0")? > version("0.9.9")?);
        assert!(version("0.21.0/other").is_err());
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("mnemosyne.exe");
        fs::write(&path, "before")?;
        let sums = format!("{:x}  binary", Sha256::digest(b"after"));
        for (contents, asset) in [
            ("damaged", "binary"),
            ("after", "other"),
            ("after", "binary"),
        ] {
            let mut staged = tempfile::NamedTempFile::new_in(dir.path())?;
            staged.write_all(contents.as_bytes())?;
            let result = replace(&path, asset, &sums, staged);
            if contents == "after" && asset == "binary" {
                assert_eq!(fs::read_to_string(result?)?, "before");
                assert_eq!(fs::read_to_string(&path)?, "after");
            } else {
                assert!(result.is_err());
                assert_eq!(fs::read_to_string(&path)?, "before");
            }
        }
        Ok(())
    }
}
