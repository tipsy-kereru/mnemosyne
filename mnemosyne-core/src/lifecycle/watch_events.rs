use super::{invalid, project_index::Resident, WriteResult};
use crate::{code::EXTENSIONS, documents::skip_name};
use notify::{
    event::{CreateKind, MetadataKind, ModifyKind, RemoveKind, RenameMode},
    Config, Event, EventKind, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher,
};
use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

const MAX_PATHS: usize = 4096;

pub(super) struct Batch {
    pub paths: Vec<PathBuf>,
    pub reason: &'static str,
}

// One coalescing slot, including while the consumer is indexing. No raw event backlog.
#[derive(Default)]
struct Pending {
    paths: BTreeSet<PathBuf>,
    rescan: bool,
    fallback: bool,
    // A move out of the tree has no destination to tell us whether it was a directory.
    from: Option<Option<usize>>,
    times: Option<(Instant, Instant)>,
}

impl Pending {
    fn file(&mut self, path: &Path) {
        if !self.rescan && !self.paths.contains(path) {
            if self.paths.len() == MAX_PATHS {
                self.rescan = true;
            } else {
                self.paths.insert(path.to_owned());
            }
        }
    }

    fn touch(&mut self, now: Instant) {
        if self.rescan || self.from.is_some() || !self.paths.is_empty() {
            self.times.get_or_insert((now, now)).1 = now;
        } else {
            self.times = None;
        }
    }

    fn remaining(&self, now: Instant, quiet: Duration) -> Duration {
        let Some((first, last)) = self.times else {
            return Duration::MAX;
        };
        let cap = (quiet * 4).max(Duration::from_millis(250));
        quiet
            .saturating_sub(now - last)
            .min(cap.saturating_sub(now - first))
    }

    fn batch(self, periodic: bool) -> Batch {
        if periodic || self.rescan || self.from.is_some() {
            Batch {
                paths: Vec::new(),
                reason: if periodic { "periodic" } else { "rescan" },
            }
        } else {
            Batch {
                paths: self.paths.into_iter().collect(),
                reason: "change",
            }
        }
    }
}

struct Inbox {
    root: PathBuf,
    #[cfg(windows)]
    plain_root: PathBuf,
    db: Option<PathBuf>,
    pending: Mutex<Pending>,
    wake: Condvar,
}

impl Inbox {
    fn new(root: &Path, db: &Path) -> WriteResult<Self> {
        Ok(Self {
            root: root.to_owned(),
            #[cfg(windows)]
            plain_root: PathBuf::from(
                crate::graph_common::resolved_name(root)
                    .map_err(invalid)?
                    .as_ref(),
            ),
            db: db.strip_prefix(root).ok().map(Path::to_owned),
            pending: Mutex::default(),
            wake: Condvar::new(),
        })
    }

    fn watch(self: &Arc<Self>, extended: bool) -> notify::Result<RecommendedWatcher> {
        let config = Config::default()
            .with_follow_symlinks(false)
            .with_event_kinds(EventKindMask::CORE)
            .with_windows_extended_information(extended);
        let inbox = Arc::clone(self);
        let mut watcher =
            RecommendedWatcher::new(move |event| inbox.receive(event, extended), config)?;
        watcher.watch(&self.root, RecursiveMode::Recursive)?;
        Ok(watcher)
    }

    fn database(&self, path: &Path) -> bool {
        let Some(db) = &self.db else { return false };
        let name = path.as_os_str().as_encoded_bytes();
        let prefix = db.as_os_str().as_encoded_bytes();
        let Some((base, suffix)) = name.split_at_checked(prefix.len()) else {
            return false;
        };
        (if cfg!(windows) {
            base.eq_ignore_ascii_case(prefix)
        } else {
            base == prefix
        }) && matches!(suffix, b"" | b"-wal" | b"-shm" | b"-journal")
    }

