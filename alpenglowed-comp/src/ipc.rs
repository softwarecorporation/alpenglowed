use std::io::{self, Read};

const MAX_LINE_BYTES: usize = 64 * 1024;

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
