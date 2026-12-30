use std::collections::VecDeque;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, BufRead, BufReader, PipeReader, PipeWriter, Read, Write};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::task::{Poll, Waker};
use std::thread;
use std::time::Instant;

use crepuscularity_gpui::prelude::*;
use crepuscularity_gpui::{
    div, font, px, rgb, size, App, Context, Div, FocusHandle, FontWeight, KeyDownEvent,
    SharedString, Stateful, Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowKind, WindowOptions,
};
use rustix::event::{poll, PollFd, PollFlags};

use crate::components::Theme;
use crate::icons::{self, SfSymbol};

const SHELL: &str = "sh";
const SIGKILL: i32 = 9;
const PREVIEW_BYTES: usize = 4096;

unsafe extern "C" {
    fn killpg(group: i32, signal: i32) -> i32;
}

// Pass the driver via -c, never through stdin: a foreground `read` must receive
// precisely the next submitted line. The reverse direction of the stdin socket
// carries NUL-delimited command, status and PWD records, never command output.
// Save all three descriptors before user `exec` redirections. Fence both output
// streams at each boundary, including on `exit`, independently of those changes.
const SHELL_DRIVER: &str = r#"
exec 7<&0 8>&1 9>&2
# Feed top-level invocations over a separate script pipe. The persistent shell
# has no enclosing loop for a user's break or continue (even break 2) to escape.
{
command -p cat <<'__AG_SCRIPT'
exec 0<&7
__ag_token=$1
shift
__ag_seq=0
__ag_status=0
__ag_active=
__ag_newline='
'
__ag_restore() { return "$1"; }
__ag_fence() {
    command printf '\036%s:%d:%s\037\n' "$__ag_token" "$__ag_seq" "$1" >&8
    command printf '\036%s:%d:%s\037\n' "$__ag_token" "$__ag_seq" "$1" >&9
}
__ag_finish() {
    [ -n "$__ag_active" ] || return 0
    __ag_fence end
    command printf '%d\000%s\000%s\000' "$1" "$PWD" "${2-next}" >&7
    __ag_active=
}
trap '__ag_finish "$?" exit' 0
__ag_document() {
    # Batch simple here-documents only when the parser confirms that this
    # delimiter alone completes the command. Other syntax stays with sh.
    case "$__ag_source" in *'<<'*) ;; *) return 1 ;; esac
    __ag_word=${__ag_source##*<<}
    __ag_word=${__ag_word#-}
    __ag_word=${__ag_word#"${__ag_word%%[![:blank:]]*}"}
    __ag_word=${__ag_word%%[[:blank:]\;\|\&\<\>]*}
    case "$__ag_word" in
        \'*\'|\"*\") __ag_word=${__ag_word%?}; __ag_word=${__ag_word#?} ;;
        \\*) __ag_word=${__ag_word#?} ;;
    esac
    case "$__ag_word" in ''|*[!a-zA-Z0-9_]*) return 1 ;; esac
    # A syntax error before the candidate must be swallowed as literal data,
    # not parsed as a command (e.g. an unfinished pipeline ending in # <<EOF).
    command printf '{ :\n%s\n) )\n%s\n}\n' "$__ag_source" "$__ag_word" | command -p sh -n 2>/dev/null || return 1
    while IFS= read -r __ag_line <&7; do
        command printf '%s\n' "$__ag_line"
        # A tab-stripped delimiter or a folded line needs the real parser.
        case "$__ag_line" in *\\|"$__ag_word"|*"	$__ag_word") return 0 ;; esac
    done
    exit 2
}
__ag_next() {
    IFS= read -r __ag_source <&7 || exit
    # Trim only for dispatch, not the text passed to eval, read or a here-document.
    __ag_cmd=${__ag_source#"${__ag_source%%[![:space:]]*}"}
    __ag_cmd=${__ag_cmd%"${__ag_cmd##*[![:space:]]}"}
    case "$__ag_cmd" in ''|'#'*) return 1 ;; esac
    __ag_seq=$((__ag_seq + 1))
    __ag_active=1
    __ag_fence begin
    command printf '%s\000' "$__ag_source" >&7
    if [ "$__ag_cmd" = clear ]; then
        __ag_status=0
    else
        # Parse without executing. An unfinished quote, compound command or
        # here-document consumes the closing brace. Check failures without
        # the wrapper so a stray } cannot close our own group. -v tells us
        # whether the parser reached the next line before rejecting input.
        until command printf '{ :\n%s\n}\n' "$__ag_source" | command -p sh -n 2>/dev/null; do
            __ag_trace=$(command printf '%s\n# %s\n' "$__ag_source" "$__ag_token" | command -p sh -nv 2>&1)
            case "$__ag_trace" in
                *"$__ag_token"*) ;;
                *)
                    # Bash can read the marker inside an unfinished $(...) without
                    # echoing it. Only the syntax probe needs a predictable locale.
                    # Match the message just after "sh: line N: ", not source
                    # echoed by -v or quoted later in a syntax error.
                    __ag_error=$(command printf '%s\n' "$__ag_source" | LC_ALL=C command -p sh -n 2>&1)
                    case "${__ag_error#*: *: }" in
                        "unexpected EOF while looking for matching "*) ;;
                        *)
                            command printf '%s\n' "$__ag_error" >&2
                            __ag_status=2
                            __ag_finish "$__ag_status"
                            return 1 ;;
                    esac ;;
            esac
            if ! __ag_more=$(__ag_document); then
                IFS= read -r __ag_more <&7 || exit 2
            fi
            __ag_source="$__ag_source$__ag_newline$__ag_more"
        done
        return 0
    fi
    __ag_finish "$__ag_status"
    return 1
}
__AG_SCRIPT
command -p yes 'if __ag_next; then __ag_restore "$__ag_status"; eval "$__ag_source$__ag_newline"; __ag_status=$?; __ag_finish "$__ag_status"; fi'
} | command -p "$0" /dev/fd/0 "$@"
"#;

pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_escape = false;
    for ch in s.chars() {
        if in_escape {
            if ch == 'm' || ch.is_ascii_alphabetic() {
                in_escape = false;
            }
        } else if ch == '\u{1b}' || ch == '\u{9b}' {
            in_escape = true;
        } else {
            out.push(ch);
        }
    }
    out
}

/// A single self-contained command execution block in the threaded terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalBlock {
    pub id: usize,
    pub command: String,
    pub cwd: String,
    pub git_branch: Option<String>,
    pub output: Vec<String>,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u128>,
    pub running: bool,
    pub collapsed: bool,
}

impl TerminalBlock {
    pub fn status_label(&self) -> String {
        if self.running {
            "running".to_string()
        } else {
            match self.exit_code {
                Some(0) => "exit 0".to_string(),
                Some(code) => format!("exit {code}"),
                None => "interrupted".to_string(),
            }
        }
    }
}

// A partial line may be extended after the other stream has printed more lines.
struct OutputPosition {
    block: usize,
    flat: usize,
}

