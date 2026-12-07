// Copyright 2026 Victor Stewart
// SPDX-License-Identifier: Apache-2.0

//! Host filesystem helpers shared by the Linux backend and the macOS/Windows
//! workers for handling content produced by (untrusted) builds.

use anyhow::{bail, Context, Result};
use std::fs;
use std::path::{Component, Path};
use tar::Archive;

/// Unpacks a workspace archive into `destination` without ever writing outside
/// it.
///
/// Entries must use relative paths without `..`, and no existing component of
/// an entry's parent chain below `destination` may be a symlink: otherwise an
/// archive containing `a -> /outside` followed by `a/file` would write through
/// the link onto the host.
pub(crate) fn unpack_tar_archive<R: std::io::Read>(
    reader: R,
    archive_path: &Path,
    destination: &Path,
) -> Result<()> {
    let mut archive = Archive::new(reader);
    for entry in archive
        .entries()
        .with_context(|| format!("failed to read tar archive {}", archive_path.display()))?
    {
        let mut entry = entry
            .with_context(|| format!("failed to read tar entry from {}", archive_path.display()))?;
        let entry_path = entry
            .path()
            .with_context(|| {
                format!(
                    "failed to read tar entry path from {}",
                    archive_path.display()
                )
            })?
            .into_owned();
        for component in entry_path.components() {
            match component {
                Component::Normal(_) | Component::CurDir => {}
                Component::RootDir | Component::ParentDir | Component::Prefix(_) => {
                    bail!(
                        "workspace archive {} contained an unsafe path {}",
                        archive_path.display(),
                        entry_path.display()
                    );
                }
            }
        }
        if let Some(parent) = entry_path.parent() {
            reject_symlinked_components(destination, parent).with_context(|| {
                format!(
                    "workspace archive {} entry {} would be unpacked through a symlink",
                    archive_path.display(),
                    entry_path.display()
                )
            })?;
        }
        let unpacked = entry.unpack_in(destination).with_context(|| {
            format!(
                "failed to unpack {} entry {} into {}",
                archive_path.display(),
                entry_path.display(),
                destination.display()
            )
        })?;
        if !unpacked {
            bail!(
                "workspace archive {} contained an unsafe path {}",
                archive_path.display(),
                entry_path.display()
            );
        }
    }
    Ok(())
}

/// Fails if any existing component of `root/relative` below `root` is a
/// symlink. Components that do not exist yet are fine.
pub(crate) fn reject_symlinked_components(root: &Path, relative: &Path) -> Result<()> {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        match component {
            Component::CurDir => continue,
            Component::Normal(part) => current.push(part),
            Component::RootDir | Component::ParentDir | Component::Prefix(_) => {
                bail!(
                    "path {} must stay below {}",
                    relative.display(),
                    root.display()
                )
            }
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                bail!("{} is a symlink", current.display())
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to inspect {}", current.display()))
            }
        }
    }
    Ok(())
}

/// Fails unless `path` lies below `root` with no symlink among the directories
/// between them. The final component may be a symlink: the copy helpers
/// recreate a symlink rather than follow it.
pub(crate) fn reject_symlinked_parents(root: &Path, path: &Path) -> Result<()> {
    let relative = path
        .strip_prefix(root)
        .with_context(|| format!("{} is not below {}", path.display(), root.display()))?;
    match relative.parent() {
        Some(parent) => reject_symlinked_components(root, parent),
        None => Ok(()),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tar::{Builder, EntryType, Header};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "metalor-fs-safety-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn append_symlink(builder: &mut Builder<Vec<u8>>, path: &str, target: &Path) {
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        builder.append_link(&mut header, path, target).unwrap();
    }

    fn append_file(builder: &mut Builder<Vec<u8>>, path: &str, data: &[u8]) {
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Regular);
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        builder.append_data(&mut header, path, data).unwrap();
    }

    #[test]
    fn unpack_refuses_to_write_through_archive_symlinks() {
        let base = unique_temp_dir("symlink-escape");
        let outside = base.join("host-outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("victim"), b"original").unwrap();

        for victim_entry in ["a/victim", "a/newdir/victim"] {
            let workspace = base.join(format!("workspace-{}", victim_entry.len()));
            fs::create_dir_all(&workspace).unwrap();
            let mut builder = Builder::new(Vec::new());
            append_symlink(&mut builder, "a", &outside);
            append_file(&mut builder, victim_entry, b"OVERWRITTEN");
            let bytes = builder.into_inner().unwrap();

            let result = unpack_tar_archive(bytes.as_slice(), Path::new("evil.tar"), &workspace);
            assert!(result.is_err(), "{victim_entry} unpacked through a symlink");
            assert_eq!(fs::read(outside.join("victim")).unwrap(), b"original");
            assert!(!outside.join("newdir").exists());
        }
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn unpack_keeps_regular_trees_and_contained_symlinks() {
        let workspace = unique_temp_dir("regular-tree");
        let mut builder = Builder::new(Vec::new());
        append_file(&mut builder, "src/main.rs", b"fn main() {}\n");
        append_symlink(&mut builder, "src/alias.rs", Path::new("main.rs"));
        append_file(&mut builder, "./README", b"readme\n");
        let bytes = builder.into_inner().unwrap();

        unpack_tar_archive(bytes.as_slice(), Path::new("ok.tar"), &workspace).unwrap();
        assert_eq!(
            fs::read(workspace.join("src/alias.rs")).unwrap(),
            b"fn main() {}\n"
        );
        assert_eq!(fs::read(workspace.join("README")).unwrap(), b"readme\n");
        fs::remove_dir_all(&workspace).unwrap();
    }

    #[test]
    fn rejects_paths_whose_parent_directories_include_a_symlink() {
        use std::os::unix::fs::symlink;

        let root = unique_temp_dir("symlinked-parents");
        let outside = unique_temp_dir("symlinked-parents-outside");
        fs::write(outside.join("secret"), b"host").unwrap();
        fs::create_dir_all(root.join("real")).unwrap();
        symlink(&outside, root.join("out")).unwrap();
        symlink("real", root.join("relative")).unwrap();

        for escaped in ["out/secret", "relative/file", "out/missing/file"] {
            assert!(
                reject_symlinked_parents(&root, &root.join(escaped)).is_err(),
                "{escaped} was accepted"
            );
        }
        for allowed in ["real/file", "out", "missing/file", "file"] {
            reject_symlinked_parents(&root, &root.join(allowed)).unwrap();
        }
        assert!(reject_symlinked_parents(&root, &outside.join("secret")).is_err());
        fs::remove_dir_all(&root).unwrap();
        fs::remove_dir_all(&outside).unwrap();
    }
}
