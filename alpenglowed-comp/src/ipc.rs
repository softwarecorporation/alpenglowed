use smithay::reexports::calloop::{
    generic::Generic,
    timer::{TimeoutAction, Timer},
    EventLoop, Interest, Mode as Trigger, PostAction,
};
use smithay::reexports::rustix::{
    fs::{fchmod, fstat, open, Mode, OFlags},
    process::geteuid,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

const MAX_LINE_BYTES: usize = 64 * 1024;
const MAX_CLIENTS: usize = 32;
const READ_TIMEOUT: Duration = Duration::from_secs(2);

fn check_socket_parent(dir: &Path) -> io::Result<()> {
    if !dir.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // bind resolves the path again. Check from the root down, so each
    // directory we rely on is protected by its already checked parent.
    let uid = geteuid().as_raw();
    let mut path = PathBuf::new();
    for part in dir.components() {
        if part == Component::ParentDir {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        path.push(part);
        let meta = path.symlink_metadata()?;
        if !meta.is_dir()
            || (meta.uid() != uid && meta.uid() != 0)
            || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "session socket parent must prevent replacement by other users",
            ));
        }
    }
    Ok(())
}

fn bind_private(path: &Path) -> io::Result<UnixListener> {
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// A nested compositor inherits the parent's address. Bind atomically and never
/// unlink an existing socket (or any other file) to claim its name.
pub fn bind_session(
    requested: Option<PathBuf>,
    runtime: &Path,
) -> io::Result<(UnixListener, PathBuf)> {
    if let Some(path) = requested {
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        check_socket_parent(parent)?;
        // Without SO_PEERCRED the directory must protect the socket even before chmod.
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        if parent.metadata()?.mode() & 0o011 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        match bind_private(&path) {
            Ok(listener) => return Ok((listener, path)),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {}
            Err(e) => return Err(e),
        }
    }
    // The runtime fallback can be shared. Socket permissions alone cannot
    // prevent another user from replacing its directory entry.
    check_socket_parent(runtime)?;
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
        match bind_private(&path) {
            Ok(listener) => return Ok((listener, path)),
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
                suffix += 1;
                path = dir.join(format!("session-{pid}-{suffix}.sock"));
            }
            Err(e) => return Err(e),
        }
    }
}

