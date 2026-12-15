//! Convert between Python values and the shared graph reader on the caller's handle.
use super::*;
use crate::graph_read::{read, Filters, Output};
use driver::Response;
use pyo3::prelude::*;

#[pyfunction]
#[pyo3(signature = (conn, operation, args, scopes=None, channel=None, after=None, before=None))]
pub fn read_graph(
    conn: &PyAny,
    operation: String,
    args: Vec<String>,
    scopes: Option<Vec<Option<String>>>,
    channel: Option<String>,
    after: Option<String>,
    before: Option<String>,
) -> PyResult<PyObject> {
    if matches!(operation.as_str(), "stats" | "history" | "scope")
        && (scopes.is_some() || channel.is_some() || after.is_some() || before.is_some())
    {
        return Err(invalid("unsupported graph read filters").into());
    }
    let filters = Filters {
        scopes,
        channel,
        after,
        before,
    };
    let result = driver::run(conn, move |db| {
        read(db.conn, &operation, &args, &filters)
            .map(Response::Read)
            .map_err(driver::sql_error)
    })?;
    let py = conn.py();
    let Response::Read(rows) = result else {
        return Err(invalid("unexpected SQLite driver response").into());
    };
    Ok(match rows {
        Output::Entities(rows) => rows.into_py(py),
        Output::Relations(rows) => rows.into_py(py),
        Output::Hits(rows) => rows.into_py(py),
        Output::History(rows) => rows.into_py(py),
        Output::Scopes(rows) => rows.into_py(py),
        Output::Path(ids, labels) => (ids, labels).into_py(py),
        Output::Stats(n, edges, counts, unique, components) => {
            (n, edges, counts, unique, components).into_py(py)
        }
        Output::Missing => py.None(),
    })
}
