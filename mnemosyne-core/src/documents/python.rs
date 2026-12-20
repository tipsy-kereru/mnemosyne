use super::*;
use pyo3::{exceptions::PyValueError, prelude::*, types::PyBytes};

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

#[pyfunction(signature = (path, max_bytes=None))]
pub(crate) fn document_snapshot<'py>(
    py: Python<'py>,
    path: PathBuf,
    max_bytes: Option<u64>,
) -> PyResult<(String, &'py PyBytes)> {
    let (hash, bytes) = py.allow_threads(|| snapshot(&path, max_bytes))?;
    Ok((hash, PyBytes::new(py, &bytes)))
}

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