pub fn listen<State: 'static>(
    event_loop: &EventLoop<'static, State>,
    listener: UnixListener,
    dispatch: fn(&mut State, &str) -> Result<(), String>,
) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let weak = event_loop.handle().downgrade();
    let timers = Rc::new(RefCell::new(HashMap::new()));
    event_loop
        .handle()
        .insert_source(
            Generic::new(listener, Interest::READ, Trigger::Level),
            move |_, listener, _| {
                let Some(handle) = weak.upgrade() else {
                    return Ok(PostAction::Remove);
                };
                // Bound accept work per dispatch; each client gets its own
                // nonblocking source, so an idle peer cannot stall Wayland.
                for _ in 0..16 {
                    let Ok((stream, _)) = listener.accept() else {
                        break;
                    };
                    let deadline = Instant::now() + READ_TIMEOUT;
                    // bind() already listens before chmod runs. Authenticate even
                    // connections queued during that interval, before allocating a slot.
                    #[cfg(any(target_os = "linux", target_os = "android"))]
                    if !smithay::reexports::rustix::net::sockopt::socket_peercred(&stream)
                        .is_ok_and(|peer| peer.uid == geteuid())
                    {
                        continue;
                    }
                    if timers.borrow().len() >= MAX_CLIENTS || stream.set_nonblocking(true).is_err()
                    {
                        continue;
                    }
                    let fd = stream.as_raw_fd();
                    let mut line = IpcLine::default();
                    let completed = Rc::clone(&timers);
                    let on_read = weak.clone();
                    let Ok(client) = handle.insert_source(
                        Generic::new(stream, Interest::READ, Trigger::Level),
                        move |_, stream, state| {
                            let result = match line.read(&mut &**stream) {
                                Ok(None) => return Ok(PostAction::Continue),
                                // Readiness may run before an already expired timer.
                                Ok(Some(_)) if Instant::now() >= deadline => {
                                    Err("read timeout".into())
                                }
                                Ok(Some(payload)) => dispatch(state, &payload),
                                Err(e) => Err(e.to_string()),
                            };
                            if let (Some(handle), Some(timer)) =
                                (on_read.upgrade(), completed.borrow_mut().remove(&fd))
                            {
                                handle.remove(timer);
                            }
                            // A disconnected or stalled client must not stall other Wayland events.
                            let mut peer = &**stream;
                            if let Err(error) = result {
                                let _ = writeln!(peer, "error: {error}");
                            } else {
                                let _ = peer.write_all(b"ok\n");
                            }
                            Ok(PostAction::Remove)
                        },
                    ) else {
                        continue;
                    };
                    let expired = Rc::clone(&timers);
                    let on_timeout = weak.clone();
                    match handle.insert_source(Timer::from_deadline(deadline), move |_, _, _| {
                        expired.borrow_mut().remove(&fd);
                        if let Some(handle) = on_timeout.upgrade() {
                            handle.remove(client);
                        }
                        TimeoutAction::Drop
                    }) {
                        Ok(timer) => {
                            timers.borrow_mut().insert(fd, timer);
                        }
                        Err(_) => handle.remove(client),
                    }
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| err.error)?;
    Ok(())
}

#[derive(Default)]
struct IpcLine {
    bytes: Vec<u8>,
}

impl IpcLine {
    // None means the nonblocking stream needs more data. A completed command
    // does not need EOF: session clients delimit commands with a newline.
    fn read(&mut self, stream: &mut impl Read) -> io::Result<Option<String>> {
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
    use std::os::unix::net::UnixStream;

    #[test]
    fn nested_sessions_leave_the_parent_listener_reachable() {
        let dir = std::env::temp_dir().join(format!("alp-ipc-{}", std::process::id()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let requested = dir.join("parent.sock");
        let (parent, path) = bind_session(Some(requested.clone()), &dir).unwrap();
        assert_eq!(path, requested);
        let (child, nested) = bind_session(Some(path.clone()), &dir).unwrap();
        assert_ne!(path, nested);
        for (listener, address, payload) in [(parent, path, "parent"), (child, nested, "child")] {
            assert_eq!(address.metadata().unwrap().mode() & 0o777, 0o600);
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
        use std::os::unix::fs::symlink;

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
    fn writable_runtime_requires_sticky_protection() {
        let root = std::env::temp_dir().join(format!("alp-parent-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o777)).unwrap();
        for requested in [None, Some(root.join("custom.sock"))] {
            assert_eq!(
                bind_session(requested, &root).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        assert_eq!(root.read_dir().unwrap().count(), 0);
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o1777)).unwrap();
        let (_listener, path) = bind_session(None, &root).unwrap();
        UnixStream::connect(path).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn idle_clients_are_capped_and_expire_without_blocking_reuse() {
        let path = std::env::temp_dir().join(format!("alp-limit-{}.sock", std::process::id()));
        let mut event_loop = EventLoop::try_new().unwrap();
        listen(&event_loop, UnixListener::bind(&path).unwrap(), |_, _| {
            Ok(())
        })
        .unwrap();
        let mut peers: Vec<_> = (0..=MAX_CLIENTS)
            .map(|_| UnixStream::connect(&path).unwrap())
            .collect();
        for _ in 0..=MAX_CLIENTS / 16 {
            event_loop.dispatch(Duration::ZERO, &mut ()).unwrap();
        }
        let mut byte = [0];
        let mut extra = peers.pop().unwrap();
        extra.set_nonblocking(true).unwrap();
        assert_eq!(extra.read(&mut byte).unwrap(), 0);
        let mut active = peers.pop().unwrap();
        active.write_all(b"first\n").unwrap();
        event_loop
            .dispatch(Duration::from_secs(1), &mut ())
            .unwrap();
        active.set_nonblocking(true).unwrap();
        let mut reply = String::new();
        active.read_to_string(&mut reply).unwrap();
        assert_eq!(reply, "ok\n");

        let deadline = std::time::Instant::now() + READ_TIMEOUT;
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            event_loop.dispatch(left, &mut ()).unwrap();
        }
        // Calloop samples the clock once per poll. The deadline can pass while
        // dispatching the first timers, so poll once after every timer is due.
        event_loop.dispatch(Duration::ZERO, &mut ()).unwrap();
        for mut peer in peers {
            peer.set_nonblocking(true).unwrap();
            assert_eq!(peer.read(&mut byte).unwrap(), 0);
        }
        let mut next = UnixStream::connect(&path).unwrap();
        next.write_all(b"next\n").unwrap();
        for _ in 0..2 {
            event_loop
                .dispatch(Duration::from_secs(1), &mut ())
                .unwrap();
        }
        next.set_nonblocking(true).unwrap();
        reply.clear();
        next.read_to_string(&mut reply).unwrap();
        assert_eq!(reply, "ok\n");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn delayed_poll_never_dispatches_a_late_command() {
        let path = std::env::temp_dir().join(format!("alp-late-{}.sock", std::process::id()));
        let mut event_loop = EventLoop::try_new().unwrap();
        listen(
            &event_loop,
            UnixListener::bind(&path).unwrap(),
            |seen: &mut String, line| {
                seen.push_str(line);
                Ok(())
            },
        )
        .unwrap();
        let mut seen = String::new();
        let mut peer = UnixStream::connect(&path).unwrap();
        event_loop
            .dispatch(Duration::from_secs(1), &mut seen)
            .unwrap();
        std::thread::sleep(READ_TIMEOUT);
        peer.write_all(b"late\n").unwrap();
        let mut fresh = UnixStream::connect(&path).unwrap();
        fresh.write_all(b"fresh\n").unwrap();
        for _ in 0..3 {
            event_loop.dispatch(Duration::ZERO, &mut seen).unwrap();
        }
        assert_eq!(seen, "fresh\n");
        std::fs::remove_file(path).unwrap();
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
