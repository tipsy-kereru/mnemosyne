use super::*;
use pyo3::prelude::*;

#[pyfunction(signature = (conn, path, scope_id, channel, excluded, dry_run, code=false, project_graph=false, changed_paths=None, git_changes=false, full_scan=false))]
pub fn index_documents(
    conn: &PyAny,
    path: PathBuf,
    scope_id: Option<String>,
    channel: String,
    excluded: Vec<PathBuf>,
    dry_run: bool,
    code: bool,
    project_graph: bool,
    changed_paths: Option<Vec<PathBuf>>,
    git_changes: bool,
    full_scan: bool,
) -> PyResult<String> {
    match driver::run(conn, move |db| {
        let stats = db.index_documents(
            &path,
            scope_id.as_deref(),
            &channel,
            &excluded,
            dry_run,
            code,
            project_graph,
            &project_index::ScanOptions {
                changed: changed_paths.unwrap_or_default(),
                git_changes,
                full_scan,
            },
            None,
        )?;
        Ok(driver::Response::Applied(encode(&stats)?))
    })? {
        driver::Response::Applied(result) => Ok(result),
        _ => Err(invalid("unexpected SQLite driver response").into()),
    }
}
