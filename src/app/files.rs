//! Files under the data directory. Names come only from numeric reel ids, and
//! nothing outside the directory is ever opened or removed.

use std::{
    io,
    path::{Component, Path, PathBuf},
};

use crate::db::Deleted;

const DIRS: [&str; 4] = ["media", "thumbs", "send", TEMP_DIR];
/// Scratch space for work in progress, such as extracted audio.
const TEMP_DIR: &str = "tmp";
const TEMP_PREFIX: &str = "work-";

/// Extensions a reel's media may be stored with, and how each is served.
const TYPES: [(&str, &str); 9] = [
    ("mp4", "video/mp4"),
    ("m4v", "video/mp4"),
    ("mov", "video/quicktime"),
    ("webm", "video/webm"),
    ("mkv", "video/x-matroska"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("png", "image/png"),
    ("webp", "image/webp"),
];

pub fn content_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    TYPES
        .iter()
        .find(|(e, _)| e.eq_ignore_ascii_case(ext))
        .map(|(_, t)| *t)
}

pub fn is_video(path: &str) -> bool {
    content_type(Path::new(path)).is_some_and(|t| t.starts_with("video/"))
}

/// The extension to keep for a local file being imported.
pub fn import_extension(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    TYPES
        .iter()
        .find(|(e, _)| e.eq_ignore_ascii_case(ext))
        .map_or("mp4", |(e, _)| *e)
}

pub fn media_rel(id: i64, ext: &str) -> String {
    format!("media/{id}.{ext}")
}

pub fn part_rel(id: i64) -> String {
    format!("media/{id}.part")
}

pub fn thumb_rel(id: i64) -> String {
    format!("thumbs/{id}.jpg")
}

/// Cached copy small enough to send by DM.
pub fn send_rel(id: i64) -> String {
    format!("send/{id}.mp4")
}

pub fn send_part_rel(id: i64) -> String {
    format!("send/{id}.tmp.mp4")
}

/// Creates the data directory and its subdirectories, private to the owner.
pub fn prepare_data_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    restrict(dir)?;
    for sub in DIRS {
        let path = dir.join(sub);
        std::fs::create_dir_all(&path)?;
        restrict(&path)?;
    }
    Ok(())
}

#[cfg(unix)]
fn restrict(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn restrict(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// A private scratch directory, removed when dropped. Its name says which
/// process made it, so that a later one can tell whether it is abandoned.
pub fn temp_dir(data_dir: &Path, owner: &str) -> io::Result<tempfile::TempDir> {
    let parent = data_dir.join(TEMP_DIR);
    std::fs::create_dir_all(&parent)?;
    restrict(&parent)?;
    let prefix = format!("{TEMP_PREFIX}{owner}_");
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix);
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    builder.tempdir_in(parent)
}

/// Removes the scratch space of processes that no longer run.
pub fn sweep_temp(data_dir: &Path, alive: impl Fn(&str) -> bool) {
    let Ok(entries) = std::fs::read_dir(data_dir.join(TEMP_DIR)) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let owner = name
            .to_str()
            .and_then(|n| n.strip_prefix(TEMP_PREFIX))
            .and_then(|n| n.split_once('_'))
            .map(|(owner, _)| owner);
        if owner.is_some_and(&alive) {
            continue;
        }
        let path = entry.path();
        // Neither call follows a symlink out of the directory.
        let removed = match entry.file_type() {
            Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(&path),
            _ => std::fs::remove_file(&path),
        };
        if let Err(e) = removed {
            tracing::warn!(error = %e, "could not remove a temporary file");
        }
    }
}

/// Removes half-written files left by a process that was killed.
pub fn sweep_partials(data_dir: &Path) {
    let hour = std::time::Duration::from_secs(3600);
    for dir in ["media", "send"] {
        let Ok(entries) = std::fs::read_dir(data_dir.join(dir)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            // An `add` may be copying right now, so only old imports are stale.
            let recent = entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|age| age < hour));
            let partial = name.ends_with(".part") && !(name.starts_with("import-") && recent);
            if partial || name.ends_with(".tmp.mp4") {
                remove(data_dir, &format!("{dir}/{name}"));
            }
        }
    }
}

/// `data_dir/rel` if `rel` is a plain relative path: no root, no "..".
pub fn safe_join(data_dir: &Path, rel: &str) -> Option<PathBuf> {
    let path = Path::new(rel);
    let plain = !rel.is_empty()
        && !rel.contains('\0')
        && path.components().all(|c| matches!(c, Component::Normal(_)));
    plain.then(|| data_dir.join(path))
}

/// The real path of an existing file, only if it is still inside the data
/// directory after symlinks are followed.
pub fn resolve(data_dir: &Path, rel: &str) -> Option<PathBuf> {
    let root = data_dir.canonicalize().ok()?;
    let real = safe_join(data_dir, rel)?.canonicalize().ok()?;
    (real.starts_with(&root) && real.is_file()).then_some(real)
}