struct TerminalSharedState {
    blocks: VecDeque<TerminalBlock>,
    flat_output: VecDeque<String>,
    flat_start: usize,
    current_cwd: String,
    git_branch: Option<String>,
    next_id: usize,
    alive: bool,
    dirty: bool,
    redraw: Option<Waker>,
}

impl TerminalSharedState {
    fn new(current_cwd: String, git_branch: Option<String>) -> Self {
        Self {
            blocks: VecDeque::new(),
            flat_output: VecDeque::new(),
            flat_start: 0,
            current_cwd,
            git_branch,
            next_id: 1,
            alive: true,
            dirty: false,
            redraw: None,
        }
    }

    fn changed(&mut self) {
        self.dirty = true;
        if let Some(redraw) = self.redraw.take() {
            redraw.wake();
        }
    }

    fn begin(&mut self, command: String) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        if command.trim() == "clear" {
            self.blocks.clear();
            self.flat_output.clear();
        } else {
            // Insert newest block at the front so the thread moves down as new commands run.
            self.blocks.push_front(TerminalBlock {
                id,
                command,
                cwd: self.current_cwd.clone(),
                git_branch: self.git_branch.clone(),
                output: Vec::new(),
                exit_code: None,
                duration_ms: None,
                running: true,
                collapsed: false,
            });
            self.blocks.truncate(64);
        }
        self.changed();
        id
    }

    fn append(&mut self, id: usize, line: String, position: &mut Option<OutputPosition>) {
        let Some(block) = self.blocks.iter_mut().find(|block| block.id == id) else {
            return; // The user cleared the thread while this command was running.
        };
        if let Some(position) = position {
            if let Some(text) = block.output.get_mut(position.block) {
                text.clone_from(&line);
            }
            if let Some(text) = position
                .flat
                .checked_sub(self.flat_start)
                .and_then(|i| self.flat_output.get_mut(i))
            {
                *text = line;
            }
        } else {
            *position = Some(OutputPosition {
                block: block.output.len(),
                flat: self.flat_start + self.flat_output.len(),
            });
            if block.output.len() < 200 {
                block.output.push(line.clone());
            }
            if self.flat_output.len() >= 1000 {
                self.flat_output.pop_front();
                self.flat_start += 1;
            }
            self.flat_output.push_back(line);
        }
        self.changed();
    }
}

pub struct TerminalConsole {
    child: Child,
    state: Arc<Mutex<TerminalSharedState>>,
    input_tx: Option<mpsc::Sender<String>>,
    control: Arc<UnixStream>,
    cancel: Option<PipeWriter>,
    workers: Vec<thread::JoinHandle<()>>,
}

pub fn shorten_home_path(path: &str) -> String {
    if let Some(home) = std::env::var_os("HOME").and_then(|h| h.into_string().ok()) {
        if !home.is_empty() && path.starts_with(&home) {
            let rest = &path[home.len()..];
            if rest.is_empty() {
                return "~".to_string();
            } else if rest.starts_with('/') {
                return format!("~{rest}");
            }
        }
    }
    path.to_string()
}

pub fn detect_git_branch(cwd: &str) -> Option<String> {
    let root = Path::new(cwd)
        .ancestors()
        .find(|dir| dir.join(".git").exists())?;
    let mut git_dir = root.join(".git");
    if git_dir.is_file() {
        // Linked worktrees and submodules use a gitdir pointer, possibly relative.
        let pointer = std::fs::read_to_string(&git_dir).ok()?;
        git_dir = root.join(pointer.trim().strip_prefix("gitdir: ")?);
    }
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    if let Some(branch) = head.strip_prefix("ref: refs/heads/") {
        return Some(branch.to_owned());
    }
    let short = head.get(..7)?;
    short
        .bytes()
        .all(|b| b.is_ascii_hexdigit())
        .then(|| short.to_owned())
}

fn read_field(reader: &mut impl BufRead) -> Option<String> {
    let mut field = Vec::new();
    reader.read_until(0, &mut field).ok()?;
    Some(String::from_utf8_lossy(field.strip_suffix(&[0])?).into_owned())
}

// The shell needs real pipes so commands can reopen /proc/self/fd/{1,2}.
// Both readers also watch the same cancellation pipe, without consuming it.
struct OutputPipe {
    reader: PipeReader,
    cancelled: Arc<PipeReader>,
}

impl OutputPipe {
    fn pair(cancelled: &Arc<PipeReader>) -> io::Result<(Self, PipeWriter)> {
        let (reader, writer) = io::pipe()?;
        // Only the parent end is nonblocking, in case readiness changes after poll.
        rustix::io::ioctl_fionbio(&reader, true)?;
        Ok((
            Self {
                reader,
                cancelled: cancelled.clone(),
            },
            writer,
        ))
    }
}

impl Read for OutputPipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let mut fds = [
                PollFd::new(&self.reader, PollFlags::IN),
                PollFd::new(self.cancelled.as_ref(), PollFlags::IN),
            ];
            poll(&mut fds, None)?;
            if !fds[1].revents().is_empty() {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            match self.reader.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                result => return result,
            }
        }
    }
}

// Only the last three bytes can start a scalar crossing the read or preview
// boundary. Keep malformed input for lossy decoding, even before a split scalar.
fn preview_end(bytes: &[u8]) -> usize {
    let end = bytes.len().min(PREVIEW_BYTES);
    for start in (end.saturating_sub(3)..end).rev() {
        let width = bytes[start].leading_ones() as usize;
        if (2..=4).contains(&width) && start + width > end {
            let scalar = &bytes[start..bytes.len().min(start + width)];
            return match std::str::from_utf8(scalar) {
                Err(e) if e.error_len().is_some() => end,
                _ => start,
            };
        }
    }
    end
}

// The fence can immediately follow unterminated output. Match it on raw bytes
// before doing any lossy conversion or ANSI cleanup of the user's text.
fn drain_output(
    reader: &mut impl BufRead,
    state: &Mutex<TerminalSharedState>,
    id: usize,
    fence: &[u8],
    stderr: bool,
) -> bool {
    let mut buf = Vec::new();
    let mut position = None;
    let mut previewed = Some(0);
    loop {
        // A background `printf` at the prompt may have no following newline
        // or fence. Publish the available text and extend that same row later.
        let chunk = match reader.fill_buf() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
            Ok([]) if buf.is_empty() => return false,
            Ok(chunk) => chunk,
        };
        let eof = chunk.is_empty();
        let size = chunk
            .iter()
            .position(|&b| b == b'\n')
            .map_or(chunk.len(), |i| i + 1);
        buf.extend_from_slice(&chunk[..size]);
        reader.consume(size);
        if buf == fence {
            return true;
        }
        let end = buf.strip_suffix(fence);
        let complete = buf.ends_with(b"\n");
        let line = if complete {
            end.unwrap_or(&buf[..buf.len() - 1])
        } else if eof {
            buf.as_slice()
        } else {
            // Retain the raw line for final decoding, but stop rendering its
            // prefix once the preview is full. Only the tail can hide a split fence.
            let Some(previous) = previewed else {
                continue;
            };
            let start = buf.len().saturating_sub(fence.len());
            let prefix = buf[start..]
                .iter()
                .rposition(|&b| b == fence[0])
                .map(|i| start + i)
                .filter(|&i| fence.starts_with(&buf[i..]));
            let available = prefix.unwrap_or(buf.len());
            let visible = preview_end(&buf[..available]);
            // At most three more bytes can disambiguate a lead byte at the cap.
            let pending = visible < PREVIEW_BYTES && available < PREVIEW_BYTES + 3;
            previewed = pending.then_some(visible);
            if visible == previous {
                continue;
            }
            &buf[..visible]
        };
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let clean = strip_ansi(&String::from_utf8_lossy(line));
        let output = if stderr {
            format!("err: {clean}")
        } else {
            clean
        };
        let Ok(mut state) = state.lock() else {
            return false;
        };
        if !state.alive {
            return false;
        }
        state.append(id, output, &mut position);
        if eof || end.is_some() {
            return end.is_some();
        }
        if complete {
            position = None;
            previewed = Some(0);
            buf.clear();
        }
    }
}

