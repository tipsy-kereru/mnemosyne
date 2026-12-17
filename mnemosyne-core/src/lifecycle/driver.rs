//! One SQLite call enters Rust. All statements inside it use the host SQLite
//! API on the callback's borrowed handle, never a CPython struct or a second VFS.
use super::*;
use crate::types::MnemosyneError;
use graph_write::{Fields, Metadata, Record};
use pyo3::exceptions::{PyKeyError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use rusqlite::functions::FunctionFlags;
use rusqlite::{ffi, ErrorCode};
use std::cell::{Cell, RefCell};
use std::os::raw::{c_char, c_int};
use std::sync::{Arc, Mutex, OnceLock};

pyo3::import_exception!(sqlite3, IntegrityError);
pyo3::import_exception!(sqlite3, OperationalError);
pyo3::import_exception!(sqlite3, DatabaseError);

impl From<WriteError> for PyErr {
    fn from(err: WriteError) -> Self {
        match err {
            WriteError::Invalid(message) => PyValueError::new_err(message),
            WriteError::Missing(message) => PyKeyError::new_err(message),
            WriteError::Sql(err) => sql_error(err),
            WriteError::Io(err) => err.into(),
        }
    }
}

pub(super) fn sql_error(err: rusqlite::Error) -> PyErr {
    match err.sqlite_error_code() {
        Some(ErrorCode::ConstraintViolation) => IntegrityError::new_err(err.to_string()),
        Some(
            ErrorCode::DatabaseCorrupt
            | ErrorCode::NotADatabase
            | ErrorCode::AuthorizationForStatementDenied,
        ) => DatabaseError::new_err(err.to_string()),
        _ => OperationalError::new_err(err.to_string()),
    }
}

// libsqlite3-sys dispatches through a process-wide function table. Refuse to
// replace it if another SQLite runtime attempts to load the same extension.
static HOST: OnceLock<usize> = OnceLock::new();

struct Session {
    conn: Mutex<Connection>,
    syntax: crate::code::SyntaxCache,
}

// Only the Python owner holds a strong reference between calls. Keeping the
// cache in SQLite itself would create a cycle: unfinalized statements delay close.
#[pyclass(frozen)]
pub struct StatementCache {
    _cache: Arc<Session>,
    _owner: PyObject,
}

#[no_mangle]
unsafe extern "C" fn sqlite3_extension_init(
    handle: *mut ffi::sqlite3,
    _message: *mut *mut c_char,
    api: *mut ffi::sqlite3_api_routines,
) -> c_int {
    std::panic::catch_unwind(|| {
        if handle.is_null() || api.is_null() {
            return ffi::SQLITE_ERROR;
        }
        let owner = INSTALLING.get();
        if owner == 0 {
            return ffi::SQLITE_ERROR;
        }
        let host = HOST.get_or_init(|| {
            if ffi::rusqlite_extension_init2(api).is_ok() {
                api as usize
            } else {
                0
            }
        });
        if *host != api as usize {
            return ffi::SQLITE_ERROR;
        }
        // from_handle does not own or close the host. Only the function on
        // this handle may access the cache, while its SQLite VM is running.
        let installed = Connection::from_handle(handle).and_then(|conn| {
            conn.set_prepared_statement_cache_capacity(64);
            projection::register(&conn)?;
            let cache = Arc::new(Session {
                conn: Mutex::new(conn),
                syntax: Default::default(),
            });
            let weak = Arc::downgrade(&cache);
            cache
                .conn
                .lock()
                .map_err(|_| rusqlite::Error::InvalidQuery)?
                .create_scalar_function(
                    "mnemosyne_dispatch",
                    0,
                    FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DIRECTONLY,
                    move |ctx| {
                        CALL.with(|slot| {
                            if !matches!(*slot.borrow(), Some(Call::Pending(id, _)) if id == owner)
                            {
                                return Err(rusqlite::Error::InvalidQuery);
                            }
                            let Some(Call::Pending(_, work)) = slot.replace(Some(Call::Running))
                            else {
                                return Err(rusqlite::Error::InvalidQuery);
                            };
                            let result = if let Some(cache) = weak.upgrade() {
                                let conn = cache
                                    .conn
                                    .try_lock()
                                    .map_err(|_| rusqlite::Error::InvalidQuery)?;
                                work(&Db {
                                    syntax: Some(&cache.syntax),
                                    ..Db::new(&conn)
                                })
                            } else {
                                // A direct sqlite3 caller may elect not to retain the cache.
                                let conn = unsafe { ctx.get_connection()? };
                                work(&Db::new(&conn))
                            };
                            slot.replace(Some(Call::Finished(result)));
                            Ok(0_i64)
                        })
                    },
                )?;
            CACHE.set(Some(cache));
            Ok(())
        });
        if installed.is_ok() {
            ffi::SQLITE_OK
        } else {
            ffi::SQLITE_ERROR
        }
    })
    .unwrap_or(ffi::SQLITE_ERROR)
}

/// Called only on a fresh private connection, before it is published to callers.
#[pyfunction]
pub fn install_sqlite_driver(conn: &PyAny) -> PyResult<StatementCache> {
    let path = conn
        .py()
        .import("mnemosyne_core.mnemosyne_core")?
        .getattr("__file__")?;
    if INSTALLING.get() != 0 {
        return Err(invalid("recursive SQLite initialization").into());
    }
    conn.call_method1("enable_load_extension", (true,))?;
    // Identity only, never dereferenced. A trace hook cannot redirect a pending
    // request by running the same dispatch statement on another connection.
    INSTALLING.set(conn.as_ptr() as usize);
    let installed = conn.call_method1("load_extension", (path,));
    INSTALLING.set(0);
    let cache = CACHE.take();
    conn.call_method1("enable_load_extension", (false,))?;
    installed?;
    Ok(StatementCache {
        _cache: cache
            .ok_or_else(|| PyRuntimeError::new_err("SQLite host API was not initialized"))?,
        _owner: conn.into(),
    })
}

/// A standalone file API may be called before the first KnowledgeGraph opens.
pub(crate) fn ensure_sqlite() -> Result<(), MnemosyneError> {
    if HOST.get().is_some_and(|host| *host != 0) {
        return Ok(());
    }
    Python::with_gil(|py| -> PyResult<()> {
        let conn = py
            .import("sqlite3")?
            .call_method1("connect", (":memory:",))?;
        let installed = install_sqlite_driver(conn).map(drop);
        conn.call_method0("close")?;
        installed
    })
    .map_err(|e| MnemosyneError::InvalidInput(e.to_string()))
}

// SQL text and parameters cannot initiate a write. Only a synchronous PyO3
// caller can supply one operation; consume it before entering any trigger.
type Work = Box<dyn FnOnce(&Db<'_>) -> PyResult<Response>>;
enum Call {
    Pending(usize, Work),
    Running,
    Finished(PyResult<Response>),
}
pub(super) enum Response {
    Applied(String),
    Watched(String, Option<Box<project_index::Resident>>),
    Maintenance(watch::Backfill),
    Migrated(Option<String>),
    Backup(String),
    ProjectJson(String),
    ScopeId(Option<String>),
    Scopes(Vec<registry::ScopeRow>),
    Visible(Vec<Option<String>>),
    Removed(bool),
    Count(usize),
    Rendered(wiki::Snapshot),
    Written(Option<graph_write::Metadata>),
    Read(crate::graph_read::Output),
}
thread_local! {
    static INSTALLING: Cell<usize> = const { Cell::new(0) };
    static CACHE: RefCell<Option<Arc<Session>>> = const { RefCell::new(None) };
    static CALL: RefCell<Option<Call>> = const { RefCell::new(None) };
}

pub(super) fn run(
    conn: &PyAny,
    work: impl FnOnce(&Db<'_>) -> PyResult<Response> + 'static,
) -> PyResult<Response> {
    CALL.with(|slot| {
        if slot.borrow().is_some() {
            return Err(invalid("recursive SQLite dispatch").into());
        }
        slot.replace(Some(Call::Pending(conn.as_ptr() as usize, Box::new(work))));
        let call = conn.call_method1("execute", ("SELECT mnemosyne_dispatch()",));
        let response = slot.take();
        call?.call_method0("fetchone")?;
        match response {
            Some(Call::Finished(result)) => result,
            _ => Err(PyRuntimeError::new_err(
                "SQLite driver did not execute the request",
            )),
        }
    })
}

/// The trusted in-process manager can store isolated scopes; the CLI cannot.
#[pyfunction]
#[pyo3(signature = (conn, operation, args, *, parent_id=None, cascade=false))]
pub fn graph_registry(
    conn: &PyAny,
    operation: String,
    args: Vec<String>,
    parent_id: Option<String>,
    cascade: bool,
) -> PyResult<PyObject> {
    use Response::*;
    let result = run(conn, move |db| {
        let op = operation.as_str();
        Ok(match (op, args.as_slice()) {
            ("register", [hash, name, path, domain, metadata]) => ScopeId(Some(
                db.register_project(hash, name, path, domain, metadata)?,
            )),
            ("unregister", [hash]) => {
                Removed(db.transaction(false, || db.unregister_project(hash))?)
            }
            ("migrate", []) => Count(db.migrate_projects()?),
            ("list", []) => ProjectJson(encode(&Value::Array(db.projects(None)?))?),
            ("hash" | "name", [key]) => {
                ProjectJson(encode(&db.project(op, key)?.unwrap_or(Value::Null))?)
            }
            ("path", [path]) => ScopeId(
                db.project(op, path)?
                    .and_then(|row| row["scope_id"].as_str().map(str::to_owned)),
            ),
            ("create", [kind, name, channel, metadata]) => Scopes(vec![db
                .transaction(false, || {
                    db.insert_scope(kind, name, parent_id.as_deref(), channel, metadata)
                })?]),
            ("delete", [id]) => Removed(db.delete_scope(id, cascade)?),
            ("visible", [id]) => Visible(db.visible_ids(id)?),
            ("find", [name, kind]) => Scopes(db.scope_rows(op, name, Some(kind), false)?),
            ("find" | "get" | "ancestors" | "children" | "descendants" | "siblings", [key]) => {
                Scopes(db.scope_rows(op, key, None, false)?)
            }
            _ => return Err(invalid("unknown registry operation or invalid arguments").into()),
        })
    })?;
    let py = conn.py();
    Ok(match result {
        ScopeId(id) => id.into_py(py),
        ProjectJson(json) => json.into_py(py),
        Scopes(rows) => rows.into_py(py),
        Visible(ids) => ids.into_py(py),
        Removed(ok) => ok.into_py(py),
        Count(n) => n.into_py(py),
        _ => return Err(invalid("unexpected SQLite driver response").into()),
    })
}

/// Make an independently restorable snapshot on the caller's SQLite runtime.
#[pyfunction]
pub fn backup_graph(conn: &PyAny) -> PyResult<String> {
    match run(conn, |db| Ok(Response::Backup(backup::graph(db.conn)?)))? {
        Response::Backup(path) => Ok(path),
        _ => Err(invalid("unexpected SQLite driver response").into()),
    }
}

/// Migrate an existing graph only. Fresh database bootstrap is separate.
#[pyfunction]
pub fn migrate_graph(conn: &PyAny) -> PyResult<Option<String>> {
    match run(conn, |db| Ok(Response::Migrated(db.migrate_graph()?)))? {
        Response::Migrated(path) => Ok(path),
        _ => Err(invalid("unexpected SQLite driver response").into()),
    }
}

/// The Python caller retains its write lock and owns staging and publication.
#[pyfunction]
pub fn render_lifecycle_wiki(
    conn: &PyAny,
    database_key: String,
) -> PyResult<(String, i64, usize, usize)> {
    match run(conn, move |db| {
        Ok(Response::Rendered(db.render_wiki(&database_key)?))
    })? {
        Response::Rendered(snapshot) => Ok((
            snapshot.text,
            snapshot.generation,
            snapshot.entities,
            snapshot.relations,
        )),
        _ => Err(invalid("unexpected SQLite driver response").into()),
    }
}

/// Apply one canonical v1 request using an initialized KnowledgeGraph connection.
#[pyfunction]
#[pyo3(signature = (conn, request_json, *, emit_delta=true))]
pub fn lifecycle_apply(conn: &PyAny, request_json: String, emit_delta: bool) -> PyResult<String> {
    let response = run(conn, move |db| {
        let db = Db { emit_delta, ..*db };
        let request = parse(&request_json)?;
        Ok(Response::Applied(
            db.apply_request(&request, &request_json)?,
        ))
    })?;
    match response {
        Response::Applied(result) => Ok(result),
        _ => Err(invalid("unexpected SQLite driver response").into()),
    }
}

#[pyfunction]
#[pyo3(signature = (conn, kind, create, record, properties, stamp, scope_id, channel, content_hash, skip_unchanged))]
pub fn write_graph_record(
    conn: &PyAny,
    kind: &str,
    create: bool,
    record: &PyAny,
    properties: String,
    stamp: String,
    scope_id: Option<String>,
    channel: Option<String>,
    content_hash: Option<String>,
    skip_unchanged: bool,
) -> PyResult<Option<Metadata>> {
    let field = |name| record.getattr(name)?.extract::<String>();
    let fields = match kind {
        "entity" => Fields::Entity(field("type")?, field("name")?),
        "relation" if create => Fields::Relation(
            field("source_id")?,
            field("target_id")?,
            field("relation_type")?,
        ),
        "relation" => Fields::RelationUpdate,
        _ => return Err(invalid("unknown graph record kind").into()),
    };
    let record = Record {
        id: field("id")?,
        fields,
        create,
        properties,
        stamp,
        scope_id,
        channel,
        content_hash,
        skip_unchanged,
    };
    match run(conn, move |db| {
        Ok(Response::Written(
            db.transaction(false, || record.write(db))?,
        ))
    })? {
        Response::Written(result) => Ok(result),
        _ => Err(invalid("unexpected SQLite driver response").into()),
    }
}