    fn update(&self, change: impl FnOnce(&mut Pending)) {
        let mut pending = self.pending.lock().unwrap();
        let idle = pending.times.is_none();
        change(&mut pending);
        pending.touch(Instant::now());
        if idle && pending.times.is_some() {
            self.wake.notify_one();
        }
    }

    fn receive(&self, result: notify::Result<Event>, extended: bool) {
        let event = match result {
            Err(err) => {
                return self.update(|p| {
                    p.rescan = true;
                    p.fallback |= extended && unsupported(&err);
                })
            }
            Ok(event) if event.need_rescan() => return self.update(|p| p.rescan = true),
            Ok(event) => event,
        };
        use EventKind::*;
        use ModifyKind::{Metadata, Name};
        if matches!(
            event.kind,
            Access(_) | Modify(Metadata(MetadataKind::AccessTime))
        ) {
            return;
        }
        if event.paths.is_empty() {
            return self.update(|p| p.rescan = true);
        }
        'paths: for (i, path) in event.paths.iter().enumerate() {
            let relative = path.strip_prefix(&self.root);
            #[cfg(windows)]
            let relative = relative.or_else(|_| path.strip_prefix(&self.plain_root));
            let Ok(relative) = relative else {
                return self.update(|p| p.rescan = true);
            };
            if self.database(relative) {
                continue;
            }
            for component in relative.components() {
                match component {
                    Component::Normal(name) if skip_name(name, true) => continue 'paths,
                    Component::Normal(_) => {}
                    _ => return self.update(|p| p.rescan = true),
                }
            }
            // Windows also reports parent mtime changes when SQLite creates a sidecar.
            if matches!(event.kind, Modify(ModifyKind::Any | Metadata(_)))
                && self.db.as_ref().is_some_and(|db| db.starts_with(relative))
            {
                continue;
            }
            if relative == Path::new("go.mod") {
                return self.update(|p| p.rescan = true);
            }
            let from = matches!(event.kind, Modify(Name(RenameMode::From)))
                || (matches!(event.kind, Modify(Name(RenameMode::Both))) && i == 0);
            let to = matches!(event.kind, Modify(Name(RenameMode::To | RenameMode::Both))) && !from;
            match event.kind {
                Create(CreateKind::File) | Remove(RemoveKind::File) => {}
                Modify(Name(_)) if from => {}
                Modify(Name(_)) | Create(CreateKind::Any) => {
                    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                        return self.update(|p| p.rescan = true);
                    }
                }
                Modify(_) => {}
                _ => return self.update(|p| p.rescan = true),
            }
            let code = relative.extension().is_some_and(|ext| {
                EXTENSIONS
                    .iter()
                    .any(|suffix| ext.eq_ignore_ascii_case(&suffix[1..]))
            });
            if code || from || to {
                self.update(|p| {
                    if from && p.from.replace(event.tracker()).is_some() {
                        p.rescan = true;
                    } else if to && p.from == Some(event.tracker()) {
                        p.from = None;
                    }
                    if code {
                        p.file(relative);
                    }
                });
            }
        }
    }
}

// Extended Windows notifications require a recent Windows version and an NTFS volume.
fn unsupported(error: &notify::Error) -> bool {
    #[cfg(windows)]
    if let notify::ErrorKind::Io(err) = &error.kind {
        use windows_sys::Win32::Foundation::{
            ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
        };
        return err.kind() == std::io::ErrorKind::Unsupported
            || matches!(
                err.raw_os_error().map(|n| n as u32),
                Some(ERROR_INVALID_FUNCTION | ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED)
            );
    }
    #[cfg(not(windows))]
    let _ = error;
    false
}

pub(super) struct Events {
    watcher: RecommendedWatcher,
    inbox: Arc<Inbox>,
    debounce: Duration,
    reconcile: Duration,
    last_periodic: Instant,
}