impl TerminalConsole {
    pub fn spawn() -> Option<Self> {
        let initial_cwd = std::env::current_dir()
            .ok()
            .and_then(|p| p.into_os_string().into_string().ok())
            .unwrap_or_else(|| "~".to_string());
        let (control, shell) = UnixStream::pair().ok()?;
        let control = Arc::new(control);
        let responses = control.clone();
        let stdin = control.clone();
        let (cancelled, cancel) = io::pipe().ok()?;
        let cancelled = Arc::new(cancelled);
        let (stdout, out) = OutputPipe::pair(&cancelled).ok()?;
        let (stderr, err) = OutputPipe::pair(&cancelled).ok()?;
        let token = format!("{:016x}", RandomState::new().hash_one(()));
        let child = Command::new(SHELL)
            .args(["-c", SHELL_DRIVER, SHELL, &token])
            .env("PWD", &initial_cwd)
            .process_group(0)
            .stdin(Stdio::from(OwnedFd::from(shell)))
            .stdout(out)
            .stderr(err)
            .spawn()
            .ok()?;

        let state = TerminalSharedState::new(
            shorten_home_path(&initial_cwd),
            detect_git_branch(&initial_cwd),
        );
        let state = Arc::new(Mutex::new(state));
        let (input_tx, input_rx) = mpsc::channel::<String>();

        let shared = state.clone();
        let reader = thread::spawn(move || {
            let mut control = BufReader::new(responses.as_ref());
            let mut stdout = BufReader::new(stdout);
            let mut stderr = BufReader::new(stderr);
            // Either stream can fill while the other is silent. Cross each
            // boundary on both before switching the owner of subsequent bytes.
            let mut drain = |id, seq, phase: &str| {
                let fence = format!("\x1e{token}:{seq}:{phase}\x1f\n");
                let fence = fence.as_bytes();
                thread::scope(|scope| {
                    let err = scope.spawn(|| drain_output(&mut stderr, &shared, id, fence, true));
                    let out = drain_output(&mut stdout, &shared, id, fence, false);
                    err.join().unwrap_or(false) && out
                })
            };
            let mut id = 0;
            for seq in 1u64.. {
                // Stay blocked on output, not control, at the prompt. A late
                // background write still belongs to the preceding block.
                if !drain(id, seq, "begin") {
                    break;
                }
                let Some(command) = read_field(&mut control) else {
                    break;
                };
                let started = Instant::now();
                id = match shared.lock() {
                    Ok(mut state) if state.alive => state.begin(command),
                    _ => break,
                };
                let drained = drain(id, seq, "end");
                let elapsed = started.elapsed().as_millis();
                let code = if drained {
                    read_field(&mut control).and_then(|field| field.parse::<i32>().ok())
                } else {
                    None
                };
                let cwd = code.and_then(|_| read_field(&mut control));
                // An exiting shell may leave descriptors open in background jobs.
                let next = cwd.is_some() && read_field(&mut control).as_deref() == Some("next");
                let branch = cwd.as_deref().and_then(detect_git_branch);
                let Ok(mut state) = shared.lock() else {
                    break;
                };
                if !state.alive {
                    return;
                }
                if let Some(block) = state.blocks.iter_mut().find(|block| block.id == id) {
                    block.running = false;
                    block.exit_code = code;
                    block.duration_ms = Some(elapsed);
                }
                let Some(cwd) = cwd else { break };
                state.current_cwd = shorten_home_path(&cwd);
                state.git_branch = branch;
                if !next {
                    break;
                }
                state.changed();
            }
            if let Ok(mut state) = shared.lock() {
                if state.alive {
                    state.alive = false;
                    state.changed();
                }
            }
        });

        let writer = thread::spawn(move || {
            let mut stdin = stdin.as_ref();
            for line in input_rx {
                if writeln!(stdin, "{line}").is_err() {
                    break;
                }
            }
        });

        let console = TerminalConsole {
            child,
            state,
            input_tx: Some(input_tx),
            control,
            cancel: Some(cancel),
            workers: vec![reader, writer],
        };

        if matches!(
            std::env::var("ALPENGLOWED_TERMINAL_DEMO").as_deref(),
            Ok("1" | "true")
        ) {
            console.seed_demo_blocks();
        }

        Some(console)
    }

    /// Submit raw input. Only the shell knows whether this starts a command,
    /// continues a here-document, or supplies data to a foreground program.
    pub fn write(&self, line: &str) {
        if let Some(input) = self.input_tx.as_ref().filter(|_| self.is_alive()) {
            let _ = input.send(line.to_owned());
        }
    }

    pub fn push_block(&self, block: TerminalBlock) {
        if let Ok(mut g) = self.state.lock() {
            g.next_id = g.next_id.max(block.id.saturating_add(1));
            g.blocks.push_front(block);
            g.changed();
        }
    }

    pub fn seed_demo_blocks(&self) {
        if let Ok(mut g) = self.state.lock() {
            if !g.blocks.is_empty() {
                return;
            }
            let cwd = g.current_cwd.clone();
            let branch = g.git_branch.clone().or_else(|| Some("main".to_string()));
            g.blocks.push_front(TerminalBlock {
                id: 1,
                command: "uname -srm && echo 'Wayland session active'".to_string(),
                cwd: cwd.clone(),
                git_branch: branch.clone(),
                output: vec![
                    "Linux 6.12.4-arch1-1 x86_64".to_string(),
                    "Wayland session active".to_string(),
                ],
                exit_code: Some(0),
                duration_ms: Some(12),
                running: false,
                collapsed: false,
            });
            g.blocks.push_front(TerminalBlock {
                id: 2,
                command: "cargo test --workspace --quiet".to_string(),
                cwd,
                git_branch: branch,
                output: vec![
                    "running 118 tests across workspace".to_string(),
                    "test result: ok. 118 passed; 0 failed; 0 ignored (0.04s)".to_string(),
                ],
                exit_code: Some(0),
                duration_ms: Some(41),
                running: false,
                collapsed: false,
            });
            g.next_id = 3;
            g.changed();
        }
    }

