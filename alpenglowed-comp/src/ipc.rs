use smithay::reexports::rustix::{
    fs::{fchmod, fstat, open, Mode, OFlags},
    process::geteuid,
};
use std::io::{self, Read};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

const MAX_LINE_BYTES: usize = 64 * 1024;

/// A nested compositor inherits the parent's address. Bind atomically and never
/// unlink an existing socket (or any other file) to claim its name.
pub fn bind_session(
    requested: Option<PathBuf>,
    runtime: &Path,
) -> io::Result<(UnixListener, PathBuf)> {
    if let Some(path) = requested {
        match UnixListener::bind(&path) {
            Ok(listener) => return Ok((listener, path)),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {}
            Err(e) => return Err(e),
        }
    }
    // The runtime fallback can be shared. Socket permissions alone cannot
    // prevent another user from replacing its directory entry.
    let uid = geteuid().as_raw();
    let dir = if runtime == std::env::temp_dir() {
        runtime.join(format!("alpenglowed-{uid}"))
    } else {
        runtime.join("alpenglowed")
    };
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            // Check and tighten the same directory, never a symlink's target.
            let fd = open(
                &dir,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            let meta = fstat(&fd)?;
            if meta.st_uid != uid || meta.st_mode & 0o022 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "session socket directory has a different owner or allows others to write",
                ));
            }
            if meta.st_mode & 0o077 != 0 {
                fchmod(&fd, Mode::RWXU)?;
            }
        }
        Err(e) => return Err(e),
    }
    let pid = std::process::id();
    let mut path = dir.join(format!("session-{pid}.sock"));
    // A previous login may have left a socket with this PID behind.
    let mut suffix = 0;
    loop {
        match UnixListener::bind(&path) {
            Ok(listener) => return Ok((listener, path)),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                suffix += 1;
                path = dir.join(format!("session-{pid}-{suffix}.sock"));
            }
            Err(e) => return Err(e),
        }
    }
}

#[derive(Default)]
pub struct IpcLine {
    bytes: Vec<u8>,
}

impl IpcLine {
    // None means the nonblocking stream needs more data. A completed command
    // does not need EOF: session clients delimit commands with a newline.
    pub fn read(&mut self, stream: &mut impl Read) -> io::Result<Option<String>> {
        let mut chunk = [0; 4096];
        loop {
            let remaining = MAX_LINE_BYTES - self.bytes.len();
            if remaining == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "IPC line exceeds 64 KiB",
                ));
            }
            let limit = remaining.min(chunk.len());
            match stream.read(&mut chunk[..limit]) {
                Ok(0) => return self.finish().map(Some),
                Ok(n) => {
                    let end = chunk[..n].iter().position(|&b| b == b'\n');
                    self.bytes
                        .extend_from_slice(&chunk[..end.map_or(n, |i| i + 1)]);
                    if end.is_some() {
                        return self.finish().map(Some);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }

    fn finish(&mut self) -> io::Result<String> {
        String::from_utf8(std::mem::take(&mut self.bytes))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, os::unix::net::UnixStream};

    #[test]
    fn nested_sessions_leave_the_parent_listener_reachable() {
        let dir = std::env::temp_dir().join(format!("alp-ipc-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let requested = dir.join("parent.sock");
        let (parent, path) = bind_session(Some(requested.clone()), &dir).unwrap();
        assert_eq!(path, requested);
        let (child, nested) = bind_session(Some(path.clone()), &dir).unwrap();
        assert_ne!(path, nested);
        for (listener, address, payload) in [(parent, path, "parent"), (child, nested, "child")] {
            let mut client = UnixStream::connect(&address).unwrap();
            writeln!(client, "{payload}").unwrap();
            listener.set_nonblocking(true).unwrap();
            let (mut server, _) = listener.accept().unwrap();
            assert_eq!(
                IpcLine::default().read(&mut server).unwrap(),
                Some(format!("{payload}\n"))
            );
            std::fs::remove_file(address).unwrap();
        }
        std::fs::remove_dir(dir.join("alpenglowed")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn session_directory_must_be_private_and_not_a_symlink() {
        use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

        let root = std::env::temp_dir().join(format!("alp-private-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let dir = root.join("alpenglowed");
        let (_, first) = bind_session(None, &root).unwrap();
        assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);
        // A previous release created this directory using the user's umask.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (_, second) = bind_session(None, &root).unwrap();
        assert_ne!(first, second);
        assert_eq!(dir.metadata().unwrap().mode() & 0o777, 0o700);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert_eq!(
            bind_session(None, &root).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        let original = root.join("original");
        std::fs::rename(&dir, &original).unwrap();
        std::fs::set_permissions(&original, std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&original, &dir).unwrap();
        assert!(bind_session(None, &root).is_err());
        assert_eq!(original.metadata().unwrap().mode() & 0o777, 0o755);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn newline_completes_without_client_closing() {
        let (mut peer, mut stream) = UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        let mut line = IpcLine::default();
        assert_eq!(line.read(&mut stream).unwrap(), None);
        peer.write_all(b"{\"kind\":").unwrap();
        assert_eq!(line.read(&mut stream).unwrap(), None);
        peer.write_all(b"\"cycle_window_mode\"}\nignored\n")
            .unwrap();
        assert_eq!(
            line.read(&mut stream).unwrap().as_deref(),
            Some("{\"kind\":\"cycle_window_mode\"}\n")
        );
    }

    #[test]
    fn idle_client_does_not_block_another_client() {
        let (_idle_peer, mut idle) = UnixStream::pair().unwrap();
        idle.set_nonblocking(true).unwrap();
        assert_eq!(IpcLine::default().read(&mut idle).unwrap(), None);
        let (mut peer, mut stream) = UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        peer.write_all(b"command\n").unwrap();
        assert_eq!(
            IpcLine::default().read(&mut stream).unwrap().as_deref(),
            Some("command\n")
        );
    }

    #[test]
    fn rejects_oversized_or_invalid_utf8_lines() {
        let oversized = vec![b'x'; MAX_LINE_BYTES + 1];
        assert_eq!(
            IpcLine::default()
                .read(&mut oversized.as_slice())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            IpcLine::default()
                .read(&mut b"\xff\n".as_slice())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        let mut exact = vec![b'x'; MAX_LINE_BYTES];
        exact[MAX_LINE_BYTES - 1] = b'\n';
        assert_eq!(
            IpcLine::default()
                .read(&mut exact.as_slice())
                .unwrap()
                .unwrap()
                .len(),
            MAX_LINE_BYTES
        );
    }

    #[test]
    fn eof_preserves_legacy_non_newline_command() {
        assert_eq!(
            IpcLine::default()
                .read(&mut b"command".as_slice())
                .unwrap()
                .as_deref(),
            Some("command")
        );
    }
}
