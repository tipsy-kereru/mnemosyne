use super::*;

#[pyo3::pyfunction]
pub(crate) fn parse_code(
    py: pyo3::Python<'_>,
    extension: &str,
    source: &[u8],
) -> pyo3::PyResult<String> {
    use pyo3::exceptions::PyValueError;
    py.allow_threads(|| {
        let language = language(extension).map_err(PyValueError::new_err)?;
        let parsed = parse(language, source, false).map_err(PyValueError::new_err)?;
        serde_json::to_string(&parsed).map_err(|e| PyValueError::new_err(e.to_string()))
    })
}