    pub fn is_alive(&self) -> bool {
        self.state.lock().is_ok_and(|state| state.alive)
    }

    /// Wake the owning GPUI entity when shell state changes, without polling
    /// an idle terminal or holding a strong reference to its window.
    pub fn on_change<T: 'static>(
        &self,
        cx: &mut Context<T>,
        mut notify: impl FnMut(&mut T, &mut Context<T>) + 'static,
    ) {
        let shared = self.state.clone();
        cx.spawn(async move |owner, cx| {
            loop {
                let alive = std::future::poll_fn(|task| {
                    let Ok(mut state) = shared.lock() else {
                        return Poll::Ready(false);
                    };
                    if state.dirty || !state.alive {
                        state.dirty = false;
                        Poll::Ready(state.alive)
                    } else {
                        state.redraw = Some(task.waker().clone());
                        Poll::Pending
                    }
                })
                .await;
                if owner.update(cx, |owner, cx| notify(owner, cx)).is_err() || !alive {
                    break;
                }
                // Coalesce bursts of output into at most one update per frame.
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
            }
        })
        .detach();
    }

    pub fn output(&self) -> Vec<String> {
        self.state
            .lock()
            .ok()
            .map(|g| g.flat_output.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn blocks(&self) -> Vec<TerminalBlock> {
        self.state
            .lock()
            .ok()
            .map(|g| g.blocks.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn current_cwd(&self) -> String {
        self.state
            .lock()
            .ok()
            .map(|g| g.current_cwd.clone())
            .unwrap_or_else(|| "~".to_string())
    }

    pub fn current_git_branch(&self) -> Option<String> {
        self.state.lock().ok().and_then(|g| g.git_branch.clone())
    }

    pub fn clear(&self) {
        if let Ok(mut g) = self.state.lock() {
            g.blocks.clear();
            g.flat_output.clear();
            g.changed();
        }
    }
}

impl Drop for TerminalConsole {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            state.alive = false;
            state.changed();
        }
        drop(self.input_tx.take());
        // A child can keep inherited descriptors open after the shell dies.
        // Hang up the independent cancellation pipe to wake both pollers.
        drop(self.cancel.take());
        let _ = self.control.shutdown(Shutdown::Both);
        // SAFETY: process_group(0) made the shell the leader of a private
        // process group. Its PID cannot be reused before our wait below.
        if unsafe { killpg(self.child.id() as i32, SIGKILL) } != 0 {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

/// Reusable GPUI component rendering a single command block with header, cwd, exit badge,
/// and monospace output directly below in a vertical thread.
pub fn render_terminal_block_card(block: &TerminalBlock, is_latest: bool) -> Stateful<Div> {
    let (status_color, status_bg, status_icon, status_text) = if block.running {
        (
            0xfbbf24,
            0x2d2618,
            SfSymbol::Clock,
            "Running...".to_string(),
        )
    } else {
        match block.exit_code {
            Some(0) => (
                0x34d399,
                0x162b24,
                SfSymbol::Checkmark,
                block
                    .duration_ms
                    .map(|ms| format!("{ms}ms"))
                    .unwrap_or_else(|| "0ms".to_string()),
            ),
            Some(code) => (0xf87171, 0x2e1a1d, SfSymbol::Xmark, format!("exit {code}")),
            None => (
                0xf87171,
                0x2e1a1d,
                SfSymbol::Xmark,
                "Interrupted".to_string(),
            ),
        }
    };

    let border_col = if is_latest {
        Theme::CARD_BORDER
    } else {
        Theme::CARD_STROKE
    };

    div()
        .id(SharedString::from(format!("terminal-block-{}", block.id)))
        .w_full()
        .flex_shrink_0()
        .rounded(px(12.))
        .bg(rgb(0x1b1b20))
        .border_1()
        .border_color(rgb(border_col))
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            // Command Block Header
            div()
                .w_full()
                .px(px(12.))
                .py(px(7.))
                .bg(rgb(0x222228))
                .border_b_1()
                .border_color(rgb(0x2b2b33))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .overflow_hidden()
                        .child(icons::sf_icon(SfSymbol::ChevronRight, 11.0, 0x60a5fa))
                        .child(
                            div()
                                .font(font("Geist Mono"))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(Theme::TEXT_PRIMARY))
                                .child(block.command.clone()),
                        )
                        .child(
                            div()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(px(5.))
                                .bg(rgb(0x2b2b33))
                                .text_size(px(10.5))
                                .text_color(rgb(Theme::TEXT_TERTIARY))
                                .child(block.cwd.clone()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .when_some(block.git_branch.as_ref(), |el, branch| {
                            el.child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(Theme::TEXT_TERTIARY))
                                    .child(format!("⎇ {branch}")),
                            )
                        })
                        .child(
                            div()
                                .px(px(7.))
                                .py(px(2.))
                                .rounded(px(6.))
                                .bg(rgb(status_bg))
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .child(icons::sf_icon(status_icon, 10.0, status_color))
                                .child(
                                    div()
                                        .font(font("Geist Mono"))
                                        .text_size(px(10.5))
                                        .text_color(rgb(status_color))
                                        .child(status_text),
                                ),
                        ),
                ),
        )
        .child(
            // Command Output Section directly below the command in the block
            div()
                .id("terminal-output")
                .w_full()
                .overflow_x_scroll()
                .whitespace_nowrap()
                .px(px(12.))
                .py(px(8.))
                .flex()
                .flex_col()
                .items_start()
                .gap(px(3.))
                .when(block.output.is_empty(), |col| {
                    col.child(
                        div()
                            .font(font("Geist Mono"))
                            .text_size(px(11.5))
                            .text_color(rgb(Theme::TEXT_TERTIARY))
                            .child(if block.running {
                                "Executing command..."
                            } else {
                                "(no stdout output)"
                            }),
                    )
                })
                .children(block.output.iter().map(|line| {
                    let is_err = line.starts_with("err:") || line.contains("FAILED");
                    let is_ok = line.contains("ok.") || line.contains("passed");
                    let color = if is_err {
                        0xf87171
                    } else if is_ok {
                        0x34d399
                    } else {
                        0xd4d4d8
                    };
                    div()
                        .font(font("Geist Mono"))
                        .text_size(px(12.))
                        .text_color(rgb(color))
                        .child(line.clone())
                })),
        )
}

/// Renders the Starship-style terminal header (cwd, git branch badge, and prompt input line)
/// directly inside the original input bar.
pub fn render_terminal_starship_header(
    cwd: &str,
    git_branch: Option<&str>,
    input: &str,
    in_submenu: bool,
    on_back: impl Fn(&mut crepuscularity_gpui::Window, &mut crepuscularity_gpui::App) + Clone + 'static,
) -> Div {
    div()
        .w_full()
        .flex_shrink_0()
        .px(px(14.))
        .pt(px(10.))
        .pb(px(6.))
        .flex()
        .flex_col()
        .gap(px(8.))
        // 1. Floating Starship Chips directly above the input
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .when(in_submenu, |row| {
                            let back = on_back.clone();
                            row.child(
                                div()
                                    .id("terminal-back-chip")
                                    .h(px(24.))
                                    .px(px(8.))
                                    .rounded(px(12.))
                                    .bg(rgb(0x1e1e26))
                                    .border_1()
                                    .border_color(rgb(Theme::CARD_STROKE))
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .cursor_pointer()
                                    .on_click(move |_, w, cx| back(w, cx))
                                    .child(icons::sf_icon(
                                        SfSymbol::ChevronLeft,
                                        11.0,
                                        Theme::TEXT_SECONDARY,
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(rgb(Theme::TEXT_SECONDARY))
                                            .child("Back"),
                                    ),
                            )
                        })
                        // Floating CWD Chip
                        .child(
                            div()
                                .id("terminal-cwd-chip")
                                .h(px(24.))
                                .px(px(10.))
                                .rounded(px(12.))
                                .bg(rgb(0x162234))
                                .border_1()
                                .border_color(rgb(0x233d63))
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .child(icons::sf_icon(SfSymbol::Folder, 11.0, 0x60a5fa))
                                .child(
                                    div()
                                        .font(font("Geist Mono"))
                                        .text_size(px(11.))
                                        .text_color(rgb(0x93c5fd))
                                        .child(cwd.to_string()),
                                ),
                        )
                        // Floating Git Branch Chip
                        .when_some(git_branch, |row, branch| {
                            row.child(
                                div()
                                    .id("terminal-branch-chip")
                                    .h(px(24.))
                                    .px(px(10.))
                                    .rounded(px(12.))
                                    .bg(rgb(0x281c38))
                                    .border_1()
                                    .border_color(rgb(0x522f77))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .child(
                                        div()
                                            .font(font("Geist Mono"))
                                            .text_size(px(11.))
                                            .text_color(rgb(0xc084fc))
                                            .child(format!("⎇ {branch}")),
                                    ),
                            )
                        })
                        // Floating Shell Environment Chip
                        .child(
                            div()
                                .id("terminal-env-chip")
                                .h(px(24.))
                                .px(px(8.))
                                .rounded(px(12.))
                                .bg(rgb(0x162a20))
                                .border_1()
                                .border_color(rgb(0x25523d))
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .child(icons::sf_icon(SfSymbol::Terminal, 10.5, 0x34d399))
                                .child(
                                    div()
                                        .font(font("Geist Mono"))
                                        .text_size(px(10.5))
                                        .text_color(rgb(0x34d399))
                                        .child(SHELL),
                                ),
                        ),
                )
                .child(
                    div()
                        .h(px(24.))
                        .px(px(8.))
                        .rounded(px(12.))
                        .bg(rgb(0x1a1a22))
                        .border_1()
                        .border_color(rgb(Theme::CARD_STROKE))
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgb(Theme::TEXT_TERTIARY))
                                .child("↵ to run"),
                        ),
                ),
        )
        // 2. Terminal prompt input directly underneath the floating chips
        .child(
            div()
                .w_full()
                .h(px(40.))
                .px(px(12.))
                .rounded(px(10.))
                .bg(rgb(0x14141a))
                .border_1()
                .border_color(rgb(Theme::CARD_STROKE))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(icons::sf_icon(SfSymbol::ChevronRight, 15.0, 0x34d399))
                .child(
                    div()
                        .flex_1()
                        .font(font("Geist Mono"))
                        .text_size(px(16.))
                        .text_color(rgb(if input.is_empty() {
                            Theme::TEXT_TERTIARY
                        } else {
                            Theme::TEXT_PRIMARY
                        }))
                        .child(if input.is_empty() {
                            "Type a command...".to_string()
                        } else {
                            input.to_string()
                        }),
                ),
        )
}