impl Events {
    pub(super) fn new(
        root: &Path,
        db: &Path,
        debounce: Duration,
        reconcile: Duration,
    ) -> WriteResult<Self> {
        let inbox = Arc::new(Inbox::new(root, db)?);
        let watcher = match inbox.watch(cfg!(windows)) {
            Err(err) if unsupported(&err) => inbox.watch(false),
            other => other,
        }
        .map_err(|e| invalid(format!("cannot watch {}: {e}", root.display())))?;
        Ok(Self {
            watcher,
            inbox,
            debounce,
            reconcile,
            last_periodic: Instant::now(),
        })
    }

    pub(super) fn checkpoint_deadline(&self, burst: bool) -> Option<Instant> {
        let pending = self.inbox.pending.lock().unwrap();
        if !burst && pending.times.is_some() {
            return None;
        }
        let now = Instant::now();
        let budget = pending.remaining(now, self.debounce).min(self.debounce);
        (!budget.is_zero()).then_some(now + budget)
    }

    pub(super) fn next(
        &mut self,
        timeout: Duration,
        mut resident: Option<&mut Resident>,
    ) -> WriteResult<Option<Batch>> {
        let start = Instant::now();
        let mut pending = self.inbox.pending.lock().unwrap();
        loop {
            let now = Instant::now();
            let periodic = self.reconcile.saturating_sub(now - self.last_periodic);
            let delay = periodic.min(pending.remaining(now, self.debounce));
            if delay.is_zero() {
                if periodic.is_zero() {
                    self.last_periodic = now;
                }
                let ready = std::mem::take(&mut *pending);
                drop(pending);
                if ready.fallback {
                    self.watcher = self
                        .inbox
                        .watch(false)
                        .map_err(|e| invalid(format!("cannot restart watch: {e}")))?;
                }
                return Ok(Some(ready.batch(periodic.is_zero())));
            }
            let remaining = timeout.saturating_sub(now - start);
            if remaining.is_zero() {
                return Ok(None);
            }
            let wait = delay.min(remaining);
            if !pending.rescan && pending.from.is_none() && pending.paths.len() == 1 {
                if let Some(state) = resident.take() {
                    if let Some(seed) = state.seed.take_if(|s| pending.paths.contains(&s.path)) {
                        drop(pending);
                        state.warm_syntax(&self.inbox.root, seed)?;
                        pending = self.inbox.pending.lock().unwrap();
                        continue;
                    }
                }
            }
            if cfg!(windows) && pending.times.is_some() {
                // New events can only extend this deadline. Windows timed condition
                // waits round to scheduler ticks; sleep uses a high-resolution timer.
                drop(pending);
                std::thread::sleep(wait);
                pending = self.inbox.pending.lock().unwrap();
            } else {
                pending = self.inbox.wake.wait_timeout(pending, wait).unwrap().0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, Flag};

    fn emit(inbox: &Inbox, kind: EventKind, path: &str) {
        inbox.receive(Ok(Event::new(kind).add_path(inbox.root.join(path))), false);
    }

    fn take(inbox: &Inbox) -> Batch {
        std::mem::take(&mut *inbox.pending.lock().unwrap()).batch(false)
    }

    #[test]
    fn only_relative_code_paths_survive_and_sidecars_never_trigger_scans() {
        let inbox = Inbox::new(Path::new("root"), Path::new("root/cache.rs/store.rs")).unwrap();
        for name in [
            "cache.rs/store.rs",
            "cache.rs/store.rs-wal",
            "cache.rs/store.rs-shm",
            "cache.rs/store.rs-journal",
            ".git/a.rs",
            "src/target/a.rs",
        ] {
            emit(&inbox, EventKind::Remove(RemoveKind::Any), name);
        }
        emit(&inbox, EventKind::Modify(ModifyKind::Any), "cache.rs");
        emit(&inbox, EventKind::Access(AccessKind::Read), "read.rs");
        emit(&inbox, EventKind::Create(CreateKind::File), "src/notes.md");
        assert!(inbox.pending.lock().unwrap().times.is_none());
        emit(&inbox, EventKind::Create(CreateKind::File), "src/app.TS");
        emit(&inbox, EventKind::Modify(ModifyKind::Any), "src/app.TS");
        emit(&inbox, EventKind::Remove(RemoveKind::File), "src/old.py");
        let batch = take(&inbox);
        assert_eq!(batch.reason, "change");
        assert_eq!(
            batch.paths,
            [Path::new("src/app.TS"), Path::new("src/old.py")]
        );
    }

    #[test]
    fn paired_renames_keep_both_files_but_moves_of_unknown_type_reconcile() {
        let dir = tempfile::tempdir().unwrap();
        let inbox = Inbox::new(dir.path(), &dir.path().join("index.db")).unwrap();
        std::fs::write(dir.path().join("new.rs"), b"").unwrap();
        let rename = |mode| EventKind::Modify(ModifyKind::Name(mode));
        emit(&inbox, rename(RenameMode::From), "old.rs");
        emit(&inbox, rename(RenameMode::To), "new.rs");
        let expected = [Path::new("new.rs"), Path::new("old.rs")];
        assert_eq!(take(&inbox).paths, expected);
        let both = Event::new(rename(RenameMode::Both))
            .add_path(dir.path().join("old.rs"))
            .add_path(dir.path().join("new.rs"));
        inbox.receive(Ok(both), false);
        assert_eq!(take(&inbox).paths, expected);
        std::fs::create_dir(dir.path().join("moved")).unwrap();
        for (kind, path) in [
            (rename(RenameMode::To), "moved"),
            (rename(RenameMode::From), "gone.rs"),
            (EventKind::Remove(RemoveKind::Any), "unknown"),
            (EventKind::Create(CreateKind::Folder), "src"),
            (EventKind::Modify(ModifyKind::Any), "go.mod"),
        ] {
            emit(&inbox, kind, path);
            assert_eq!(take(&inbox).reason, "rescan");
        }
    }

    #[test]
    fn loss_and_overflow_supersede_path_hints() {
        let inbox = Inbox::new(Path::new("root"), Path::new("db")).unwrap();
        emit(&inbox, EventKind::Create(CreateKind::File), "app.py");
        inbox.receive(
            Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)),
            false,
        );
        let lost = take(&inbox);
        assert_eq!(lost.reason, "rescan");
        assert!(lost.paths.is_empty());
        let mut pending = Pending::default();
        for n in 0..MAX_PATHS {
            pending.file(Path::new(&format!("{n}.rs")));
        }
        pending.file(Path::new("0.rs"));
        assert!(!pending.rescan);
        pending.file(Path::new("another.rs"));
        let batch = pending.batch(false);
        assert_eq!(batch.reason, "rescan");
        assert!(batch.paths.is_empty());
    }

