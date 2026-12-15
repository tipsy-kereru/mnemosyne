//! Change hints only force reads of discovered files; they never authorize opening a path.
use super::*;
use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
    process::Command,
};

#[cfg(not(windows))]
pub(super) fn stamp(path: &Path) -> WriteResult<Option<String>> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() {
        return Err(invalid(format!("not a regular file: {}", path.display())));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Whole-second change times cannot distinguish rapid in-place writes.
        if meta.ino() == 0 || meta.ctime_nsec() == 0 {
            return Ok(None);
        }
        Ok(Some(format!(
            "u:{}:{}:{}:{}:{}:{}:{}",
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec()
        )))
    }
    #[cfg(not(unix))]
    Ok(None)
}

#[cfg(windows)]
pub(super) fn stamp(path: &Path) -> WriteResult<Option<String>> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::{
        Foundation::{ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED},
        Storage::FileSystem::{
            FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_BASIC_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        },
    };

    let file = std::fs::File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let handle = file.as_raw_handle();
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // Both queries use the same live, no-follow handle and matching output structures.
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(invalid(format!("not a regular file: {}", path.display())));
    }
    let mut basic = FILE_BASIC_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileBasicInfo,
            std::ptr::from_mut(&mut basic).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        let err = std::io::Error::last_os_error();
        return match err.raw_os_error().map(|e| e as u32) {
            Some(ERROR_INVALID_FUNCTION | ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED) => {
                Ok(None)
            }
            _ => Err(err.into()),
        };
    }
    let id = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    // Windows times are in 100 ns ticks. ChangeTime, unlike LastWriteTime, records mtime resets.
    if id == 0 || basic.ChangeTime % 10_000_000 == 0 {
        return Ok(None);
    }
    Ok(Some(format!(
        "w:{}:{id}:{size}:{}:{}",
        info.dwVolumeSerialNumber, basic.LastWriteTime, basic.ChangeTime
    )))
}

fn relative(path: &Path) -> WriteResult<String> {
    let bad_path = || invalid("changed path must be a project-relative file path without '..'");
    let mut name = String::with_capacity(path.as_os_str().len());
    for part in path.components() {
        let part = match part {
            Component::CurDir => continue,
            Component::Normal(part) => part
                .to_str()
                .ok_or_else(|| invalid("project path is not UTF-8"))?,
            _ => return Err(bad_path()),
        };
        #[cfg(windows)]
        if part.contains(':') {
            return Err(bad_path());
        }
        if !name.is_empty() {
            name.push('/');
        }
        name.push_str(part);
    }
    if name.is_empty() || name.contains('\0') {
        return Err(bad_path());
    }
    Ok(name)
}

fn git(root: &Path) -> Command {
    let mut command = Command::new("git");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_EXTERNAL_DIFF",
    ] {
        command.env_remove(key);
    }
    command
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .arg("-C")
        .arg(root)
        .args([
            "--no-pager",
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "submodule.recurse=false",
            "-c",
            "status.submoduleSummary=false",
        ]);
    command
}

fn output(command: &mut Command) -> WriteResult<Vec<u8>> {
    let result = command
        .output()
        .map_err(|e| invalid(format!("cannot run git for --git-changes: {e}")))?;
    if !result.status.success() {
        return Err(invalid(
            "--git-changes requires a readable Git working tree at the project root",
        ));
    }
    Ok(result.stdout)
}

pub(super) fn hints(
    root: &Path,
    changed: &[PathBuf],
    git_changes: bool,
) -> WriteResult<BTreeSet<String>> {
    let mut paths = BTreeSet::new();
    for path in changed {
        paths.insert(relative(path)?);
    }
    if !git_changes {
        return Ok(paths);
    }
    if output(git(root).args(["rev-parse", "--is-inside-work-tree", "--show-prefix"]))?
        != b"true\n\n"
    {
        return Err(invalid(
            "--git-changes requires the project root to be the Git working tree root",
        ));
    }

    // Even status can run an external clean filter when refreshing a tracked file.
    let mut status = git(root);
    let keys = output(git(root).args(["config", "--null", "--name-only", "--list"]))?;
    for key in keys
        .split(|&b| b == 0)
        .filter(|k| k.starts_with(b"filter."))
    {
        let key = std::str::from_utf8(key).map_err(|_| invalid("non-UTF-8 Git filter name"))?;
        if key.contains('=') {
            return Err(invalid("cannot disable Git filter with '=' in its name"));
        }
        if key.ends_with(".clean") || key.ends_with(".process") || key.ends_with(".required") {
            status.arg("-c").arg(format!("{key}="));
        }
    }
    // Report renames as deletion + addition so every NUL record has one path, even before HEAD exists.
    let records = output(status.args([
        "status",
        "--porcelain=v1",
        "-z",
        "--no-renames",
        "--untracked-files=all",
        "--ignore-submodules=all",
        "--",
    ]))?;
    for record in records.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let [_, _, b' ', path @ ..] = record else {
            return Err(invalid("invalid Git status record"));
        };
        // Non-UTF-8 names cannot match project keys. Discovery checks actual code files.
        if let Ok(path) = std::str::from_utf8(path) {
            paths.insert(relative(Path::new(path))?);
        }
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn hints_normalize_and_deduplicate_without_requiring_existing_files() {
        let root = Path::new("unused");
        let changed = [
            "./src//a b.rs".into(),
            "src/./a b.rs".into(),
            "gone.py".into(),
        ];
        assert_eq!(
            hints(root, &changed, false).unwrap(),
            BTreeSet::from(["src/a b.rs".into(), "gone.py".into()])
        );
        for bad in ["", ".", "../a.rs", "src/../a.rs", "/a.rs"] {
            assert!(hints(root, &[bad.into()], false).is_err());
        }
        #[cfg(windows)]
        for bad in [r"C:\a.rs", r"C:a.rs", r"..\a.rs", r"\\server\a.rs"] {
            assert!(hints(root, &[bad.into()], false).is_err());
        }
    }

    #[test]
    fn replacement_with_same_mtime_and_size_cannot_reuse_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.rs");
        fs::write(&path, b"old").unwrap();
        let original = stamp(&path).unwrap();
        let modified = path.metadata().unwrap().modified().unwrap();
        fs::rename(&path, dir.path().join("old.rs")).unwrap();
        fs::write(&path, b"new").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert!(original.is_none() || stamp(&path).unwrap() != original);
        assert!(stamp(dir.path()).is_err());
        assert!(stamp(&dir.path().join("missing")).is_err());
        #[cfg(unix)]
        {
            let link = dir.path().join("link.rs");
            std::os::unix::fs::symlink(path, &link).unwrap();
            assert!(stamp(&link).is_err());
        }
    }
}