/// Reusable, importable GPUI Rich Block Terminal component.
///
/// Renders the chronological thread of command blocks moving downward.
pub fn render_warp_terminal(console: Option<&TerminalConsole>) -> Div {
    let blocks = console.map(TerminalConsole::blocks).unwrap_or_default();

    div()
        .size_full()
        .flex_1()
        .min_h(px(0.))
        .px(px(12.))
        .pt(px(4.))
        .pb(px(8.))
        .flex()
        .flex_col()
        .child(
            // Downward-moving thread of executed command blocks
            div()
                .id("terminal-thread")
                .size_full()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(8.))
                .children(
                    blocks
                        .iter()
                        .enumerate()
                        .map(|(idx, block)| render_terminal_block_card(block, idx == 0)),
                ),
        )
}

/// Standalone GPUI window hosting the Rich Block Terminal (`alpenglowed terminal` / `--terminal`).
pub struct StandaloneTerminalWindow {
    console: Option<TerminalConsole>,
    focus_handle: FocusHandle,
    input: String,
    history: Vec<String>,
    history_idx: Option<usize>,
}

impl StandaloneTerminalWindow {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle);
        let console = TerminalConsole::spawn();
        if let Some(ref c) = console {
            c.on_change(cx, |_, cx| cx.notify());
        }
        Self {
            console,
            focus_handle,
            input: String::new(),
            history: Vec::new(),
            history_idx: None,
        }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let line = std::mem::take(&mut self.input);
        if let Some(ref console) = self.console {
            console.write(&line);
        }
        if !line.trim().is_empty() {
            self.history.insert(0, line);
        }
        self.history_idx = None;
        cx.notify();
    }
}

impl Render for StandaloneTerminalWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .rounded(px(Theme::PANEL_RADIUS))
            .bg(rgb(Theme::PANEL_SCRIM))
            .border_1()
            .border_color(rgb(Theme::PANEL_STROKE))
            .font(font("Geist"))
            .overflow_hidden()
            .flex()
            .flex_col()
            .justify_between()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                if !this.console.as_ref().is_some_and(TerminalConsole::is_alive) {
                    if key == "enter" || key == "escape" {
                        window.remove_window();
                        cx.stop_propagation();
                    }
                    return;
                }
                if key == "enter" {
                    this.submit(cx);
                    cx.stop_propagation();
                    return;
                }
                if key == "backspace" {
                    this.input.pop();
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if key == "up" {
                    let next = match this.history_idx {
                        None => 0,
                        Some(i) => (i + 1).min(this.history.len().saturating_sub(1)),
                    };
                    if let Some(cmd) = this.history.get(next).cloned() {
                        this.history_idx = Some(next);
                        this.input = cmd;
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                let mods = event.keystroke.modifiers;
                if !mods.platform && !mods.control && !mods.alt {
                    let text = event
                        .keystroke
                        .key_char
                        .as_deref()
                        .unwrap_or(if key == "space" { " " } else { key });
                    if text.chars().count() == 1 && !text.chars().any(char::is_control) {
                        this.input.push_str(text);
                        cx.notify();
                        cx.stop_propagation();
                    }
                }
            }))
            .child(
                div()
                    .w_full()
                    .flex_1()
                    .pt(px(10.))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(match self.console.as_ref() {
                        Some(console) if console.is_alive() => render_terminal_starship_header(
                            &console.current_cwd(),
                            console.current_git_branch().as_deref(),
                            &self.input,
                            false,
                            |_, _| {},
                        ),
                        _ => div().p(px(14.)).text_color(rgb(Theme::TEXT_PRIMARY)).child(
                            if self.console.is_some() {
                                "Shell exited. Press Enter to close."
                            } else {
                                "Could not start sh. Press Enter to close."
                            },
                        ),
                    })
                    .child(render_warp_terminal(self.console.as_ref())),
            )
    }
}

