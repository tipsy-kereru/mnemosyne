//! Filesystem publication for the standalone CLI. The graph commits independently.
use super::*;
use crate::{resolved_name, Result};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

#[cfg(windows)]
fn replace_index(source: &Path, index: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let (from, to) = (wide(source), wide(index));
    // Both NUL-terminated paths live through this synchronous, same-volume call.
    if unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_index(source: &Path, index: &Path) -> io::Result<()> {
    fs::rename(source, index)?;
    File::open(index.parent().unwrap())?.sync_all()
}

fn stage_index(path: &Path, text: &str) -> io::Result<()> {
    let mut options = File::options();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.create_new(true).write(true).open(path)?;
    #[cfg(windows)]
    {
        // Match the existing Python UTF-8 text writer without copying the snapshot.
        let mut out = io::BufWriter::new(&mut file);
        for line in text.split_terminator('\n') {
            out.write_all(line.as_bytes())?;
            out.write_all(b"\r\n")?;
        }
        out.flush()?;
    }
    #[cfg(not(windows))]
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

fn reject_link(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    let linked = std::os::windows::fs::MetadataExt::file_attributes(&metadata) & 0x400 != 0;
    #[cfg(not(windows))]
    let linked = metadata.is_symlink();
    if linked {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("linked wiki path: {}", path.display()),
        ));
    }
    Ok(())
}

fn retire_pages(root: &Path, stage: &Path, index: &Path) -> io::Result<()> {
    let mut retired = Vec::new();
    if index.try_exists()? {
        reject_link(index)?;
        let text = fs::read_to_string(index)?;
        let mut sections = text.splitn(3, "---");
        let header = sections.nth(1).unwrap_or_default();
        if sections.next().is_none() || !header.lines().any(|s| s == "page_type: lifecycle-index") {
            retired.push(index.to_owned());
        }
    }
    for dir in ["entities", "sources"] {
        let dir = root.join(dir);
        if !dir.try_exists()? {
            continue;
        }
        for entry in WalkDir::new(dir).follow_root_links(false) {
            let entry = entry?;
            let path = entry.path();
            reject_link(path)?;
            if entry.file_type().is_file()
                && path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("md"))
                && fs::read_to_string(path)?.contains("<!-- MNEMOSYNE:GENERATED:START -->")
            {
                retired.push(entry.into_path());
            }
        }
    }
    if retired.is_empty() {
        return Ok(());
    }
    let history = root.join(".lifecycle-history");
    fs::create_dir_all(&history)?;
    reject_link(&history)?;
    let archive = history.join(stage.file_name().unwrap());
    fs::create_dir(&archive)?;
    for old in retired {
        let dest = archive.join(old.strip_prefix(root).unwrap());
        fs::create_dir_all(dest.parent().unwrap())?;
        if old == index {
            // Keep the prior index readable until the single atomic replacement.
            fs::copy(&old, &dest)?;
            File::options().write(true).open(&dest)?.sync_all()?;
        } else {
            fs::rename(old, dest)?;
        }
    }
    Ok(())
}

impl Db<'_> {
    pub(super) fn rebuild_wiki(&self, db_path: &Path, root: &Path) -> Result<Value> {
        // First publication enables generation tracking for legacy graph mutations.
        self.transaction(true, || {
            if self.generation()? == 0 {
                self.bump(false)?;
            }
            self.write_one("UPDATE lifecycle_state SET wiki_dirty=1 WHERE id=1", ())
        })?;
        let db_path = db_path.canonicalize()?;
        let root = match root.strip_prefix("~") {
            Ok(tail) => std::env::home_dir()
                .ok_or("no home directory for wiki root")?
                .join(tail),
            Err(_) => PathBuf::from(root),
        };
        fs::create_dir_all(&root)?;
        let root = root.canonicalize()?;
        let index = root.join("index.md");
        if index.try_exists()? && index.canonicalize()? == db_path {
            return Err("wiki index cannot overwrite the graph database".into());
        }
        let name = resolved_name(&index)?;
        let snapshot = self.render_wiki(&sha256(&resolved_name(&db_path)?))?;
        let stage = tempfile::Builder::new()
            .prefix(".lifecycle-build-")
            .tempdir_in(&root)?;
        stage_index(&stage.path().join("index.md"), &snapshot.text)?;
        self.publish_wiki(snapshot.generation, &root, stage.path(), &index)?;
        Ok(
            json!({"status":"rebuilt", "generation":snapshot.generation, "wiki_dirty":false,
                  "paths":[name], "entities":snapshot.entities, "relations":snapshot.relations}),
        )
    }

    fn publish_wiki(
        &self,
        generation: i64,
        root: &Path,
        stage: &Path,
        index: &Path,
    ) -> WriteResult<()> {
        self.transaction(true, || {
            if self.generation()? != generation {
                return Err(invalid(
                    "graph changed during wiki generation; rebuild again",
                ));
            }
            retire_pages(root, stage, index)?;
            replace_index(&stage.join("index.md"), index)?;
            self.write_one("UPDATE lifecycle_state SET wiki_dirty=0 WHERE id=1", ())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_change_during_render_does_not_publish_or_retire_notes() {
        let conn = Connection::open_in_memory().unwrap();
        migration::initialize(&conn).unwrap();
        let db = Db {
            conn: &conn,
            emit_delta: false,
        };
        let root = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir_in(root.path()).unwrap();
        let index = root.path().join("index.md");
        fs::write(&index, "manual notes").unwrap();
        db.bump(true).unwrap();
        let snapshot = db.render_wiki("test").unwrap();
        stage_index(&stage.path().join("index.md"), &snapshot.text).unwrap();
        conn.execute("INSERT INTO entities (id,type,name,created_at,updated_at) VALUES ('a','test','new','','')", ()).unwrap();
        let err = db
            .publish_wiki(snapshot.generation, root.path(), stage.path(), &index)
            .unwrap_err();
        assert!(err.to_string().contains("graph changed"));
        assert_eq!(fs::read_to_string(index).unwrap(), "manual notes");
        assert!(!root.path().join(".lifecycle-history").exists());
        assert_eq!(
            db.state().unwrap(),
            json!({"generation":2,"wiki_dirty":true})
        );
    }
}
