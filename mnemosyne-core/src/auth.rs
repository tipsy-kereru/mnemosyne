//! Resolve validated provider grants without opening a store or caching authority.

use pyo3::exceptions::PyPermissionError;
use pyo3::prelude::*;
use pyo3::types::PyTuple;

#[derive(FromPyObject)]
struct Grant<'a> {
    caller: &'a str,
    app_project: &'a str,
    status: &'a str,
    scope_id: &'a str,
    grant_id: &'a str,
}

/// Match identities literally. Search-text normalization must never affect grants.
#[pyfunction]
pub fn resolve_grants<'a>(
    caller: &str,
    app_project: &str,
    grants: &'a PyTuple,
) -> PyResult<(&'a str, Vec<&'a str>)> {
    let mut scope = None;
    let mut ids = Vec::new();
    let mut denial = "unbound";
    for item in grants {
        let grant: Grant<'_> = item.extract()?;
        if grant.caller != caller || grant.app_project != app_project {
            continue;
        }
        if grant.status != "active" {
            denial = "revoked";
            continue;
        }
        if scope.is_some_and(|id| id != grant.scope_id) {
            return Err(PyPermissionError::new_err("ambiguous"));
        }
        scope = Some(grant.scope_id);
        ids.push(grant.grant_id);
    }
    ids.sort_unstable();
    Ok((scope.ok_or_else(|| PyPermissionError::new_err(denial))?, ids))
}