pub fn open_standalone_terminal_window(cx: &mut App) {
    let options = WindowOptions {
        app_id: Some("alpenglowed-terminal".into()),
        titlebar: None,
        window_bounds: Some(WindowBounds::centered(size(px(750.), px(475.)), cx)),
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: true,
        window_background: WindowBackgroundAppearance::Transparent,
        window_decorations: Some(WindowDecorations::Client),
        ..Default::default()
    };
    let _ = cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| StandaloneTerminalWindow::new(window, cx));
        window.activate_window();
        view
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::time::Duration;

    fn console() -> TerminalConsole {
        let console = TerminalConsole::spawn().expect("spawn sh");
        console.clear(); // Independent of the caller's demo setting.
        console
    }

    fn wait_for(
        console: &TerminalConsole,
        ready: impl Fn(&[TerminalBlock]) -> bool,
    ) -> Vec<TerminalBlock> {
        wait_until(console, |blocks| {
            ready(blocks) && blocks.iter().all(|block| !block.running)
        })
    }

    fn wait_until(
        console: &TerminalConsole,
        ready: impl Fn(&[TerminalBlock]) -> bool,
    ) -> Vec<TerminalBlock> {
        try_until(|| {
            let blocks = console.blocks();
            ready(&blocks).then_some(blocks)
        })
        .unwrap_or_else(|| {
            panic!(
                "timed out waiting for sh (alive={}): {:?}",
                console.is_alive(),
                console.blocks()
            );
        })
    }

    fn try_until<T>(mut check: impl FnMut() -> Option<T>) -> Option<T> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let value = check();
            if value.is_some() || Instant::now() >= deadline {
                return value;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn strip_ansi_removes_escape_sequences() {
        let raw = "\u{1b}[32mok\u{1b}[0m test";
        assert_eq!(strip_ansi(raw), "ok test");
    }

    #[test]
    fn terminal_console_creates_blocks_in_downward_thread_order() {
        let console = TerminalConsole::spawn().expect("spawn sh");
        if !matches!(
            std::env::var("ALPENGLOWED_TERMINAL_DEMO").as_deref(),
            Ok("1" | "true")
        ) {
            assert!(console.blocks().is_empty());
        }
        console.seed_demo_blocks();
        let blocks = console.blocks();
        assert_eq!(blocks.len(), 2);
        // Newest block is first (at the top of the thread, moving older blocks down)
        assert_eq!(blocks[0].id, 2);
        assert_eq!(blocks[1].id, 1);
        assert_eq!(blocks[0].status_label(), "exit 0");
    }

    #[test]
    fn terminal_write_executes_and_records_block_exit_code() {
        let console = console();
        console.write("echo hello_block_thread");
        let blocks = wait_for(&console, |blocks| blocks.len() == 1);
        assert_eq!(blocks[0].command, "echo hello_block_thread");
        assert_eq!(blocks[0].output, ["hello_block_thread"]);
        assert_eq!(blocks[0].exit_code, Some(0));
    }

    #[test]
    fn unterminated_output_and_sentinel_text_are_not_control_records() {
        let console = console();
        let cwd = console.current_cwd();
        console.write("printf hello");
        console.write("echo __ALPENGLOW_BLOCK_END__:0:/tmp; false");
        let blocks = wait_for(&console, |blocks| blocks.len() == 2);
        assert_eq!(blocks[1].output, ["hello"]);
        assert_eq!(blocks[1].exit_code, Some(0));
        assert_eq!(blocks[0].output, ["__ALPENGLOW_BLOCK_END__:0:/tmp"]);
        assert_eq!(blocks[0].exit_code, Some(1));
        assert_eq!(console.current_cwd(), cwd);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn commands_can_reopen_both_output_descriptors() {
        let console = console();
        console.write("echo fd_output >/proc/self/fd/1");
        console.write("echo fd_error >/proc/self/fd/2");
        console.write("echo next");
        let blocks = wait_for(&console, |blocks| blocks.len() == 3);
        assert!(blocks.iter().all(|block| block.exit_code == Some(0)));
        assert_eq!(blocks[2].output, ["fd_output"]);
        assert_eq!(blocks[1].output, ["err: fd_error"]);
        assert_eq!(blocks[0].output, ["next"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dropping_an_idle_console_does_not_wait_for_inherited_writers() {
        let console = console();
        console.write("echo ready");
        wait_for(&console, |blocks| blocks.len() == 1);
        // Keep both pipe writers alive outside the shell's process group, as
        // a detached descendant could, without leaving a process to clean up.
        let writers = [1, 2].map(|fd| {
            std::fs::OpenOptions::new()
                .write(true)
                .open(format!("/proc/{}/fd/{fd}", console.child.id()))
                .unwrap()
        });
        let closer = thread::spawn(move || drop(console));
        let stopped = try_until(|| closer.is_finished().then_some(()));
        drop(writers);
        assert!(stopped.is_some(), "terminal shutdown waited for output EOF");
        closer.join().unwrap();
    }

    #[test]
    fn long_partial_output_has_a_bounded_preview_and_an_exact_final_row() {
        let console = console();
        let prefix = PREVIEW_BYTES - 1;
        let bytes = 256 * 1024;
        // Hold the command open after writing the large prefix. The other
        // stream reports readiness so no timing assumption is needed.
        console.write(&format!(
            "printf '%0{prefix}dé%0{bytes}d' 0 0; echo ready >&2; IFS= read -r tail; \
             printf '\\033[32m%s\\033[0m' \"$tail\""
        ));
        let partial = wait_until(&console, |blocks| {
            blocks.first().is_some_and(|block| {
                block.running
                    && block.output.iter().any(|line| line == "err: ready")
                    && block.output.iter().any(|line| line.len() >= prefix)
            })
        });
        let preview = partial[0]
            .output
            .iter()
            .find(|line| line.starts_with('0'))
            .unwrap();
        let zeros = "0".repeat(prefix);
        assert_eq!(preview, &zeros);
        console.write("tail");
        let blocks = wait_for(&console, |blocks| blocks.len() == 1);
        assert_eq!(blocks[0].exit_code, Some(0));
        assert_eq!(blocks[0].output.len(), 2);
        let expected = format!("{zeros}é{}tail", "0".repeat(bytes));
        assert!(blocks[0].output.contains(&expected));
        assert_eq!(console.output(), blocks[0].output);
    }

    #[test]
    fn preview_distinguishes_a_split_scalar_from_a_bad_continuation_at_the_cap() {
        let mut bytes = vec![b'a'; PREVIEW_BYTES - 1];
        bytes.extend_from_slice("🌄".as_bytes());
        for end in PREVIEW_BYTES..=bytes.len() {
            assert_eq!(preview_end(&bytes[..end]), PREVIEW_BYTES - 1);
        }
        assert_eq!(preview_end(&bytes[3..]), PREVIEW_BYTES); // Exact fit.
        *bytes.last_mut().unwrap() = b'!';
        assert_eq!(preview_end(&bytes), PREVIEW_BYTES);
    }

    #[test]
    fn partial_utf8_waits_for_continuations_but_keeps_real_errors() {
        let console = console();
        // Invalid FF, then é and € split across reads, then a truncated lead at the fence.
        console.write(
            r"printf '\377\303'; read step; printf '\251\342\202'; read step; printf '\254\303'",
        );
        let first = wait_until(&console, |blocks| {
            blocks
                .first()
                .is_some_and(|block| block.running && !block.output.is_empty())
        });
        assert_eq!(first[0].output, ["\u{fffd}"]);
        console.write("next");
        let second = wait_until(&console, |blocks| {
            blocks.first().is_some_and(|block| {
                block.running && block.output.iter().any(|line| line.contains('é'))
            })
        });
        assert_eq!(second[0].output, ["\u{fffd}é"]);
        console.write("done");
        let blocks = wait_for(&console, |blocks| blocks.len() == 1);
        assert_eq!(blocks[0].output, ["\u{fffd}é€\u{fffd}"]);
    }

    #[test]
    fn newline_and_eof_both_finish_long_rows_without_a_fence() {
        let first = "one".repeat(PREVIEW_BYTES);
        let last = "two".repeat(PREVIEW_BYTES);
        let input = format!("{first}\r\n{last}");
        let mut reader = BufReader::with_capacity(1024, input.as_bytes());
        let mut state = TerminalSharedState::new("/".into(), None);
        let id = state.begin("test".into());
        let state = Mutex::new(state);
        assert!(!drain_output(
            &mut reader,
            &state,
            id,
            b"\x1efence\x1f\n",
            false
        ));
        assert_eq!(state.lock().unwrap().blocks[0].output, [first, last]);
    }

    #[test]
    fn split_fences_finish_only_the_current_row_and_leave_the_next_bytes() {
        let text = b"near\x1etoken:1:other\n\x1b[32munterminated\x1b[0m";
        let fence = b"\x1etoken:1:end\x1f\n";
        let input = [text.as_slice(), fence.as_slice(), b"next"].concat();
        for split in 1..fence.len() {
            let mut reader = BufReader::with_capacity(text.len() + split, input.as_slice());
            let mut state = TerminalSharedState::new("/".into(), None);
            let id = state.begin("test".into());
            let state = Mutex::new(state);
            assert!(drain_output(&mut reader, &state, id, fence, false));
            assert_eq!(reader.fill_buf().unwrap(), b"next");
            // A standalone split fence must not create even an empty preview row.
            let mut marker = BufReader::with_capacity(split, fence.as_slice());
            assert!(drain_output(&mut marker, &state, id, fence, false));
            assert_eq!(
                state.lock().unwrap().blocks[0].output,
                ["near\x1etoken:1:other", "unterminated"]
            );
        }
    }

    #[test]
    fn queued_commands_keep_their_streams_status_and_start_directory() {
        let console = console();
        let initial = console.current_cwd();
        let branch = console.current_git_branch();
        console.write("sleep 0.1; value=first; echo first; printf first_error >&2; false");
        console.write("echo second:$value:$?; printf second_error >&2; cd /");
        console.write("pwd");
        let blocks = wait_for(&console, |blocks| blocks.len() == 3);
        let (first, second, third) = (&blocks[2], &blocks[1], &blocks[0]);
        assert!(first.id < second.id && second.id < third.id);
        assert!(blocks.iter().all(|block| block.duration_ms.is_some()));
        assert_eq!(first.exit_code, Some(1));
        assert_eq!(second.exit_code, Some(0));
        assert_eq!(third.exit_code, Some(0));
        // The two pipes have independent scheduling, but never share a block across commands.
        for (block, stdout, stderr) in [
            (first, "first", "err: first_error"),
            (second, "second:first:1", "err: second_error"),
        ] {
            assert_eq!(block.cwd, initial);
            assert_eq!(block.git_branch, branch);
            assert_eq!(block.output.len(), 2);
            assert!(block.output.iter().any(|line| line == stdout));
            assert!(block.output.iter().any(|line| line == stderr));
        }
        assert_eq!(third.output, ["/"]);
        assert_eq!(third.cwd, shorten_home_path("/"));
        assert_eq!(console.current_cwd(), third.cwd);
        assert_eq!(third.git_branch, detect_git_branch("/"));
    }

    #[test]
    fn exec_redirections_persist_without_redirecting_completion() {
        let console = console();
        console.write("exec 3>&1 4>&2 >/dev/null");
        console.write("echo hidden; echo visible >&2; false");
        console.write("saved=$?; exec 2>/dev/null");
        console.write("echo hidden >&2; cd /");
        console.write("exec 1>&3 2>&4 3>&- 4>&-");
        console.write("echo $saved:$PWD");
        let blocks = wait_for(&console, |blocks| blocks.len() == 6);
        assert!(console.is_alive());
        assert_eq!(blocks[4].exit_code, Some(1));
        assert_eq!(blocks[4].output, ["err: visible"]);
        assert_eq!(blocks[0].output, ["1:/"]);
        assert_eq!(console.output(), ["err: visible", "1:/"]);
    }

    #[test]
    fn background_output_is_visible_at_the_prompt_and_stays_with_its_block() {
        let console = console();
        console.write("echo first; (sleep 0.1; echo late; printf last; printf warning >&2) &");
        // No second submission to wake the readers. Wait for actual data, not a delay.
        let before = wait_for(&console, |blocks| {
            blocks.first().is_some_and(|block| {
                block.output.iter().any(|line| line == "last")
                    && block.output.iter().any(|line| line == "err: warning")
            })
        });
        let stdout: Vec<_> = before[0]
            .output
            .iter()
            .filter(|line| !line.starts_with("err:"))
            .map(String::as_str)
            .collect();
        assert_eq!(stdout, ["first", "late", "last"]);
        assert_eq!(console.output(), before[0].output);
        assert_eq!(before[0].exit_code, Some(0));
        console.write("echo next");
        let after = wait_for(&console, |blocks| blocks.len() == 2);
        assert_eq!(after[1], before[0]);
        assert_eq!(after[0].output, ["next"]);
        assert_eq!(
            console.output(),
            [before[0].output.clone(), after[0].output.clone()].concat()
        );
    }

    #[test]
    fn dropping_a_busy_console_stops_readers_and_its_process_group() {
        let console = console();
        // Bound the producer even if the cleanup under test regresses. The
        // stdout reader is busy while the stderr reader has no data at all.
        console.write("yes | head -n 1000000; sleep 30");
        wait_until(&console, |blocks| {
            blocks.first().is_some_and(|block| {
                block.running && block.output.first().is_some_and(|line| line == "y")
            })
        });
        let state = Arc::downgrade(&console.state);
        let group = console.child.id() as i32;
        // A directly waitable member of the shell group cannot be stopped by
        // closing its pipes. It must receive the group signal, not just EOF.
        let mut member = Command::new("sleep")
            .arg("30")
            .process_group(group)
            .spawn()
            .unwrap();
        let closer = thread::spawn(move || drop(console));
        let status = try_until(|| {
            if closer.is_finished() {
                member.try_wait().ok().flatten()
            } else {
                None
            }
        })
        .unwrap_or_else(|| {
            if matches!(member.try_wait(), Ok(None)) {
                // SAFETY: the live sleep child still belongs to our private group.
                unsafe { killpg(group, SIGKILL) };
            }
            let _ = member.kill();
            let _ = member.wait();
            panic!("terminal shutdown did not finish or left its process group running");
        });
        closer.join().unwrap();
        assert_eq!(status.signal(), Some(SIGKILL));
        assert!(
            state.upgrade().is_none(),
            "a reader still owns terminal state"
        );
    }

    #[test]
    fn padded_clear_is_a_command_only_at_the_prompt() {
        let console = console();
        for line in [
            "echo before",
            " \tclear  ",
            "IFS= read -r word",
            "  clear  ",
            "echo \"<$word>\"",
            "cat <<EOF",
            "\tclear ",
            "EOF",
        ] {
            console.write(line);
        }
        let blocks = wait_for(&console, |blocks| {
            blocks
                .first()
                .is_some_and(|block| block.command == "cat <<EOF")
        });
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[1].output, ["<  clear  >"]);
        assert_eq!(blocks[0].output, ["\tclear "]);
        assert_eq!(console.output(), ["<  clear  >", "\tclear "]);
    }

    #[test]
    fn read_receives_raw_data_instead_of_an_injected_command() {
        let console = console();
        console.write("read answer");
        console.write("typed_value");
        console.write("IFS= read -r raw");
        console.write("  spaced\\value  ");
        console.write("read word");
        console.write("exit");
        console.write(r#"printf '<%s><%s><%s>\n' "$answer" "$raw" "$word""#);
        let blocks = wait_for(&console, |blocks| blocks.len() == 4);
        assert_eq!(blocks[0].output, ["<typed_value><  spaced\\value  ><exit>"]);
        assert!(blocks.iter().all(|block| block.exit_code == Some(0)));
    }

    #[test]
    fn here_document_preserves_empty_and_literal_input_lines() {
        let console = console();
        for line in ["cat <<'EOF'", "  $HOME  ", "", "clear", "EOF", "echo next"] {
            console.write(line);
        }
        let blocks = wait_for(&console, |blocks| blocks.len() == 2);
        assert_eq!(blocks[1].command, "cat <<'EOF'");
        assert_eq!(blocks[1].output, ["  $HOME  ", "", "clear"]);
        assert_eq!(blocks[1].exit_code, Some(0));
        assert_eq!(blocks[0].output, ["next"]);
    }

    #[test]
    fn prompt_control_flow_and_comments_keep_the_shell_state() {
        let console = console();
        for line in [
            "value=kept; cd /",
            "continue",
            "break 2",
            "false",
            "  # preserve the last status",
            "echo $?:$value:$PWD",
        ] {
            console.write(line);
        }
        let blocks = wait_for(&console, |blocks| blocks.len() == 5);
        assert_eq!(blocks[0].output, ["1:kept:/"]);
        assert_eq!(blocks[1].exit_code, Some(1));
    }

    #[test]
    fn syntax_errors_end_the_block_but_open_constructs_read_more_input() {
        let console = console();
        let misleading = "echo ) # : unexpected EOF while looking for matching foo";
        for line in [
            "}",
            "if true; then",
            "echo 'two",
            "lines'",
            "fi",
            "echo $(",
            "printf hi",
            ")",
            misleading,
            "echo next",
        ] {
            console.write(line);
        }
        let blocks = wait_for(&console, |blocks| blocks.len() == 5);
        assert_eq!(blocks[4].exit_code, Some(2));
        assert_eq!(blocks[3].output, ["two", "lines"]);
        assert_eq!(blocks[2].command, "echo $(");
        assert_eq!(blocks[2].exit_code, Some(0));
        assert_eq!(blocks[2].output, ["hi"]);
        assert_eq!(blocks[1].command, misleading);
        assert_eq!(blocks[1].exit_code, Some(2));
        assert_eq!(blocks[0].command, "echo next");
        assert_eq!(blocks[0].exit_code, Some(0));
        assert_eq!(blocks[0].output, ["next"]);
    }

    #[test]
    fn long_here_document_stops_at_its_own_delimiter() {
        let console = console();
        console.write("cat <<-'END' | wc -l | tr -d ' '");
        for _ in 0..1000 {
            console.write("  not END");
        }
        console.write("\tEND");
        console.write("echo next");
        let blocks = wait_for(&console, |blocks| blocks.len() == 2);
        assert_eq!(blocks[1].output, ["1000"]);
        assert_eq!(blocks[0].output, ["next"]);
    }

    #[test]
    fn exit_stops_the_console_and_rejects_further_input() {
        let console = console();
        // The background child keeps the descriptors open, so EOF cannot signal exit.
        console.write("sleep 30 & exit 7");
        let blocks = wait_for(&console, |blocks| !console.is_alive() && blocks.len() == 1);
        assert_eq!(blocks[0].exit_code, Some(7));
        console.write("echo should_not_run");
        assert_eq!(console.blocks(), blocks);
    }

    #[test]
    fn nested_directory_resolves_the_worktree_head() {
        let temp = std::env::temp_dir().join(format!(
            "alpenglowed-branch-{:x}",
            RandomState::new().hash_one(())
        ));
        std::fs::create_dir(&temp).unwrap();
        let nested = temp.join("project/src");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir(temp.join("metadata")).unwrap();
        std::fs::write(temp.join("project/.git"), "gitdir: ../metadata\n").unwrap();
        std::fs::write(
            temp.join("metadata/HEAD"),
            "ref: refs/heads/topic/terminal\n",
        )
        .unwrap();
        let branch = detect_git_branch(nested.to_str().unwrap());
        std::fs::remove_dir_all(&temp).unwrap();
        assert_eq!(branch.as_deref(), Some("topic/terminal"));
    }
}
