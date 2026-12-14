//! Shared by the iOS embedded agent and engine. Keep the container layout in
//! sync with LocalPaths.dataDirectory and LocalPaths.documents.

use std::path::Path;

use serde_json::Value;
use uuid::Uuid;

pub(super) struct Documents<'a> {
    applications: &'a str,
    pub(super) root: String,
}

// Foundation and filesystem paths can spell the same /var mount differently.
fn normalized(path: &str) -> &str {
    path.strip_prefix("/private")
        .filter(|rest| rest.starts_with("/var/"))
        .unwrap_or(path)
}

impl<'a> Documents<'a> {
    pub(super) fn from_data_dir(dir: &'a Path) -> Option<Self> {
        let home = dir
            .to_str()?
            .strip_suffix("/Library/Application Support/fluxdown")?;
        let (applications, id) = normalized(home).rsplit_once('/')?;
        if !dir.is_absolute() || !applications.ends_with("/Containers/Data/Application") {
            return None;
        }
        Uuid::try_parse(id).ok()?;
        Some(Self {
            applications,
            root: format!("{home}/Documents"),
        })
    }

    pub(super) fn rebase(&self, path: &str) -> Option<String> {
        let relative = normalized(path)
            .strip_prefix(self.applications)?
            .strip_prefix('/')?;
        let (id, rest) = relative.split_once('/')?;
        if id.len() != 36 || Uuid::try_parse(id).is_err() {
            return None;
        }
        let suffix = rest.strip_prefix("Documents")?;
        if !(suffix.is_empty() || suffix.starts_with('/'))
            || suffix.split('/').any(|part| part == "..")
            || path.strip_prefix(&self.root) == Some(suffix)
        {
            return None;
        }
        Some(format!("{}{suffix}", self.root))
    }

    pub(super) fn rebase_value(&self, value: &mut Value) -> bool {
        if let Value::String(path) = value
            && let Some(new) = self.rebase(path)
        {
            *path = new;
            return true;
        }
        false
    }

    pub(super) fn rebase_categories(&self, list: &mut Value) -> bool {
        let mut changed = false;
        if let Value::Array(entries) = list {
            for entry in entries {
                if let Some(dir) = entry.get_mut("saveDir") {
                    changed |= self.rebase_value(dir);
                }
            }
        }
        changed
    }
}
