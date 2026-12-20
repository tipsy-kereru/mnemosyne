use super::*;

use pyo3::prelude::*;

#[pyfunction]
#[pyo3(signature = (conn, path, db_path, scope_id, source_channel, exclude, debounce_ms, reconcile_secs, emit))]
pub fn watch_project(
    conn: &PyAny,
    path: PathBuf,
    db_path: PathBuf,
    scope_id: Option<String>,
    source_channel: String,
    exclude: Vec<PathBuf>,
    debounce_ms: u64,
    reconcile_secs: u64,
    emit: &PyAny,
) -> PyResult<()> {
    use std::sync::Arc;
    let mut options = Watch {
        path,
        db_path,
        scope_id,
        source_channel,
        exclude,
        debounce_ms,
        reconcile_secs,
    };
    let mut events = options.subscribe()?;
    let options = Arc::new(options);
    let py = conn.py();
    let (mut batch, mut baseline) = (None, None);
    loop {
        let watch = Arc::clone(&options);
        let driver::Response::Watched(line, mut resident) = driver::run(conn, move |db| {
            let (line, resident) = watch.index(db, batch, baseline)?;
            Ok(driver::Response::Watched(line, resident))
        })?
        else {
            return Err(invalid("unexpected SQLite driver response").into());
        };
        // PRAGMA data_version cannot see writes by a Python callback on this handle.
        let changes = || conn.getattr("total_changes")?.extract::<i64>();
        let committed = changes()?;
        emit.call1((line,))?;
        // Wait outside both the SQLite callback and the GIL, checking Ctrl-C while idle.
        let mut windows = checkpoint_windows(resident.as_deref(), debounce_ms.min(250));
        loop {
            let window = windows.next();
            let timeout = window.map_or(Duration::from_millis(250), |w| w.wait);
            batch = py.allow_threads(|| events.next(timeout, resident.as_deref_mut()))?;
            py.check_signals()?;
            if batch.is_some() {
                break;
            }
            if let Some(window) = window {
                let Some(deadline) = events.checkpoint_deadline(window.wait.is_zero()) else {
                    continue;
                };
                if changes()? == committed {
                    let driver::Response::Maintenance(wal) = driver::run(conn, move |db| {
                        Ok(driver::Response::Maintenance(
                            db.watch_checkpoint(window, deadline)?,
                        ))
                    })?
                    else {
                        return Err(invalid("unexpected SQLite driver response").into());
                    };
                    resident.as_mut().unwrap().wal = wal;
                }
            }
        }
        baseline = if changes()? == committed {
            resident
        } else {
            None
        };
    }
}