    #[test]
    fn quiet_period_restarts_but_busy_writers_cannot_starve_a_batch() {
        let mut pending = Pending::default();
        let now = Instant::now();
        let ms = Duration::from_millis;
        pending.file(Path::new("a.py"));
        pending.touch(now);
        pending.touch(now + ms(20));
        assert_eq!(pending.remaining(now + ms(35), ms(25)), ms(10));
        for delta in (40..250).step_by(20) {
            pending.touch(now + ms(delta));
        }
        assert_eq!(pending.remaining(now + ms(245), ms(25)), ms(5));
        assert_eq!(pending.remaining(now + ms(250), ms(25)), Duration::ZERO);
        let periodic = pending.batch(true);
        assert_eq!(periodic.reason, "periodic");
        assert!(periodic.paths.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn unprefixed_windows_paths_still_match_canonical_root_and_database() {
        let inbox = Inbox::new(Path::new(r"\\?\C:\root"), Path::new(r"\\?\C:\root\db")).unwrap();
        for path in [r"C:\root\db-wal", r"C:\root\pkg\lib.rs"] {
            let kind = EventKind::Remove(if path.ends_with("-wal") {
                RemoveKind::Any
            } else {
                RemoveKind::File
            });
            inbox.receive(Ok(Event::new(kind).add_path(path.into())), false);
        }
        assert_eq!(take(&inbox).paths, [Path::new(r"pkg\lib.rs")]);
    }
}
