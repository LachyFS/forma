//! A folder for downloaded packages that other accounts cannot change.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

/// The packages folder in this user's cache.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn packages() -> Result<PathBuf> {
    let folder = cache_folder(|name| std::env::var_os(name).map(PathBuf::from))
        .context("Updates need a home folder. Set HOME, then restart Supersolid.")?
        .join("supersolid-updates");
    ensure_private(&folder)?;
    Ok(folder)
}

/// `$XDG_CACHE_HOME`, or `~/.cache` without it. The specification says to
/// ignore relative paths.
fn cache_folder(variable: impl Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    let folder = |name| variable(name).filter(|path| path.is_absolute());
    folder("XDG_CACHE_HOME").or_else(|| Some(folder("HOME")?.join(".cache")))
}

/// Create `folder` for this user alone, or check that an existing one is
/// this user's and that nobody else can write to it.
fn ensure_private(folder: &Path) -> Result<()> {
    if let Some(parent) = folder.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Could not create {}", parent.display()))?;
    }
    match fs::DirBuilder::new().mode(0o700).create(folder) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(error).with_context(|| format!("Could not create {}", folder.display()));
        }
        _ => {}
    }
    // Not `metadata`: a link could point into somebody else's folder.
    let found = fs::symlink_metadata(folder)?;
    // A file this process creates belongs to the user it runs as.
    let ours = found.is_dir()
        && found.mode() & 0o022 == 0
        && tempfile::NamedTempFile::new_in(folder)
            .and_then(|file| file.as_file().metadata())
            .is_ok_and(|file| file.uid() == found.uid());
    ensure!(
        ours,
        "Updates need a folder that only you can change. Delete {}, then restart Supersolid.",
        folder.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{cache_folder, ensure_private};
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
        path::PathBuf,
    };

    #[test]
    fn packages_wait_in_a_folder_only_this_user_can_change() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("cache/updates");
        ensure_private(&folder).unwrap();
        assert_eq!(fs::metadata(&folder).unwrap().mode() & 0o777, 0o700);
        // Every later update uses the same folder.
        ensure_private(&folder).unwrap();
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);

        for writable in [0o770, 0o707, 0o1777] {
            fs::set_permissions(&folder, fs::Permissions::from_mode(writable)).unwrap();
            let error = ensure_private(&folder).unwrap_err().to_string();
            assert!(error.contains("only you can change"), "{error}");
        }

        let link = root.path().join("link");
        std::os::unix::fs::symlink(root.path(), &link).unwrap();
        assert!(ensure_private(&link).is_err());
        let file = root.path().join("file");
        fs::write(&file, b"").unwrap();
        assert!(ensure_private(&file).is_err());
    }

    #[test]
    fn the_cache_folder_follows_the_xdg_specification() {
        let find = |xdg: Option<&str>, home: Option<&str>| {
            cache_folder(|name| {
                match name {
                    "XDG_CACHE_HOME" => xdg,
                    _ => home,
                }
                .map(PathBuf::from)
            })
        };
        assert_eq!(find(Some("/c"), Some("/home/a")), Some("/c".into()));
        assert_eq!(find(None, Some("/home/a")), Some("/home/a/.cache".into()));
        assert_eq!(
            find(Some("c"), Some("/home/a")),
            Some("/home/a/.cache".into())
        );
        assert_eq!(find(None, None), None);
    }
}