/// Removes one file. A symlink is removed itself, never its target.
pub fn remove(data_dir: &Path, rel: &str) {
    let Some(path) = safe_join(data_dir, rel) else {
        tracing::warn!(path = ?rel, "not removing a path outside the data directory");
        return;
    };
    let inside = match (
        data_dir.canonicalize(),
        path.parent().map(Path::canonicalize),
    ) {
        (Ok(root), Some(Ok(parent))) => parent.starts_with(root),
        _ => false,
    };
    if !inside {
        return;
    }
    if let Err(e) = std::fs::remove_file(&path)
        && e.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(path = ?rel, error = %e, "could not remove a file");
    }
}

/// Removes every file this program may have created for a reel.
pub fn remove_reel_files(data_dir: &Path, id: i64) {
    for (ext, _) in TYPES {
        remove(data_dir, &media_rel(id, ext));
    }
    for rel in [part_rel(id), thumb_rel(id), send_rel(id), send_part_rel(id)] {
        remove(data_dir, &rel);
    }
}

/// Removes the files of deleted reels, including derived ones the database does
/// not know about.
pub fn remove_deleted(data_dir: &Path, deleted: &Deleted) {
    // By id as well: a crash can leave a file that was never recorded.
    for &id in &deleted.ids {
        remove_reel_files(data_dir, id);
    }
    for rel in &deleted.files {
        remove(data_dir, rel);
        let path = Path::new(rel);
        let own_dir = DIRS.iter().any(|d| path.parent() == Some(Path::new(d)));
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<i64>().ok());
        if let (true, Some(id)) = (own_dir, id) {
            remove_reel_files(data_dir, id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_paths_that_leave_the_directory() {
        let dir = Path::new("/data");
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "media/../../x",
            "./x",
            "media/\0",
        ] {
            assert_eq!(safe_join(dir, bad), None, "{bad:?}");
        }
        assert_eq!(safe_join(dir, "media/1.mp4"), Some(dir.join("media/1.mp4")));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_cannot_escape() {
        let outside = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        prepare_data_dir(data.path()).unwrap();
        let secret = outside.path().join("secret");
        std::fs::write(&secret, "s").unwrap();
        std::os::unix::fs::symlink(&secret, data.path().join("media/1.mp4")).unwrap();
        std::os::unix::fs::symlink(outside.path(), data.path().join("media/out")).unwrap();

        assert_eq!(resolve(data.path(), "media/1.mp4"), None);
        assert_eq!(resolve(data.path(), "media/out/secret"), None);
        remove(data.path(), "media/out/secret");
        remove(data.path(), "media/1.mp4");
        assert!(secret.exists(), "only the link may be removed");
    }

    #[test]
    fn deleting_takes_derived_files_too() {
        let data = tempfile::tempdir().unwrap();
        prepare_data_dir(data.path()).unwrap();
        for rel in ["media/4.mp4", "thumbs/4.jpg", "send/4.mp4", "media/5.mp4"] {
            std::fs::write(data.path().join(rel), "x").unwrap();
        }
        let deleted = Deleted {
            count: 1,
            files: vec!["media/4.mp4".into()],
            ..Deleted::default()
        };
        remove_deleted(data.path(), &deleted);
        assert!(!data.path().join("thumbs/4.jpg").exists());
        assert!(!data.path().join("send/4.mp4").exists());
        assert!(data.path().join("media/5.mp4").exists());
    }

    #[test]
    fn sweeping_takes_only_partial_files() {
        let data = tempfile::tempdir().unwrap();
        prepare_data_dir(data.path()).unwrap();
        let gone = ["media/.download-abc.part", "media/3.part", "send/3.tmp.mp4"];
        let kept = ["media/3.mp4", "send/3.mp4", "media/import-ff.part"];
        for rel in gone.iter().chain(&kept) {
            std::fs::write(data.path().join(rel), "x").unwrap();
        }
        sweep_partials(data.path());
        assert!(gone.iter().all(|r| !data.path().join(r).exists()));
        assert!(kept.iter().all(|r| data.path().join(r).exists()));
    }

    #[cfg(unix)]
    #[test]
    fn data_directory_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("data");
        prepare_data_dir(&dir).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn content_types() {
        assert_eq!(content_type(Path::new("media/1.MP4")), Some("video/mp4"));
        assert_eq!(content_type(Path::new("reel-bot.db")), None);
        assert!(!is_video("media/1.jpg"));
        assert_eq!(import_extension(Path::new("a.MOV")), "mov");
        assert_eq!(import_extension(Path::new("a.exe")), "mp4");
    }

    #[test]
    fn sweeping_scratch_space_spares_live_processes() {
        let data = tempfile::tempdir().unwrap();
        prepare_data_dir(data.path()).unwrap();
        let live = temp_dir(data.path(), "aa-1").unwrap();
        let dead = temp_dir(data.path(), "bb-2").unwrap().keep();
        std::fs::write(dead.join("audio.wav"), "speech").unwrap();
        sweep_temp(data.path(), |owner| owner == "aa-1");
        assert!(live.path().is_dir());
        assert!(!dead.exists());
    }
}
