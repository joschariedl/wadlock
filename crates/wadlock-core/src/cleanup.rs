//! Explicit, opt-in deletion of all WADlock-owned local data.
//!
//! Used by the in-app "Delete all WADlock data" action and the hidden
//! `--delete-all-data` CLI flag that installers call after the user opts in
//! during uninstall. Only WADlock-owned folders and profile shortcuts are
//! removed; mod, map and game files added from elsewhere are never touched.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::desktop;
use crate::model::Profile;
use crate::paths::AppPaths;

/// Result of deleting all WADlock-owned data.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DataDeletionSummary {
    pub removed_roots: Vec<PathBuf>,
    pub removed_shortcuts: usize,
}

/// Permanently remove WADlock's config, data and cache folders plus the
/// profile shortcuts listed in `profiles` (and any WADlock-named Linux profile
/// shortcuts still present in the applications folder).
pub fn delete_all_data(paths: &AppPaths, profiles: &[Profile]) -> Result<DataDeletionSummary> {
    let mut summary = DataDeletionSummary::default();

    for profile in profiles {
        if let Some(file) = profile.desktop.desktop_file.as_ref()
            && file.exists()
            && desktop::remove_desktop(paths, &profile.id, file)
                .with_context(|| format!("Couldn't remove profile shortcut {}", file.display()))?
        {
            summary.removed_shortcuts += 1;
        }
        if let Some(file) = profile.desktop.desktop_folder_file.as_ref()
            && file.exists()
            && desktop::remove_desktop_folder_shortcut(paths, &profile.id, file)
                .with_context(|| format!("Couldn't remove desktop shortcut {}", file.display()))?
        {
            summary.removed_shortcuts += 1;
        }
    }

    // Linux keeps profile .desktop entries in the shared applications folder.
    // Remove WADlock-named profile entries even if their profile record is gone.
    #[cfg(target_os = "linux")]
    if let Ok(entries) = fs::read_dir(&paths.desktop_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("wadlock-")
                && name.ends_with(".desktop")
                && path.is_file()
                && desktop::remove_desktop(paths, "", &path).with_context(|| {
                    format!("Couldn't remove profile shortcut {}", path.display())
                })?
            {
                summary.removed_shortcuts += 1;
            }
        }
    }

    let mut roots = Vec::new();
    for root in [&paths.config_dir, &paths.data_dir, &paths.cache_dir] {
        if !roots.contains(root) {
            roots.push(root.clone());
        }
    }
    for root in roots {
        if remove_wadlock_root(&root)? {
            summary.removed_roots.push(root);
        }
    }

    Ok(summary)
}

/// Remove one WADlock-owned root without following symbolic links. Refuses
/// filesystem roots and empty paths so a misconfigured path can never become a
/// broad recursive delete.
fn remove_wadlock_root(root: &Path) -> Result<bool> {
    if root.as_os_str().is_empty() || root.parent().is_none() {
        bail!(
            "Refusing to delete unsafe WADlock data path: {}",
            root.display()
        );
    }
    let meta = match fs::symlink_metadata(root) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(err).with_context(|| format!("Couldn't inspect {}", root.display()));
        }
    };
    if meta.file_type().is_symlink() {
        fs::remove_file(root).with_context(|| format!("Couldn't remove {}", root.display()))?;
    } else if meta.is_dir() {
        fs::remove_dir_all(root).with_context(|| format!("Couldn't delete {}", root.display()))?;
    } else {
        fs::remove_file(root).with_context(|| format!("Couldn't remove {}", root.display()))?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delete_all_data_removes_wadlock_roots_and_shortcuts_but_keeps_external_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::assemble(
            dir.path().join("config"),
            dir.path().join("data"),
            dir.path().join("cache"),
            dir.path().join("applications"),
            dir.path().join("desktop"),
        );
        paths.ensure().unwrap();

        fs::write(paths.config_dir.join("state.json"), b"{}").unwrap();
        fs::create_dir_all(paths.profiles_dir.join("demo")).unwrap();
        fs::write(paths.profiles_dir.join("demo").join("save.dat"), b"save").unwrap();
        fs::write(paths.cache_dir.join("cached.bin"), b"cache").unwrap();
        let external = dir.path().join("external-mod.pk3");
        fs::write(&external, b"not owned by WADlock").unwrap();

        #[cfg(target_os = "linux")]
        {
            fs::create_dir_all(&paths.desktop_dir).unwrap();
            fs::write(
                paths.desktop_dir.join("wadlock-demo-12345678.desktop"),
                b"[Desktop Entry]\n",
            )
            .unwrap();
            fs::write(paths.desktop_dir.join("unrelated.desktop"), b"keep").unwrap();
        }

        let summary = delete_all_data(&paths, &[]).unwrap();
        assert!(!paths.config_dir.exists());
        assert!(!paths.data_dir.exists());
        assert!(!paths.cache_dir.exists());
        assert!(external.exists());
        assert!(summary.removed_roots.len() >= 2);

        #[cfg(target_os = "linux")]
        {
            assert!(
                !paths
                    .desktop_dir
                    .join("wadlock-demo-12345678.desktop")
                    .exists()
            );
            assert!(paths.desktop_dir.join("unrelated.desktop").exists());
            assert_eq!(summary.removed_shortcuts, 1);
        }

        // Repeating the deletion is a safe no-op.
        let again = delete_all_data(&paths, &[]).unwrap();
        assert!(again.removed_roots.is_empty());
    }
}
