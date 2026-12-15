//! Local inputs shared by the offline indexer and Python ingestion.
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

#[cfg(feature = "host-sqlite")]
use pyo3::{exceptions::PyValueError, prelude::*, types::PyBytes};

pub(crate) fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Junctions and other reparse points need not report is_symlink().
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

pub(crate) fn collect_files(
    root: &Path,
    extensions: &[String],
    excluded: &[PathBuf],
    code: bool,
) -> io::Result<Vec<PathBuf>> {
    Ok(discover(root, extensions, excluded, code)?.unwrap_or_default())
}

pub(crate) fn skip_name(name: &std::ffi::OsStr, code: bool) -> bool {
    name.as_encoded_bytes().starts_with(b".")
        || (code
            && matches!(
                name.to_str(),
                Some("node_modules" | "target" | "__pycache__" | "venv")
            ))
}

// A filtered root is not a complete, empty project snapshot.
pub(crate) fn filters(root: &Path, excluded: &[PathBuf]) -> io::Result<Option<Vec<PathBuf>>> {
    // Check explicit path components before canonicalization can hide a link.
    let mut prefix = PathBuf::new();
    for component in root.components() {
        prefix.push(component);
        if let Component::Normal(name) = component {
            if name.as_encoded_bytes().starts_with(b".") || is_link(&prefix.symlink_metadata()?) {
                return Ok(None);
            }
        }
    }

    // Map exclusions to the caller's spelling once; paths double as legacy cache keys.
    let mut skip = Vec::new();
    if !excluded.is_empty() {
        let canonical = root.canonicalize()?;
        for path in excluded {
            let path = match path.canonicalize() {
                Ok(path) => path,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if canonical.starts_with(&path) {
                return Ok(None);
            }
            if let Ok(relative) = path.strip_prefix(&canonical) {
                skip.push(root.join(relative));
            }
        }
    }

    Ok(Some(skip))
}

pub(crate) fn discover(
    root: &Path,
    extensions: &[String],
    excluded: &[PathBuf],
    code: bool,
) -> io::Result<Option<Vec<PathBuf>>> {
    let Some(skip) = filters(root, excluded)? else {
        return Ok(None);
    };
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut visit = |path: PathBuf, meta: Metadata, dirs: &mut Vec<PathBuf>| {
        if is_link(&meta) || skip.contains(&path) {
            return;
        }
        if meta.is_dir() {
            dirs.push(path);
        } else if meta.is_file() {
            if let Some(suffix) = path.extension().and_then(|s| s.to_str()) {
                if extensions.iter().any(|ext| {
                    ext.strip_prefix('.')
                        .is_some_and(|ext| suffix.eq_ignore_ascii_case(ext))
                }) {
                    files.push(path);
                }
            }
        }
    };
    visit(root.to_owned(), root.symlink_metadata()?, &mut dirs);
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if skip_name(&name, code) {
                continue;
            }
            // Windows directory entries already carry the no-follow metadata.
            visit(entry.path(), entry.metadata()?, &mut dirs);
        }
    }
    files.sort_unstable();
    Ok(Some(files))
}

pub(crate) fn read_bytes(path: &Path, max_bytes: Option<u64>) -> io::Result<Vec<u8>> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || is_link(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a regular file: {}", path.display()),
        ));
    }
    let limit = max_bytes.unwrap_or(u64::MAX);
    let too_large = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} exceeds {limit} bytes", path.display()),
        )
    };
    let size = meta.len();
    if size > limit {
        return Err(too_large());
    }
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut bytes = Vec::with_capacity(size.min(1024 * 1024) as usize + 1);
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(too_large());
    }
    if max_bytes.is_some() && bytes.len() as u64 != size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "document changed while reading",
        ));
    }
    Ok(bytes)
}

pub(crate) fn snapshot(path: &Path, max_bytes: Option<u64>) -> io::Result<(String, Vec<u8>)> {
    let bytes = read_bytes(path, max_bytes)?;
    Ok((format!("{:x}", Sha256::digest(&bytes)), bytes))
}

#[cfg(feature = "host-sqlite")]
#[pyfunction]
pub(crate) fn code_snapshot<'py>(
    py: Python<'py>,
    path: PathBuf,
) -> PyResult<(String, &'py PyBytes)> {
    let (digest, bytes) = py.allow_threads(|| -> io::Result<_> {
        let bytes = read_bytes(&path, None)?;
        let name = path
            .to_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path is not UTF-8"))?;
        let hash = Sha256::new()
            .chain_update(name)
            .chain_update(b"|")
            .chain_update(&bytes)
            .finalize();
        Ok((format!("{hash:x}"), bytes))
    })?;
    Ok((digest, PyBytes::new(py, &bytes)))
}

#[cfg(feature = "host-sqlite")]
#[pyfunction(signature = (root, extensions, excluded, code=false))]
pub(crate) fn document_files(
    py: Python<'_>,
    root: PathBuf,
    extensions: Vec<String>,
    excluded: Vec<PathBuf>,
    code: bool,
) -> PyResult<Vec<PathBuf>> {
    Ok(py.allow_threads(|| collect_files(&root, &extensions, &excluded, code))?)
}

#[cfg(feature = "host-sqlite")]
#[pyfunction(signature = (path, max_bytes=None))]
pub(crate) fn document_snapshot<'py>(
    py: Python<'py>,
    path: PathBuf,
    max_bytes: Option<u64>,
) -> PyResult<(String, &'py PyBytes)> {
    let (hash, bytes) = py.allow_threads(|| snapshot(&path, max_bytes))?;
    Ok((hash, PyBytes::new(py, &bytes)))
}

#[cfg(feature = "host-sqlite")]
#[pyfunction]
pub(crate) fn document_chunks(mut text: &str, size: usize) -> PyResult<Vec<&str>> {
    if size == 0 {
        return Err(PyValueError::new_err("chunk size must be positive"));
    }
    let mut chunks = Vec::new();
    loop {
        let mut chars = text.chars();
        if chars.nth(size - 1).is_none() || chars.as_str().is_empty() {
            break;
        }
        let end = text.len() - chars.as_str().len();
        let window = &text[..end];
        let split = window
            .rfind("\n\n")
            .filter(|&at| window[..at].chars().count() >= size / 2)
            .or_else(|| window.rfind('\n'))
            .filter(|&at| at > 0)
            .unwrap_or(end);
        chunks.push(&text[..split]);
        text = &text[split..];
    }
    // str.strip also treats the four ASCII information separators as whitespace.
    if chunks.is_empty()
        || !text
            .chars()
            .all(|c| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
    {
        chunks.push(text);
    }
    Ok(chunks)
}
