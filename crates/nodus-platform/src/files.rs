//! Reading a file from a folder another user can write to. On a server,
//! `serve` runs as `nodus` and reads what the sessions, as `nodus-run`,
//! leave in their home: transcripts, setup logs (18 SRV-005, SRV-123,
//! SRV-254). A session could put a link to one of `nodus`'s own files there,
//! or a pipe that never ends, so such a file is opened only as a regular file
//! the sessions' user owns, without following a link at its end.

use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::path::Path;

/// Opens `path` to read when it's a regular file `owner` owns (any owner
/// without one, and where files have no owners), without following a link
/// at its end or waiting on a pipe. The file, and what it was when opened.
pub fn open_owned(path: &Path, owner: Option<u32>) -> io::Result<(File, Metadata)> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || !owned_by(&meta, owner) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "not the sessions' own file",
        ));
    }
    Ok((file, meta))
}

/// Who owns a file or folder, where files have owners.
pub fn owner_of(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata(path).ok().map(|meta| meta.uid())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

#[cfg(unix)]
fn owned_by(meta: &Metadata, owner: Option<u32>) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    owner.is_none_or(|owner| meta.uid() == owner)
}

#[cfg(not(unix))]
fn owned_by(_: &Metadata, _: Option<u32>) -> bool {
    true
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::Read as _;
    use std::time::Duration;

    use super::*;

    #[test]
    fn opens_only_a_regular_file_its_owner_owns() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.jsonl");
        std::fs::write(&file, "mine\n").unwrap();
        let me = owner_of(&file);
        assert!(me.is_some());

        let (mut opened, meta) = open_owned(&file, me).unwrap();
        assert_eq!(meta.len(), 5);
        let mut text = String::new();
        opened.read_to_string(&mut text).unwrap();
        assert_eq!(text, "mine\n");
        assert!(open_owned(&file, None).is_ok());

        // Someone else's.
        let other = me.map(|uid| uid + 1);
        let err = open_owned(&file, other).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        // A link to it, even one to a file the owner owns.
        let link = dir.path().join("link.jsonl");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(open_owned(&link, me).is_err());
        assert!(open_owned(&link, None).is_err());
        // A folder, and nothing there.
        assert!(open_owned(dir.path(), me).is_err());
        let gone = open_owned(&dir.path().join("gone.jsonl"), me).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn never_waits_on_a_pipe() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("s.jsonl");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success());
        let (done, opened) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(open_owned(&fifo, None).is_err()));
        assert_eq!(opened.recv_timeout(Duration::from_secs(5)), Ok(true));
    }
}
