//! Subscribe before taking a baseline. Only a successful batch on this connection can
//! authorize path-only discovery; the next event after a failed batch repairs all paths.
use super::{
    project_index::{Resident, ScanOptions, BURST_CHECKPOINT},
    watch_events::{Batch, Events},
    *,
};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

#[cfg_attr(feature = "cli", derive(clap::Args))]
pub(crate) struct Watch {
    /// Exact registered project root.
    path: PathBuf,
    #[cfg_attr(feature = "cli", arg(long))]
    db_path: PathBuf,
    #[cfg_attr(feature = "cli", arg(long))]
    scope_id: Option<String>,
    #[cfg_attr(feature = "cli", arg(long, default_value = "cli"))]
    source_channel: String,
    #[cfg_attr(feature = "cli", arg(long))]
    exclude: Vec<PathBuf>,
    /// Quiet period for grouping consecutive saves (1–5000 ms).
    #[cfg_attr(feature = "cli", arg(long, default_value_t = 25))]
    debounce_ms: u64,
    /// Recheck all file contents even without notifications (1–86400 seconds).
    #[cfg_attr(feature = "cli", arg(long, default_value_t = 300))]
    reconcile_secs: u64,
}

// Poll first after a deferred commit: a due batch wins, but its debounce time
// can hide backfill once the burst has consumed the remaining WAL headroom.
fn checkpoint_windows(
    resident: Option<&Resident>,
    debounce_ms: u64,
) -> impl Iterator<Item = (Duration, i64)> {
    let committed = resident.filter(|s| s.committed);
    [
        committed
            .filter(|s| s.deferred)
            .map(|s| (Duration::ZERO, s.version)),
        committed.map(|s| (Duration::from_millis(debounce_ms), s.version)),
    ]
    .into_iter()
    .flatten()
}

impl Db<'_> {
    fn watch_checkpoint(&self, version: i64, early: bool) -> WriteResult<()> {
        if self
            .pending_checkpoint()?
            .is_some_and(|frames| !early || frames >= BURST_CHECKPOINT)
            && self.data_version()? == version
        {
            self.project_checkpoint("PRAGMA main.wal_checkpoint(PASSIVE)")?;
        }
        Ok(())
    }

    pub(super) fn data_version(&self) -> WriteResult<i64> {
        Ok(self
            .conn
            .query_row("PRAGMA data_version", [], |row| row.get(0))?)
    }
}

impl Watch {
    fn subscribe(&mut self) -> WriteResult<Events> {
        if !(1..=5000).contains(&self.debounce_ms) || !(1..=86400).contains(&self.reconcile_secs) {
            return Err(invalid(
                "expected --debounce-ms 1..5000 and --reconcile-secs 1..86400",
            ));
        }
        if !self.path.is_dir() || crate::documents::filters(&self.path, &self.exclude)?.is_none() {
            return Err(invalid(
                "expected an unfiltered, unlinked project directory",
            ));
        }
        self.path = self.path.canonicalize()?;
        Events::new(
            &self.path,
            &self.db_path.canonicalize()?,
            Duration::from_millis(self.debounce_ms),
            Duration::from_secs(self.reconcile_secs),
        )
    }

    fn index(
        &self,
        db: &Db<'_>,
        batch: Option<Batch>,
        baseline: Option<Box<Resident>>,
    ) -> WriteResult<(String, Option<Box<Resident>>)> {
        let start = Instant::now();
        let startup = batch.is_none();
        let Batch { paths, reason } = batch.unwrap_or(Batch {
            paths: Vec::new(),
            reason: "startup",
        });
        let mut mode = "full";
        let mut reason = reason;
        let result = (|| -> WriteResult<_> {
            // PRAGMA data_version changes only for commits from other connections. Keep
            // the pre-scan value so even a racing commit invalidates the next batch.
            let version = db.data_version()?;
            if !startup && baseline.is_none() {
                reason = "recovery";
            } else if baseline.as_ref().is_some_and(|old| old.version != version) {
                reason = "external";
            }
            let direct = reason == "change" && !paths.is_empty();
            // Move the only copy into the batch. An error drops all speculative changes.
            let mut resident = if direct {
                mode = "paths";
                baseline.unwrap()
            } else {
                Box::<Resident>::default()
            };
            resident.version = version;
            let mut stats = db.index_documents(
                &self.path,
                self.scope_id.as_deref(),
                &self.source_channel,
                &self.exclude,
                false,
                true,
                true,
                &ScanOptions {
                    changed: paths,
                    git_changes: false,
                    full_scan: !direct,
                },
                Some(&mut resident),
            )?;
            if direct && stats.as_object_mut().unwrap().remove("direct") != Some(Value::Bool(true))
            {
                mode = "full";
            }
            Ok((stats, resident))
        })();
        let mut line =
            json!({"reason":reason, "mode":mode, "index_ms":start.elapsed().as_secs_f64()*1000.0});
        let baseline = match result {
            Ok((stats, resident)) => {
                line["event"] = if startup { "ready" } else { "indexed" }.into();
                line["stats"] = stats;
                Some(resident)
            }
            Err(err) if startup => return Err(err),
            Err(err) => {
                line["event"] = "error".into();
                line["message"] = err.to_string().into();
                None
            }
        };
        Ok((encode(&line)?, baseline))
    }

    #[cfg(feature = "cli")]
    pub(super) fn run(mut self) -> crate::Result<Value> {
        use std::io::{self, Write};
        let conn = native::writer(&self.db_path)?;
        let db = Db::new(&conn);
        let mut events = self.subscribe()?;
        let mut out = io::stdout().lock();
        let (mut batch, mut baseline) = (None, None);
        'watch: loop {
            let line;
            (line, baseline) = self.index(&db, batch, baseline)?;
            writeln!(out, "{line}")?;
            out.flush()?;
            for (wait, version) in checkpoint_windows(baseline.as_deref(), self.debounce_ms) {
                batch = events.next(wait)?;
                if batch.is_some() {
                    continue 'watch;
                }
                if wait.is_zero() || events.idle() {
                    db.watch_checkpoint(version, wait.is_zero())?;
                }
            }
            loop {
                batch = events.next(Duration::from_secs(86400))?;
                if batch.is_some() {
                    break;
                }
            }
        }
    }
}

#[cfg(feature = "host-sqlite")]
use pyo3::prelude::*;

#[cfg(feature = "host-sqlite")]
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
        let driver::Response::Watched(line, resident) = driver::run(conn, move |db| {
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
            let timeout = window.map_or(Duration::from_millis(250), |(wait, _)| wait);
            batch = py.allow_threads(|| events.next(timeout))?;
            py.check_signals()?;
            if batch.is_some() {
                break;
            }
            if let Some((wait, version)) = window {
                if (wait.is_zero() || events.idle()) && changes()? == committed {
                    driver::run(conn, move |db| {
                        db.watch_checkpoint(version, wait.is_zero())?;
                        Ok(driver::Response::Maintenance)
                    })?;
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
