//! Bind an existing file assignment after meeting the member and session grants.

use anyhow::{ensure, Result};
use newt_core::agentic::shepherd::MemberWrites;
use newt_policy::caveats::{Caveats, Scope};
use std::path::Path;

/// Worktree-wide assignments have no finite list of file names. For a file
/// assignment, omit scratch outside the checkout and restrict the actual grant
/// to the same files before constructing the model request.
pub(super) fn bind(workspace: &Path, caveats: &mut Caveats) -> Result<Option<MemberWrites>> {
    let Scope::Only(roots) = &caveats.fs_write else {
        return Ok(None);
    };
    if roots.iter().any(|root| Path::new(root) == workspace) {
        return Ok(None);
    }
    let mut files = Vec::new();
    let mut directory = false;
    for root in roots {
        let full = Path::new(root);
        let Ok(relative) = full.strip_prefix(workspace) else {
            continue;
        };
        let metadata = full.symlink_metadata()?;
        ensure!(
            full.canonicalize()? == full,
            "member target contains a link or alias"
        );
        if metadata.is_dir() {
            directory = true;
            continue;
        }
        ensure!(metadata.is_file(), "member target must be a regular file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(metadata.nlink() == 1, "member target has another hard link");
        }
        let file = relative
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("member target must be UTF-8"))?;
        #[cfg(windows)]
        let file = file.replace('\\', "/");
        #[cfg(not(windows))]
        let file = file.to_owned();
        files.push(file);
    }
    if files.is_empty() {
        return Ok(None);
    }
    ensure!(
        !directory,
        "a file-only assignment cannot include a directory grant"
    );
    let writes = MemberWrites::new(files).map_err(anyhow::Error::msg)?;
    writes
        .restrict(workspace, caveats)
        .map_err(anyhow::Error::msg)?;
    Ok(Some(writes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_file_assignment_drops_scratch_and_rejects_ambiguous_targets() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().canonicalize().unwrap();
        let workspace = root.join("work");
        let file = workspace.join("parser.rs");
        let dir = workspace.join("other");
        let scratch = root.join("scratch");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir(&scratch).unwrap();
        fs::write(&file, "").unwrap();
        let mut grant = Caveats::top();
        let scope = |p: &Path| p.to_str().unwrap().to_owned();
        grant.fs_write = Scope::only([scope(&file), scope(&scratch)]);
        let files = bind(&workspace, &mut grant).unwrap().unwrap();
        assert_eq!(files.paths().collect::<Vec<_>>(), ["parser.rs"]);
        assert_eq!(grant.fs_write, Scope::only([scope(&file)]));
        grant.fs_write = Scope::only([scope(&file), scope(&dir)]);
        assert!(bind(&workspace, &mut grant).is_err());
        grant.fs_write = Scope::only([scope(&dir)]);
        assert!(bind(&workspace, &mut grant).unwrap().is_none());
        grant.fs_write = Scope::only([scope(&workspace)]);
        assert!(bind(&workspace, &mut grant).unwrap().is_none());
        grant.fs_write = Scope::only([scope(&file)]);
        fs::remove_file(&file).unwrap();
        assert!(bind(&workspace, &mut grant).is_err());
        #[cfg(unix)]
        {
            fs::write(&file, "").unwrap();
            let link = workspace.join("other.rs");
            fs::hard_link(&file, &link).unwrap();
            assert!(bind(&workspace, &mut grant).is_err());
            fs::remove_file(&file).unwrap();
            std::os::unix::fs::symlink(&link, &file).unwrap();
            assert!(bind(&workspace, &mut grant).is_err());
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:37 EST | Date: 2026-12-25
