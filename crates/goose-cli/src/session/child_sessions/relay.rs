//! The terminal's one owner while the pane is up, the way Claude Code runs in a tab.
//!
//! The session's stdin, stdout and stderr go to a pseudo-terminal. Everything written to it is
//! fed to a terminal emulator (`vt100`) that keeps the transcript and its scrollback, and this
//! relay draws the real terminal (on its alternate screen) from that: the transcript's last
//! rows on top and the pane (`dock.rs`: context line, input box, children) pinned under them.
//! Nothing the pane draws ever enters the transcript, and a resize simply draws again at the
//! new size. The wheel and PageUp/PageDown scroll the transcript while the pane stays put; a
//! "Jump to bottom" pill on its last row returns to the live end (so does typing). When the
//! process exits the transcript is printed to the normal screen, so it stays in the
//! terminal's own history.
//!
//! A program that takes the whole screen (the child navigator, the tool-call list, an editor)
//! switches the emulator to its alternate screen, and the relay then shows that screen as is,
//! passing it the mouse when it asked for one. Keys reach the session through the
//! pseudo-terminal unchanged, except that Ctrl-C raises SIGINT when the session's terminal
//! settings would have.
//!
//! `suspend`/`resume` mark a question drawn into the transcript (a tool confirmation): while
//! one is up the real cursor shows where the transcript's is, and the view stays at the
//! bottom. They travel in the output as private OSC sequences, so they take effect exactly
//! between the bytes written before and after them.

use std::io::Write;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Paints the pane: its lines for a terminal of (cols, lines), top first.
pub type Painter = Arc<dyn Fn(usize, usize) -> Vec<String> + Send + Sync>;

const MARKER: &[u8] = b"7799";
const SUSPEND: &str = "\x1b]7799;kory-pane;suspend\x07";
const RESUME: &str = "\x1b]7799;kory-pane;resume\x07";
const CLEAR: &str = "\x1b]7799;kory-pane;clear\x07";
/// Transcript lines kept above the screen.
const SCROLLBACK: usize = 20_000;
/// Ctrl-C this many times within the window ends the process even when the session does not
/// answer it (a hung turn or shutdown).
const FORCE_QUIT_PRESSES: usize = 3;
const FORCE_QUIT_WINDOW: Duration = Duration::from_secs(2);
/// Output kept for replaying at a new size; past it the older half goes.
const LOG_LIMIT: usize = 8 * 1024 * 1024;
/// Rows one wheel notch scrolls.
const WHEEL_ROWS: usize = 3;
/// Session output taken in between looking at the keyboard: a session that writes without
/// pause must not hold up what is typed.
const OUTPUT_PER_ROUND: usize = 256 * 1024;
const IDLE_POLL_MS: i32 = 200;
/// The fastest the screen is drawn again while output streams.
const FRAME: Duration = Duration::from_millis(16);
/// An escape sequence typed in pieces waits this long for its rest.
const HELD_INPUT: Duration = Duration::from_millis(30);
// Button-event mouse tracking (1002): presses, drags and the wheel, for scrolling and
// selecting text. Nothing on screen opens on a click.
const ENTER: &str = "\x1b[?1049h\x1b[?1002h\x1b[?1006h\x1b[H\x1b[2J";
const LEAVE: &str =
    "\x1b[?2026l\x1b[0m\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?2004l\x1b[<u\x1b[?25h\x1b[?1049l";
const PILL: &str = " Jump to bottom (click) ↓ ";
const SELECTED_TOOL: &str = "\x1b[0m\x1b[38;2;129;199;132m\x1b[1m";
/// The whole screen's background (header, transcript, input and pane): pure black, whatever
/// the terminal's own theme background is.
const BAR: &str = "\x1b[48;2;0;0;0m";

/// The narrowest terminal that leaves the transcript room beside the task list.
const TASK_COLUMN_MIN_COLS: usize = 72;

/// The task list over the right of the transcript's top rows, after a rule. Its last row says
/// how many tasks did not fit.
fn task_column(
    tasks: &[String],
    cols: usize,
    rows: usize,
    place: impl Fn(usize) -> usize,
) -> Vec<u8> {
    let mut out = Vec::new();
    if tasks.is_empty() || cols < TASK_COLUMN_MIN_COLS {
        return out;
    }
    let width = (cols / 3).clamp(24, 48);
    let left = cols - width;
    let shown = rows.min(tasks.len());
    for (row, line) in tasks.iter().take(shown).enumerate() {
        let hidden = tasks.len() - shown;
        let line = if hidden > 0 && row + 1 == shown {
            console::style(format!("+{} more", hidden + 1))
                .dim()
                .to_string()
        } else {
            line.clone()
        };
        // Clear of the last column, as every row is.
        let text = console::truncate_str(&line, width.saturating_sub(3), "…");
        out.extend(format!("\x1b[{};{}H\x1b[0m{BAR}\x1b[K", place(row), left + 1).into_bytes());
        out.extend(on_bar(&format!("{} {text}", console::style("│").dim())).into_bytes());
    }
    out
}

/// `line` kept on black through its own resets, to the end of the row.
fn on_bar(line: &str) -> String {
    String::from_utf8_lossy(&on_black(line.as_bytes())).into_owned()
}

/// `row` (terminal bytes) on black: black first, black again after every SGR that resets the
/// background to the terminal's default (`0`, an empty SGR, `49`) without setting another, and
/// a background the row sets itself is kept. The caller clears the row before painting it.
fn on_black(row: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(row.len() + 32);
    out.extend_from_slice(BAR.as_bytes());
    let mut i = 0;
    while i < row.len() {
        if row[i] == 0x1b && row.get(i + 1) == Some(&b'[') {
            let body_start = i + 2;
            let mut end = body_start;
            while end < row.len() && !(0x40..=0x7e).contains(&row[end]) {
                end += 1;
            }
            if end >= row.len() {
                out.extend_from_slice(&row[i..]);
                break;
            }
            out.extend_from_slice(&row[i..=end]);
            if row[end] == b'm' && sgr_resets_background(&row[body_start..end]) {
                out.extend_from_slice(BAR.as_bytes());
            }
            i = end + 1;
        } else {
            out.push(row[i]);
            i += 1;
        }
    }
    out.extend_from_slice(b"\x1b[0m");
    out
}

/// Whether an SGR's parameters leave the background at the terminal default: a reset (`0` or
/// none) or `49` not followed by an explicit background. The arguments of 38/48/58 color
/// selectors (`38;5;0`, `48;2;r;g;b`) are skipped, so a palette index 0 is not a reset.
fn sgr_resets_background(params: &[u8]) -> bool {
    let text = String::from_utf8_lossy(params);
    if text.is_empty() {
        return true;
    }
    let fields: Vec<&str> = text.split(';').collect();
    let mut default_bg = false;
    let mut i = 0;
    while i < fields.len() {
        // A colon sub-parameter form (`38:2::r:g:b`) carries its arguments in one field.
        let head = fields[i].split(':').next().unwrap_or("");
        let colon_form = fields[i].contains(':');
        match head.parse::<u16>() {
            Err(_) if head.is_empty() => default_bg = true,
            Ok(0 | 49) => default_bg = true,
            // An explicit background: 48 (indexed or true color), 40–47, 100–107.
            Ok(48 | 40..=47 | 100..=107) => default_bg = false,
            _ => {}
        }
        if matches!(head, "38" | "48" | "58") && !colon_form {
            i += match fields.get(i + 1).copied() {
                Some("5") => 2,
                Some("2") => 4,
                _ => 0,
            };
        }
        i += 1;
    }
    default_bg
}

use base64::prelude::{Engine as _, BASE64_STANDARD};

/// A tool-call line chosen from the keyboard, opened as Enter would.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A tool-call line in the transcript, by its tool call id.
    ToolCall(String),
}

/// The last tool call chosen; the session takes it on `Key::Activate`.
static ACTIVATED: Mutex<Option<Target>> = Mutex::new(None);

/// The tool call behind the latest `Key::Activate`.
pub fn take_activation() -> Option<Target> {
    ACTIVATED.lock().unwrap().take()
}

/// Printed just before a tool-call line, so the keyboard can step to that call. Nothing
/// when no relay hosts the terminal.
pub fn tool_call_mark(id: &str) -> String {
    if active().is_none() {
        return String::new();
    }
    let id: String = id
        .chars()
        .filter(|c| !c.is_control() && *c != ';')
        .collect();
    format!("\x1b]7799;kory-pane;tool;{id}\x07")
}

pub(crate) fn md_span_begin_osc(raw: &str) -> String {
    format!(
        "\x1b]7799;kory-pane;md-begin;{}\x07",
        BASE64_STANDARD.encode(raw)
    )
}

pub(crate) fn md_span_end_osc() -> String {
    "\x1b]7799;kory-pane;md-end\x07".to_string()
}

struct Relay {
    real_out: RawFd,
    real_in: RawFd,
    master: RawFd,
    slave: RawFd,
    saved: [RawFd; 3],
    real_termios: libc::termios,
    wake: [RawFd; 2],
    painter: Mutex<Option<Painter>>,
    /// The bar pinned above the transcript (the account status), drawn on every frame.
    header: Mutex<Option<Painter>>,
    /// A child session shown in place of the session's own transcript and pane.
    child: Mutex<Option<ChildFeed>>,
    /// The session's task list, drawn on the right of its transcript.
    tasks: Mutex<Vec<String>>,
    stop: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// A child session's rendered transcript and its pane; `generation` changes with either.
struct ChildFeed {
    generation: u64,
    /// What `transcript` was made from.
    source: Arc<str>,
    transcript: Arc<Vec<u8>>,
    painter: Painter,
    header: Option<Painter>,
    /// The child's own task list, drawn where the session's would be.
    tasks: Vec<String>,
}

/// The child session on screen: its own emulator, so it scrolls, selects and rewraps exactly
/// as the session's transcript does.
struct ChildView {
    view: View,
    generation: u64,
    fed: Arc<Vec<u8>>,
}

impl ChildView {
    fn new(size: (usize, usize)) -> Self {
        Self {
            view: View::new(size.0, size.1),
            generation: u64::MAX,
            fed: Arc::default(),
        }
    }

    /// The child's transcript as rendered now. Output that only grew is appended, so a view
    /// scrolled up stays on its rows; anything else is drawn afresh.
    fn update(&mut self, feed: &ChildFeed) -> bool {
        if self.generation == feed.generation {
            return false;
        }
        self.generation = feed.generation;
        if !Arc::ptr_eq(&self.fed, &feed.transcript) {
            match feed.transcript.strip_prefix(self.fed.as_slice()) {
                Some(more) => self.view.output(more),
                None => {
                    let scroll_up = self.view.scroll_up;
                    let selected_tool = self.view.selected_tool.clone();
                    self.view = View::new(self.view.size().0, self.view.size().1);
                    self.view.output(&feed.transcript);
                    self.view.scroll_up = scroll_up;
                    self.view.selected_tool = selected_tool;
                }
            }
            self.fed = feed.transcript.clone();
        }
        true
    }
}

static RELAY: OnceLock<Option<Arc<Relay>>> = OnceLock::new();

/// Routes the session's terminal through the relay (once per process) and makes `painter` the
/// pane. False when the terminal cannot host one; the caller then keeps its plain output.
pub fn install(painter: Painter) -> bool {
    let Some(relay) = RELAY.get_or_init(start).clone() else {
        return false;
    };
    *relay.painter.lock().unwrap() = Some(painter);
    relay.wake();
    true
}

/// Routes the session's terminal through the relay before anything is printed, so the
/// session's header and everything after it are in the transcript; the pane comes later.
pub fn begin() -> bool {
    RELAY.get_or_init(start).is_some()
}

/// The bar drawn above the transcript, or none.
pub fn set_header(header: Option<Painter>) {
    if let Some(relay) = active() {
        *relay.header.lock().unwrap() = header;
        relay.wake();
    }
}

/// The pane goes away; the transcript stays on screen.
pub fn remove_painter() {
    if let Some(relay) = active() {
        *relay.painter.lock().unwrap() = None;
        relay.wake();
    }
}

/// Shows child session output (`transcript`, as the session itself would have printed it) and
/// `painter`'s pane in place of the session's own, until `hide_child`. Called again as the
/// child goes on. False when no relay hosts the terminal.
pub fn show_child(
    source: &Arc<str>,
    painter: Painter,
    header: Option<Painter>,
    tasks: Vec<String>,
) -> bool {
    let Some(relay) = active() else {
        return false;
    };
    // The relay waits for this lock between two frames, so nothing long happens under it.
    let shown = relay.child.lock().unwrap().as_ref().map(|feed| {
        (
            feed.generation,
            feed.source.clone(),
            feed.transcript.clone(),
        )
    });
    let transcript = match &shown {
        Some((_, shown, transcript)) if Arc::ptr_eq(shown, source) => transcript.clone(),
        _ => Arc::new(crlf(source)),
    };
    *relay.child.lock().unwrap() = Some(ChildFeed {
        generation: shown.map_or(0, |(generation, ..)| generation.wrapping_add(1)),
        source: source.clone(),
        transcript,
        painter,
        header,
        tasks,
    });
    relay.wake();
    true
}

/// The session's task list (lines already styled), or none.
pub fn set_tasks(tasks: Vec<String>) {
    if let Some(relay) = active() {
        let mut shown = relay.tasks.lock().unwrap();
        if *shown != tasks {
            *shown = tasks;
            drop(shown);
            relay.wake();
        }
    }
}

/// Back to the session's own transcript and pane.
pub fn hide_child() {
    if let Some(relay) = active() {
        if relay.child.lock().unwrap().take().is_some() {
            relay.wake();
        }
    }
}

/// Whether a relay hosts the terminal, so a child session can be shown in it.
pub fn is_active() -> bool {
    active().is_some()
}

/// Captured output ends lines with `\n` alone; the pseudo-terminal would have added the `\r`.
fn crlf(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len() + text.len() / 32);
    let mut previous = 0u8;
    for &byte in text.as_bytes() {
        if byte == b'\n' && previous != b'\r' {
            bytes.push(b'\r');
        }
        bytes.push(byte);
        previous = byte;
    }
    bytes
}

/// Draw again: what the pane shows changed.
pub fn repaint() {
    if let Some(relay) = active() {
        relay.wake();
    }
}

/// A question drawn into the transcript takes the cursor, after everything written so far.
pub fn suspend() {
    if active().is_some() {
        write_stdout(SUSPEND);
    }
}

pub fn resume() {
    if active().is_some() {
        write_stdout(RESUME);
    }
}

pub fn clear_transcript() {
    if active().is_some() {
        write_stdout(CLEAR);
    }
}

fn active() -> Option<Arc<Relay>> {
    RELAY.get().and_then(|relay| relay.clone())
}

fn write_stdout(text: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(text.as_bytes());
    let _ = stdout.flush();
}

fn start() -> Option<Arc<Relay>> {
    // SAFETY: plain POSIX calls on descriptors this function owns; every failure closes what
    // it opened before returning.
    unsafe {
        let mut real_termios = std::mem::zeroed::<libc::termios>();
        if libc::tcgetattr(libc::STDIN_FILENO, &mut real_termios) != 0 {
            return None;
        }
        let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        if master < 0 || libc::grantpt(master) != 0 || libc::unlockpt(master) != 0 {
            close_all(&[master]);
            return None;
        }
        let name = libc::ptsname(master);
        let slave = if name.is_null() {
            -1
        } else {
            libc::open(name, libc::O_RDWR | libc::O_NOCTTY)
        };
        let mut wake = [-1; 2];
        if slave < 0 || libc::pipe(wake.as_mut_ptr()) != 0 {
            close_all(&[master, slave, wake[0], wake[1]]);
            return None;
        }
        // The session keeps the terminal settings it had, but without echo: keys typed while
        // nothing reads them (an extension still loading, a turn starting) would otherwise be
        // printed into the transcript as `^[` and stray letters. The pane shows what is typed;
        // a program that wants echo turns it on. The relay reads the real terminal raw.
        let mut session_termios = real_termios;
        session_termios.c_lflag &= !(libc::ECHO | libc::ECHONL);
        session_termios.c_oflag |= libc::OPOST | libc::ONLCR;
        libc::tcsetattr(slave, libc::TCSANOW, &session_termios);
        let real_out = libc::dup(libc::STDOUT_FILENO);
        let real_in = libc::dup(libc::STDIN_FILENO);
        let saved = [
            libc::dup(libc::STDIN_FILENO),
            libc::dup(libc::STDOUT_FILENO),
            libc::dup(libc::STDERR_FILENO),
        ];
        for fd in [master, wake[0], wake[1], real_in] {
            libc::fcntl(
                fd,
                libc::F_SETFL,
                libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK,
            );
        }
        for fd in [
            master, wake[0], wake[1], real_in, real_out, saved[0], saved[1], saved[2],
        ] {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let mut raw = real_termios;
        libc::cfmakeraw(&mut raw);
        libc::tcsetattr(real_in, libc::TCSANOW, &raw);
        let size = copy_size(real_out, master);
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        write_fd(real_out, ENTER.as_bytes());
        libc::dup2(slave, libc::STDIN_FILENO);
        libc::dup2(slave, libc::STDOUT_FILENO);
        libc::dup2(slave, libc::STDERR_FILENO);

        let relay = Arc::new(Relay {
            real_out,
            real_in,
            master,
            slave,
            saved,
            real_termios,
            wake,
            painter: Mutex::new(None),
            header: Mutex::new(None),
            child: Mutex::new(None),
            tasks: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
            thread: Mutex::new(None),
        });
        let pump = relay.clone();
        *relay.thread.lock().unwrap() = Some(std::thread::spawn(move || pump.run(size)));
        libc::atexit(uninstall_at_exit);
        Some(relay)
    }
}

fn close_all(fds: &[RawFd]) {
    for &fd in fds {
        if fd >= 0 {
            // SAFETY: closing descriptors opened by `start`.
            unsafe { libc::close(fd) };
        }
    }
}

/// The process is exiting: give the session its terminal back, pass on what is still in
/// flight, leave the alternate screen and print the transcript where the terminal keeps it.
extern "C" fn uninstall_at_exit() {
    let Some(relay) = active() else {
        return;
    };
    // SAFETY: restores the descriptors `start` saved.
    unsafe {
        for (fd, saved) in relay.saved.iter().enumerate() {
            libc::dup2(*saved, fd as RawFd);
        }
    }
    relay.stop.store(true, Ordering::SeqCst);
    relay.wake();
    let thread = relay.thread.lock().unwrap().take();
    if let Some(thread) = thread {
        let _ = thread.join();
    }
}

/// The real terminal's size onto the pseudo-terminal, so everything that asks for the size
/// gets the real one. Returns (cols, lines).
fn copy_size(real: RawFd, master: RawFd) -> (usize, usize) {
    // SAFETY: TIOCGWINSZ/TIOCSWINSZ with a properly sized winsize.
    unsafe {
        let mut size = std::mem::zeroed::<libc::winsize>();
        if libc::ioctl(real, libc::TIOCGWINSZ, &mut size) != 0
            || size.ws_col == 0
            || size.ws_row == 0
        {
            return (80, 24);
        }
        libc::ioctl(master, libc::TIOCSWINSZ, &size);
        (size.ws_col as usize, size.ws_row as usize)
    }
}

fn write_fd(fd: RawFd, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        // SAFETY: writing from a live slice.
        let n = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if n < 0 {
            match std::io::Error::last_os_error().kind() {
                std::io::ErrorKind::Interrupted => continue,
                std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                _ => return,
            }
        }
        bytes = &bytes[n as usize..];
    }
}

/// Reads what is there, up to about `limit` bytes.
fn read_some(fd: RawFd, buf: &mut [u8], into: &mut Vec<u8>, limit: usize) {
    while into.len() < limit {
        // SAFETY: reading into a buffer of the given length.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            return;
        }
        into.extend_from_slice(&buf[..n as usize]);
    }
}

/// Writes what `fd` takes now and leaves the rest in `pending`.
fn write_ready(fd: RawFd, pending: &mut Vec<u8>) {
    let mut written = 0;
    while written < pending.len() {
        let rest = &pending[written..];
        // SAFETY: writing from a live slice.
        let n = unsafe { libc::write(fd, rest.as_ptr().cast(), rest.len()) };
        if n > 0 {
            written += n as usize;
            continue;
        }
        match std::io::Error::last_os_error().kind() {
            std::io::ErrorKind::Interrupted if n < 0 => continue,
            std::io::ErrorKind::WouldBlock => break,
            // Nothing reads it any more.
            _ => written = pending.len(),
        }
    }
    pending.drain(..written);
}

impl Relay {
    fn wake(&self) {
        // SAFETY: a one-byte write to the relay's own non-blocking pipe.
        unsafe { libc::write(self.wake[1], b"w".as_ptr().cast(), 1) };
    }

    /// Whether the session's terminal settings turn Ctrl-C into SIGINT right now.
    fn signals_on(&self) -> bool {
        // SAFETY: reading the pseudo-terminal's settings.
        unsafe {
            let mut termios = std::mem::zeroed::<libc::termios>();
            libc::tcgetattr(self.slave, &mut termios) == 0 && termios.c_lflag & libc::ISIG != 0
        }
    }

    /// Ctrl-C pressed again and again: the session is not answering it, so the terminal comes
    /// back now (transcript printed, settings restored) and the process ends, whatever it was
    /// waiting on.
    fn force_quit(&self, view: &mut View) -> ! {
        let mut out = view.forwarded();
        out.extend_from_slice(LEAVE.as_bytes());
        // SAFETY: the real terminal's own settings back, then an immediate exit; nothing else
        // in the process can be trusted to finish.
        unsafe { libc::tcsetattr(self.real_in, libc::TCSANOW, &self.real_termios) };
        write_fd(self.real_out, &out);
        write_fd(self.real_out, &view.transcript());
        write_fd(
            self.real_out,
            b"\r\n  kory: force quit (Ctrl-C pressed 3 times)\r\n",
        );
        unsafe { libc::_exit(130) }
    }

    fn run(&self, (cols, lines): (usize, usize)) {
        let mut view = View::new(cols, lines);
        let mut child: Option<ChildView> = None;
        let mut buf = vec![0u8; 64 * 1024];
        let mut last_frame = Instant::now() - FRAME;
        let mut dirty = true;
        let mut interrupts: Vec<Instant> = Vec::new();
        // Input the session has not taken yet. A session that does not read (it is starting a
        // turn, or writing output only this thread can take) must not stop the relay.
        let mut to_session: Vec<u8> = Vec::new();
        // X11 keeps clipboard ownership only while this handle stays alive.
        let mut clipboard: Option<arboard::Clipboard> = None;
        loop {
            let stopping = self.stop.load(Ordering::SeqCst);
            let timeout = if stopping {
                30
            } else if dirty
                || !to_session.is_empty()
                || view.holding_input()
                || child
                    .as_ref()
                    .is_some_and(|shown| shown.view.holding_input())
            {
                FRAME.as_millis() as i32
            } else {
                IDLE_POLL_MS
            };
            let mut fds = [self.master, self.real_in, self.wake[0]].map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            // SAFETY: polling three descriptors this relay owns.
            unsafe { libc::poll(fds.as_mut_ptr(), 3, timeout) };

            let mut output = Vec::new();
            read_some(self.master, &mut buf, &mut output, OUTPUT_PER_ROUND);
            if !output.is_empty() {
                view.output(&output);
                dirty = true;
            }
            let replies = view.take_replies();
            if !replies.is_empty() {
                to_session.extend_from_slice(&replies);
            }
            let child_painter = {
                let feed = self.child.lock().unwrap();
                match (feed.as_ref(), child.as_mut()) {
                    (None, Some(_)) => {
                        child = None;
                        dirty = true;
                        None
                    }
                    (None, None) => None,
                    (Some(feed), shown) => {
                        let shown = match shown {
                            Some(shown) => shown,
                            None => child.insert(ChildView::new(view.size())),
                        };
                        dirty |= shown.update(feed);
                        Some((
                            feed.painter.clone(),
                            feed.header.clone(),
                            feed.tasks.clone(),
                        ))
                    }
                }
            };
            let mut typed = Vec::new();
            if !stopping {
                read_some(self.real_in, &mut buf, &mut typed, usize::MAX);
            }
            // A child on screen scrolls and selects in its own transcript.
            let input = match child.as_mut() {
                Some(shown) => shown.view.input(&typed, Instant::now()),
                None => view.input(&typed, Instant::now()),
            };
            if input.scrolled {
                dirty = true;
            }
            let active_view = match child.as_mut() {
                Some(shown) => &mut shown.view,
                None => &mut view,
            };
            let copied = active_view.take_clipboard(|text| {
                if clipboard.is_none() {
                    clipboard = arboard::Clipboard::new().ok();
                }
                if let Some(clipboard) = clipboard.as_mut() {
                    let _ = clipboard.set_text(text);
                }
            });
            if !copied.is_empty() {
                write_fd(self.real_out, &copied);
            }
            if input.interrupt > 0 {
                let now = Instant::now();
                interrupts.retain(|at| now.duration_since(*at) < FORCE_QUIT_WINDOW);
                interrupts.extend(std::iter::repeat_n(now, input.interrupt));
                if interrupts.len() >= FORCE_QUIT_PRESSES {
                    self.force_quit(&mut view);
                }
            }
            for sequence in &input.interrupts {
                if self.signals_on() {
                    // SAFETY: the signal the terminal would have raised for Ctrl-C.
                    unsafe { libc::kill(libc::getpid(), libc::SIGINT) };
                } else {
                    to_session.extend_from_slice(sequence);
                }
            }
            if !input.forward.is_empty() {
                to_session.extend_from_slice(&input.forward);
            }
            if let Some(target) = input.activate {
                *ACTIVATED.lock().unwrap() = Some(target);
                to_session.extend_from_slice(super::keys::ACTIVATE_SEQUENCE);
            }
            write_ready(self.master, &mut to_session);
            // SAFETY: draining the wake pipe.
            while unsafe { libc::read(self.wake[0], buf.as_mut_ptr().cast(), buf.len()) } > 0 {
                dirty = true;
            }
            let size = copy_size(self.real_out, self.master);
            if size != view.size() {
                view.resize(size);
                dirty = true;
            }
            if let Some(shown) = child.as_mut().filter(|shown| shown.view.size() != size) {
                shown.view.resize(size);
                dirty = true;
            }
            if stopping && output.is_empty() {
                let mut out = view.forwarded();
                out.extend_from_slice(LEAVE.as_bytes());
                // SAFETY: the real terminal's own settings back.
                unsafe { libc::tcsetattr(self.real_in, libc::TCSANOW, &self.real_termios) };
                write_fd(self.real_out, &out);
                write_fd(self.real_out, &view.transcript());
                close_all(&[self.slave, self.master]);
                return;
            }
            if dirty && last_frame.elapsed() >= FRAME {
                let (painter, header, tasks) = match child_painter {
                    Some((painter, header, tasks)) => (Some(painter), header, tasks),
                    None => (
                        self.painter.lock().unwrap().clone(),
                        self.header.lock().unwrap().clone(),
                        self.tasks.lock().unwrap().clone(),
                    ),
                };
                let pane = painter
                    .map(|painter| painter(size.0, size.1))
                    .unwrap_or_default();
                let header = header
                    .map(|header| header(size.0, size.1))
                    .unwrap_or_default();
                let mut out = view.forwarded();
                match child.as_mut() {
                    Some(shown) => {
                        out.extend_from_slice(&shown.view.frame_with(&header, &pane, &tasks));
                    }
                    None => out.extend_from_slice(&view.frame_with(&header, &pane, &tasks)),
                }
                write_fd(self.real_out, &out);
                last_frame = Instant::now();
                dirty = false;
            }
        }
    }
}

/// What the emulator hands the relay besides the screen: sequences meant for the real
/// terminal (titles, progress, keyboard modes), answers to the session's queries, and the
/// pane's markers.
/// Maps a rendered transcript region `(start..end)` back to its raw markdown source for copying.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RawSpan {
    start: (usize, usize),
    end: (usize, usize),
    raw: String,
}

#[derive(Default)]
struct Sink {
    forward: Vec<u8>,
    replies: Vec<u8>,
    /// Some(true) at a suspend marker, Some(false) at a resume, the last one seen.
    question: Option<bool>,
    /// Tool-call lines marked since the view last took them: (transcript row, call id).
    tools: Vec<(usize, String)>,
    /// Open markdown span awaiting its `md-end` marker.
    pending_raw: Option<((usize, usize), String)>,
    /// Completed raw markdown spans since the view last took them.
    raw_spans: Vec<RawSpan>,
}

impl vt100::Callbacks for Sink {
    fn audible_bell(&mut self, _: &mut vt100::Screen) {
        self.forward.push(0x07);
    }

    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        self.forward.extend_from_slice(b"\x1b]2;");
        self.forward.extend_from_slice(title);
        self.forward.push(0x07);
    }

    fn set_window_icon_name(&mut self, _: &mut vt100::Screen, name: &[u8]) {
        self.forward.extend_from_slice(b"\x1b]1;");
        self.forward.extend_from_slice(name);
        self.forward.push(0x07);
    }

    fn copy_to_clipboard(&mut self, _: &mut vt100::Screen, ty: &[u8], data: &[u8]) {
        self.forward.extend_from_slice(b"\x1b]52;");
        self.forward.extend_from_slice(ty);
        self.forward.push(b';');
        self.forward.extend_from_slice(data);
        self.forward.push(0x07);
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        _i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        let first = params.first().and_then(|p| p.first()).copied();
        match (i1, c, first) {
            // The kitty keyboard protocol's push and pop reach the real terminal.
            (Some(b'>'), 'u', _) | (Some(b'<'), 'u', _) | (Some(b'='), 'u', _) => {
                self.forward.extend_from_slice(b"\x1b[");
                self.forward.push(i1.unwrap_or(b'>'));
                // The emulator reports an omitted parameter as 0, and `CSI < 0 u` pops nothing:
                // a pop sent that way left the protocol on after every turn, so Ctrl-C arrived
                // as `ESC[99;5u` text. An omitted parameter stays omitted.
                let omitted = params.iter().all(|p| p.iter().all(|n| *n == 0));
                if !omitted {
                    let numbers: Vec<String> = params
                        .iter()
                        .map(|p| p.iter().map(u16::to_string).collect::<Vec<_>>().join(":"))
                        .collect();
                    self.forward.extend_from_slice(numbers.join(";").as_bytes());
                }
                self.forward.push(b'u');
            }
            // The cursor position report and the device attributes, as a terminal answers.
            (None, 'n', Some(6)) => {
                let (row, col) = screen.cursor_position();
                self.replies
                    .extend_from_slice(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
            }
            (None, 'n', Some(5)) => self.replies.extend_from_slice(b"\x1b[0n"),
            (None, 'c', None | Some(0)) => self.replies.extend_from_slice(b"\x1b[?62;22c"),
            _ => {}
        }
    }

    fn unhandled_osc(&mut self, screen: &mut vt100::Screen, params: &[&[u8]]) {
        match params {
            [MARKER, b"kory-pane", b"suspend"] => self.question = Some(true),
            [MARKER, b"kory-pane", b"resume"] => self.question = Some(false),
            // The line the cursor starts now is that tool call's.
            [MARKER, b"kory-pane", b"tool", id @ ..] if !screen.alternate_screen() => {
                screen.set_scrollback(usize::MAX);
                let scrollback = screen.scrollback();
                screen.set_scrollback(0);
                let row = scrollback + screen.cursor_position().0 as usize;
                let id = String::from_utf8_lossy(&id.join(&b';')).into_owned();
                self.tools.push((row, id));
            }
            [MARKER, b"kory-pane", b"md-begin", encoded] if !screen.alternate_screen() => {
                if let Ok(raw) = BASE64_STANDARD
                    .decode(encoded)
                    .ok()
                    .and_then(|decoded| String::from_utf8(decoded).ok())
                    .ok_or(())
                {
                    screen.set_scrollback(usize::MAX);
                    let scrollback = screen.scrollback();
                    screen.set_scrollback(0);
                    let (cur_row, cur_col) = screen.cursor_position();
                    let pos = (scrollback + cur_row as usize, cur_col as usize);
                    self.pending_raw = Some((pos, raw));
                }
            }
            [MARKER, b"kory-pane", b"md-end"] if !screen.alternate_screen() => {
                if let Some((start, raw)) = self.pending_raw.take() {
                    screen.set_scrollback(usize::MAX);
                    let scrollback = screen.scrollback();
                    screen.set_scrollback(0);
                    let (cur_row, cur_col) = screen.cursor_position();
                    let cols = screen.size().1 as usize;
                    let mut col = cur_col as usize;
                    let row = scrollback + cur_row as usize;
                    if col + 1 == cols
                        && screen
                            .cell(cur_row, cur_col)
                            .is_some_and(|c| c.has_contents())
                        && (row, col) >= start
                    {
                        col = cols;
                    }
                    let end = (row, col);
                    if end >= start {
                        self.raw_spans.push(RawSpan { start, end, raw });
                    }
                }
            }
            [MARKER, ..] => {}
            // Progress (OSC 9;4), notifications and the like are the real terminal's.
            params => {
                self.forward.extend_from_slice(b"\x1b]");
                self.forward.extend_from_slice(&params.join(&b';'));
                self.forward.push(0x07);
            }
        }
    }
}

/// What typed input meant: bytes for the session, whether Ctrl-C was pressed, and whether the
/// view scrolled.
#[derive(Default, Debug)]
struct Input {
    forward: Vec<u8>,
    /// Ctrl-C presses, plain or in the kitty keyboard protocol's encoding.
    interrupt: usize,
    /// Each press as it was typed, sent to the session as a key when its terminal settings do
    /// not make Ctrl-C a signal.
    interrupts: Vec<Vec<u8>>,
    scrolled: bool,
    /// A click on a tool call or child, for the session as `Key::Activate`.
    activate: Option<Target>,
}

/// Text dragged over with the mouse, as (transcript row, column) from where the drag began to
/// where it is now.
#[derive(Clone, Copy)]
struct Selection {
    anchor: (usize, usize),
    head: (usize, usize),
}

impl Selection {
    fn ordered(&self) -> ((usize, usize), (usize, usize)) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    /// The columns of transcript row `row` it covers, as (first column, width), when any.
    fn columns(&self, row: usize, cols: usize) -> Option<(usize, usize)> {
        let (start, end) = self.ordered();
        if row < start.0 || row > end.0 {
            return None;
        }
        let first = if row == start.0 { start.1 } else { 0 };
        let past = if row == end.0 { end.1 + 1 } else { cols };
        (past > first).then(|| (first, past.min(cols) - first))
    }
}

/// The transcript, how far it is scrolled up, and the rows on the real screen.
struct View {
    parser: vt100::Parser<Sink>,
    /// Rows the view sits above the transcript's live end; 0 follows the output.
    scroll_up: usize,
    /// The transcript's length at the last frame, to keep a scrolled view on its rows.
    last_end: usize,
    /// A question in the transcript has the cursor.
    question: bool,
    /// Input bytes of an escape sequence still arriving.
    held: Vec<u8>,
    held_since: Option<Instant>,
    /// The transcript rows on screen at the last frame, for clicks on the pill.
    transcript_rows: usize,
    /// Rows the header bar took at the last frame; mouse rows below it are counted from it.
    top: usize,
    /// The last byte of output fed so far was a carriage return.
    after_cr: bool,
    /// The transcript row at the top of the screen at the last frame, for mouse positions.
    view_start: usize,
    selection: Option<Selection>,
    /// A copied selection waiting to reach the local and terminal clipboards.
    clipboard: Option<String>,
    /// Whether the real terminal has bracketed paste on.
    paste_mode: bool,
    /// The session's output, replayed into a new emulator when the size changes.
    log: Vec<u8>,
    /// The transcript rows that are tool-call lines, and their call ids.
    tool_rows: std::collections::HashMap<usize, String>,
    /// Raw markdown spans mapped to rendered transcript coordinates, sorted by `start`.
    raw_spans: Vec<RawSpan>,
    /// A tool-call row highlighted in green via Shift+Up / Up / Down: (transcript row, call id).
    selected_tool: Option<(usize, String)>,
    /// A click on a target, waiting for `input` to report it.
    clicked: Option<Target>,
}

fn is_history_row(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with('▸')
        || trimmed.starts_with('🤔')
        || trimmed.starts_with("💻")
        || trimmed.starts_with('🔍')
        || trimmed.starts_with('📝')
        || trimmed.starts_with('🔀')
        || trimmed.starts_with('🌐')
        || trimmed.starts_with('🔧')
        || trimmed.starts_with('🤖')
        || trimmed.starts_with('🌱')
        || trimmed.starts_with('●')
        || trimmed.starts_with('◐')
        || trimmed.starts_with('○')
        || trimmed.starts_with('✗')
}

impl View {
    fn new(cols: usize, lines: usize) -> Self {
        Self {
            parser: vt100::Parser::new_with_callbacks(
                lines.max(2) as u16,
                cols.max(2) as u16,
                SCROLLBACK,
                Sink::default(),
            ),
            scroll_up: 0,
            last_end: 0,
            question: false,
            held: Vec::new(),
            held_since: None,
            transcript_rows: 0,
            top: 0,
            after_cr: false,
            view_start: 0,
            selection: None,
            clipboard: None,
            paste_mode: false,
            log: Vec::new(),
            tool_rows: Default::default(),
            raw_spans: Vec::new(),
            selected_tool: None,
            clicked: None,
        }
    }

    /// Tool-call lines and raw markdown spans the emulator saw marked since the last call.
    fn take_marks(&mut self) {
        let marks = std::mem::take(&mut self.parser.callbacks_mut().tools);
        self.tool_rows.extend(marks);
        let spans = std::mem::take(&mut self.parser.callbacks_mut().raw_spans);
        self.raw_spans.extend(spans);
    }

    fn size(&self) -> (usize, usize) {
        let (rows, cols) = self.parser.screen().size();
        (cols as usize, rows as usize)
    }

    fn output(&mut self, mut bytes: &[u8]) {
        if let Some(pos) = bytes
            .windows(CLEAR.len())
            .rposition(|window| window == CLEAR.as_bytes())
        {
            self.feed(&bytes[..pos]);
            let modes = self.parser.screen().input_mode_formatted();
            let forward = std::mem::take(&mut self.parser.callbacks_mut().forward);
            let paste_mode = self.paste_mode;
            let held = std::mem::take(&mut self.held);
            let held_since = self.held_since;
            let size = self.size();
            *self = Self::new(size.0, size.1);
            self.parser.process(&modes);
            self.parser.callbacks_mut().forward = forward;
            self.log = modes;
            self.paste_mode = paste_mode;
            self.held = held;
            self.held_since = held_since;
            bytes = &bytes[pos + CLEAR.len()..];
            if bytes.is_empty() {
                return;
            }
        }
        let fed = self.feed(bytes);
        if bytes.starts_with(b"\x1b[1A\r\x1b[2K") {
            if let Some(stripped) = self.log.strip_suffix(b"\r\n") {
                let prev_end = stripped
                    .iter()
                    .rposition(|&b| b == b'\n')
                    .map_or(0, |idx| idx + 1);
                self.log.truncate(prev_end);
                if let Some(rest) = fed.strip_prefix(b"\x1b[1A\r\x1b[2K") {
                    self.log.extend_from_slice(rest);
                } else {
                    self.log.extend_from_slice(&fed);
                }
            } else {
                self.log.extend_from_slice(&fed);
            }
        } else {
            self.log.extend_from_slice(&fed);
        }
        if self.log.len() > LOG_LIMIT {
            // Keep the newer half, from a line start.
            let cut = self.log.len() - LOG_LIMIT / 2;
            let cut = self.log[cut..]
                .iter()
                .position(|b| *b == b'\n')
                .map_or(cut, |offset| cut + offset + 1);
            self.log.drain(..cut);
        }
        self.take_marks();
        if let Some(question) = self.parser.callbacks_mut().question.take() {
            self.question = question;
            if question {
                self.scroll_up = 0;
            }
        }
    }

    /// Feeds output to the emulator and returns what it was fed. A line feed with no carriage
    /// return before it (written while something had the session's terminal in raw output mode,
    /// OPOST/ONLCR off) gets one, as the terminal's own newline translation would have given it,
    /// so the transcript never staircases. A full-screen program keeps its bare line feeds, which
    /// may mean "down one row"; the screen is checked at each line feed, so switching to the
    /// alternate screen partway through a chunk is honored.
    fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len() + 8);
        let mut start = 0;
        for (index, byte) in bytes.iter().enumerate() {
            if *byte != b'\n' {
                continue;
            }
            self.parser.process(&bytes[start..index]);
            out.extend_from_slice(&bytes[start..index]);
            let after_cr = match index.checked_sub(1) {
                Some(previous) if previous >= start => bytes[previous] == b'\r',
                _ => out.last().map_or(self.after_cr, |last| *last == b'\r'),
            };
            if !after_cr && !self.parser.screen().alternate_screen() {
                self.parser.process(b"\r");
                out.push(b'\r');
            }
            self.parser.process(b"\n");
            out.push(b'\n');
            start = index + 1;
        }
        self.parser.process(&bytes[start..]);
        out.extend_from_slice(&bytes[start..]);
        if let Some(last) = out.last() {
            self.after_cr = *last == b'\r';
        }
        out
    }

    fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.parser.callbacks_mut().replies)
    }

    /// Sequences meant for the real terminal, and the bracketed-paste mode the session wants.
    fn forwarded(&mut self) -> Vec<u8> {
        let mut out = std::mem::take(&mut self.parser.callbacks_mut().forward);
        let paste = self.parser.screen().bracketed_paste();
        if paste != self.paste_mode {
            out.extend_from_slice(if paste {
                b"\x1b[?2004h"
            } else {
                b"\x1b[?2004l"
            });
            self.paste_mode = paste;
        }
        out
    }

    fn take_clipboard(&mut self, copy_local: impl FnOnce(&str)) -> Vec<u8> {
        let Some(text) = self.clipboard.take() else {
            return Vec::new();
        };
        copy_local(&text);
        // OSC 52 also reaches the user's clipboard when Kory runs over SSH.
        format!("\x1b]52;c;{}\x07", BASE64_STANDARD.encode(text)).into_bytes()
    }

    /// A new terminal size. The emulator cannot reflow, so a fresh one at the new size replays
    /// the output: lines wrap again at the new width, the way the session wrote them, and none
    /// is cut off by a narrower window and lost when it widens again.
    fn resize(&mut self, (cols, lines): (usize, usize)) {
        let modes = self.parser.screen().input_mode_formatted();
        let mut parser = vt100::Parser::new_with_callbacks(
            lines.max(2) as u16,
            cols.max(2) as u16,
            SCROLLBACK,
            Sink::default(),
        );
        parser.process(&self.log);
        // The retained transcript may no longer contain the mode-setting bytes.
        parser.process(&modes);
        // The tool-call lines and raw markdown spans sit on other rows at the new width.
        let tools = std::mem::take(&mut parser.callbacks_mut().tools);
        let raw_spans = std::mem::take(&mut parser.callbacks_mut().raw_spans);
        // What replaying asked of the real terminal was done the first time.
        *parser.callbacks_mut() = Sink::default();
        let prev_selected = self.selected_tool.as_ref().map(|(_, id)| id.clone());
        self.parser = parser;
        self.tool_rows = tools.into_iter().collect();
        self.raw_spans = raw_spans;
        self.selection = None;
        self.last_end = self.end();
        if let Some(id) = prev_selected {
            self.selected_tool = self
                .valid_tool_rows()
                .into_iter()
                .rfind(|(_, row_id)| *row_id == id);
        }
    }

    fn valid_tool_rows(&mut self) -> Vec<(usize, String)> {
        let end = self.end();
        let (cols, _) = self.size();
        let mut rows: Vec<(usize, String)> = self
            .tool_rows
            .iter()
            .filter(|(&at, _)| at < end)
            .map(|(&at, id)| (at, id.clone()))
            .collect();
        rows.sort_by_key(|(at, _)| *at);
        rows.retain(|(at, _)| is_history_row(&self.row_text(*at, 0, cols).0));
        rows
    }

    fn reveal_row(&mut self, at: usize) {
        if self.transcript_rows == 0 {
            return;
        }
        let end = self.end();
        let rows = self.transcript_rows;
        let view_end = end.saturating_sub(self.scroll_up);
        let view_start = view_end.saturating_sub(rows);
        if at < view_start {
            let target_end = (at + rows).min(end);
            self.scroll_up = end.saturating_sub(target_end);
        } else if at >= view_end {
            let target_end = (at + 1).min(end);
            self.scroll_up = end.saturating_sub(target_end);
        }
    }

    fn select_or_step_tool(&mut self, delta: isize) -> bool {
        let valid = self.valid_tool_rows();
        if valid.is_empty() {
            return self.selected_tool.take().is_some();
        }
        match self.selected_tool.clone() {
            None if delta < 0 => {
                let (at, id) = valid[valid.len() - 1].clone();
                self.selected_tool = Some((at, id));
                self.reveal_row(at);
                true
            }
            None => false,
            Some((cur_at, cur_id)) => {
                let idx = valid
                    .iter()
                    .position(|(at, id)| *at == cur_at && *id == cur_id)
                    .or_else(|| valid.iter().rposition(|(_, id)| *id == cur_id))
                    .unwrap_or(valid.len() - 1);
                if delta < 0 {
                    let next = idx.saturating_sub(1);
                    let (at, id) = valid[next].clone();
                    self.selected_tool = Some((at, id));
                    self.reveal_row(at);
                    true
                } else if idx + 1 >= valid.len() {
                    self.selected_tool = None;
                    self.follow();
                    true
                } else {
                    let (at, id) = valid[idx + 1].clone();
                    self.selected_tool = Some((at, id));
                    self.reveal_row(at);
                    true
                }
            }
        }
    }

    fn holding_input(&self) -> bool {
        !self.held.is_empty()
    }

    /// Typed bytes: the wheel, PageUp/PageDown and the pill are the view's; everything else
    /// goes to the session (which also brings the view back to the live end).
    fn input(&mut self, typed: &[u8], now: Instant) -> Input {
        let mut input = Input::default();
        let mut bytes = std::mem::take(&mut self.held);
        bytes.extend_from_slice(typed);
        let full_screen = self.parser.screen().alternate_screen();
        let mut i = 0;
        while i < bytes.len() {
            let rest = &bytes[i..];
            if rest[0] == 0x1b {
                match sequence_len(rest) {
                    None => {
                        let since = *self.held_since.get_or_insert(now);
                        if now.duration_since(since) < HELD_INPUT {
                            self.held = rest.to_vec();
                            return input;
                        }
                        // A lone ESC or a sequence that never completed.
                        if rest == [0x1b]
                            && !full_screen
                            && !self.question
                            && self.selected_tool.take().is_some()
                        {
                            self.follow();
                            input.scrolled = true;
                            break;
                        }
                        input.forward.extend_from_slice(rest);
                        break;
                    }
                    Some(len) => {
                        let sequence = &rest[..len];
                        i += len;
                        if let Some(mouse) = sgr_mouse(sequence) {
                            if full_screen {
                                if self.parser.screen().mouse_protocol_mode()
                                    != vt100::MouseProtocolMode::None
                                {
                                    input.forward.extend_from_slice(sequence);
                                }
                            } else {
                                input.scrolled |= self.mouse(mouse);
                            }
                            continue;
                        }
                        match sequence {
                            b"\x1b[5~" if !full_screen => {
                                input.scrolled |= self.scroll(self.page() as isize)
                            }
                            b"\x1b[6~" if !full_screen => {
                                input.scrolled |= self.scroll(-(self.page() as isize))
                            }
                            sequence if is_kitty_ctrl_c(sequence) => {
                                input.interrupt += 1;
                                input.interrupts.push(sequence.to_vec());
                            }
                            // A key release the protocol reports separately means nothing here.
                            sequence if is_kitty_release(sequence) => {}
                            sequence
                                if !full_screen
                                    && !self.question
                                    && is_shift_up_sequence(sequence) =>
                            {
                                input.scrolled |= self.select_or_step_tool(-1);
                            }
                            sequence
                                if !full_screen
                                    && !self.question
                                    && self.selected_tool.is_some()
                                    && is_up_sequence(sequence) =>
                            {
                                input.scrolled |= self.select_or_step_tool(-1);
                            }
                            sequence
                                if !full_screen
                                    && !self.question
                                    && self.selected_tool.is_some()
                                    && is_down_sequence(sequence) =>
                            {
                                input.scrolled |= self.select_or_step_tool(1);
                            }
                            sequence
                                if !full_screen
                                    && !self.question
                                    && self.selected_tool.is_some()
                                    && is_kitty_escape(sequence) =>
                            {
                                self.selected_tool = None;
                                self.follow();
                                input.scrolled = true;
                            }
                            sequence
                                if !full_screen
                                    && !self.question
                                    && self.selected_tool.is_some()
                                    && is_kitty_plain_enter(sequence) =>
                            {
                                if let Some((_, ref id)) = self.selected_tool {
                                    self.clicked = Some(Target::ToolCall(id.clone()));
                                }
                            }
                            _ => {
                                self.selected_tool = None;
                                input.scrolled |= self.follow();
                                input.forward.extend_from_slice(sequence);
                            }
                        }
                        continue;
                    }
                }
            }
            if rest[0] == 0x03 {
                self.selected_tool = None;
                input.interrupt += 1;
                input.interrupts.push(vec![0x03]);
            } else if rest[0] == b'\r'
                && !full_screen
                && !self.question
                && self.selected_tool.is_some()
            {
                if let Some((_, ref id)) = self.selected_tool {
                    self.clicked = Some(Target::ToolCall(id.clone()));
                }
            } else {
                self.selected_tool = None;
                input.scrolled |= self.follow();
                input.forward.push(rest[0]);
            }
            i += 1;
        }
        self.held_since = None;
        input.activate = self.clicked.take();
        input
    }

    fn page(&self) -> usize {
        self.transcript_rows.saturating_sub(2).max(1)
    }

    /// Back to the live end, dropping any selection; true when the view changed.
    fn follow(&mut self) -> bool {
        let selected = self.selection.take().is_some();
        std::mem::replace(&mut self.scroll_up, 0) != 0 || selected
    }

    fn scroll(&mut self, rows: isize) -> bool {
        let before = self.scroll_up;
        self.scroll_up = self
            .scroll_up
            .saturating_add_signed(rows)
            .min(self.end().saturating_sub(self.transcript_rows.max(1)));
        before != self.scroll_up
    }

    fn mouse(&mut self, (button, col, row, pressed): (u16, u16, u16, bool)) -> bool {
        // Everything below the header bar counts its rows from the bar's bottom. On the bar a
        // press does nothing; a drag or release there acts at the first row under it.
        let top = self.top as u16;
        let on_bar = row < top;
        let row = row.saturating_sub(top);
        if on_bar && button == 0 && pressed {
            return false;
        }
        match button {
            64 => self.scroll(WHEEL_ROWS as isize),
            65 => self.scroll(-(WHEEL_ROWS as isize)),
            // The pill sits on the last transcript row.
            0 if pressed
                && self.scroll_up > 0
                && row as usize + 1 == self.transcript_rows
                && (pill_columns(self.size().0).0..=pill_columns(self.size().0).1)
                    .contains(&(col as usize)) =>
            {
                self.follow()
            }
            0 if pressed => self.begin_selection(col, row),
            // Motion with the left button held.
            32 => self.drag_selection(col, row),
            0 => self.end_selection(col, row),
            2 if pressed => {
                let Some(selection) = self.selection.take() else {
                    return false;
                };
                self.clipboard = Some(self.selected_text(selection));
                true
            }
            _ => false,
        }
    }

    /// The transcript position under the mouse, held inside the transcript's rows.
    fn position(&self, col: u16, row: u16) -> (usize, usize) {
        let row = (row as usize).min(self.transcript_rows.saturating_sub(1));
        (self.view_start + row, col as usize)
    }

    fn begin_selection(&mut self, col: u16, row: u16) -> bool {
        let had_one = self.selection.is_some();
        self.selection = ((row as usize) < self.transcript_rows).then(|| {
            let at = self.position(col, row);
            Selection {
                anchor: at,
                head: at,
            }
        });
        had_one
    }

    /// A drag to the top or bottom row keeps the view moving, so a selection can pass the screen.
    fn drag_selection(&mut self, col: u16, row: u16) -> bool {
        if self.selection.is_none() {
            return false;
        }
        if row == 0 {
            self.scroll(1);
        } else if row as usize + 1 >= self.transcript_rows {
            self.scroll(-1);
        }
        let at = self.position(col, row);
        if let Some(selection) = &mut self.selection {
            selection.head = at;
        }
        true
    }

    /// Letting go copies the text; a click that dragged nowhere selects nothing.
    fn end_selection(&mut self, col: u16, row: u16) -> bool {
        let at = self.position(col, row);
        let Some(selection) = &mut self.selection else {
            return false;
        };
        selection.head = at;
        let selection = *selection;
        if selection.anchor == selection.head {
            self.selection = None;
        } else {
            self.clipboard = Some(self.selected_text(selection));
        }
        true
    }

    /// Lines the terminal wrapped join back up, so a copied line is the line the session wrote.
    /// Rendered markdown spans covered by the selection copy as their raw markdown source.
    fn selected_text(&mut self, selection: Selection) -> String {
        let (cols, _) = self.size();
        let (start, end) = selection.ordered();
        let sel_first = start;
        let sel_past = (end.0, (end.1 + 1).min(cols));

        let spans: Vec<RawSpan> = self
            .raw_spans
            .iter()
            .filter(|span| {
                if span.start == span.end {
                    span.start >= sel_first && span.start < sel_past
                } else {
                    span.start >= sel_first && span.end <= sel_past
                }
            })
            .cloned()
            .collect();

        if spans.is_empty() {
            return self.selected_plain_text(selection);
        }

        let mut text = String::new();
        let mut span_idx = 0;
        let mut row = start.0;
        let mut col = selection.columns(row, cols).map_or(0, |(f, _)| f);

        while row <= end.0 {
            let Some((row_first, row_width)) = selection.columns(row, cols) else {
                row += 1;
                col = selection.columns(row, cols).map_or(0, |(f, _)| f);
                continue;
            };
            let row_past = row_first + row_width;
            if col < row_first {
                col = row_first;
            }

            while span_idx < spans.len()
                && (spans[span_idx].end < (row, col)
                    || (spans[span_idx].start == spans[span_idx].end
                        && spans[span_idx].start < (row, col)))
            {
                span_idx += 1;
            }

            let mut row_buf = String::new();
            let mut jumped_row = false;

            while col <= row_past {
                while span_idx < spans.len()
                    && spans[span_idx].start == spans[span_idx].end
                    && spans[span_idx].start == (row, col)
                {
                    row_buf.push_str(&spans[span_idx].raw);
                    span_idx += 1;
                }
                if col >= row_past {
                    break;
                }
                if span_idx < spans.len() && spans[span_idx].start == (row, col) {
                    let span = &spans[span_idx];
                    span_idx += 1;
                    row_buf.push_str(&span.raw);
                    if span.end.0 > row {
                        text.push_str(&row_buf);
                        row_buf.clear();
                        row = span.end.0;
                        col = span.end.1;
                        jumped_row = true;
                        break;
                    } else {
                        col = span.end.1;
                        continue;
                    }
                }
                let next_stop = if span_idx < spans.len() && spans[span_idx].start.0 == row {
                    spans[span_idx].start.1.min(row_past)
                } else {
                    row_past
                };
                if next_stop > col {
                    let (chunk, _) = self.row_text(row, col, next_stop - col);
                    row_buf.push_str(&chunk);
                    col = next_stop;
                } else {
                    break;
                }
            }

            if jumped_row {
                continue;
            }

            let (_, wrapped) = self.row_text(row, row_first, row_width);
            text.push_str(row_buf.trim_end());
            if row < end.0 && !wrapped {
                text.push('\n');
            }
            row += 1;
            col = selection.columns(row, cols).map_or(0, |(f, _)| f);
        }

        text
    }

    fn selected_plain_text(&mut self, selection: Selection) -> String {
        let (cols, _) = self.size();
        let (start, end) = selection.ordered();
        let mut text = String::new();
        for row in start.0..=end.0 {
            let (first, width) = selection.columns(row, cols).unwrap_or((0, 0));
            let (line, wrapped) = self.row_text(row, first, width);
            text.push_str(line.trim_end());
            if row < end.0 && !wrapped {
                text.push('\n');
            }
        }
        text
    }

    /// Unstyled columns of a transcript row, and whether the row wraps onto the next.
    fn row_text(&mut self, at: usize, first_col: usize, width: usize) -> (String, bool) {
        let scrollback = self.scrollback_len();
        let offset = scrollback.saturating_sub(at);
        let row = at - (scrollback - offset);
        let screen = self.parser.screen_mut();
        screen.set_scrollback(offset);
        let found = (row as u16) < screen.size().0;
        let line = screen
            .rows(first_col as u16, width as u16)
            .nth(row)
            .unwrap_or_default();
        let wrapped = found && screen.row_wrapped(row as u16);
        screen.set_scrollback(0);
        (line, wrapped)
    }

    /// The last screen row holding output (or the cursor, once it has moved along its row).
    fn content_bottom(&self) -> usize {
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        let (cursor_row, cursor_col) = screen.cursor_position();
        let last_text = screen
            .rows(0, cols)
            .take(rows as usize)
            .enumerate()
            .filter(|(_, text)| !text.trim_end().is_empty())
            .map(|(row, _)| row)
            .last();
        let cursor = (cursor_col > 0).then_some(cursor_row as usize);
        match (last_text, cursor) {
            (Some(a), Some(b)) => a.max(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => 0,
        }
    }

    fn scrollback_len(&mut self) -> usize {
        let screen = self.parser.screen_mut();
        screen.set_scrollback(usize::MAX);
        let len = screen.scrollback();
        screen.set_scrollback(0);
        len
    }

    /// The transcript's length: every scrollback row and the screen's rows down to its output.
    fn end(&mut self) -> usize {
        let bottom = self.content_bottom();
        let empty = bottom == 0 && {
            let screen = self.parser.screen();
            let (_, cols) = screen.size();
            screen.cursor_position() == (0, 0)
                && screen
                    .rows(0, cols)
                    .next()
                    .is_none_or(|row| row.trim_end().is_empty())
        };
        self.scrollback_len() + if empty { 0 } else { bottom + 1 }
    }

    /// Transcript rows `start..end`, formatted.
    fn rows(&mut self, start: usize, end: usize) -> Vec<Vec<u8>> {
        let scrollback = self.scrollback_len();
        let (rows, cols) = self.parser.screen().size();
        let mut out = Vec::new();
        let mut at = start;
        while at < end {
            let offset = scrollback.saturating_sub(at);
            let screen = self.parser.screen_mut();
            screen.set_scrollback(offset);
            // With the view `offset` rows up, screen row 0 is transcript row scrollback - offset.
            let first = at - (scrollback - offset);
            let take = (end - at).min(rows as usize - first);
            out.extend(screen.rows_formatted(0, cols).skip(first).take(take));
            at += take;
            screen.set_scrollback(0);
            if take == 0 {
                break;
            }
        }
        out
    }

    /// The whole transcript, for the normal screen when the session ends.
    fn transcript(&mut self) -> Vec<u8> {
        if self.parser.screen().alternate_screen() {
            self.parser.process(b"\x1b[?1049l");
        }
        let end = self.end();
        let mut out = Vec::new();
        for row in self.rows(0, end) {
            out.extend_from_slice(&row);
            out.extend_from_slice(b"\x1b[0m\r\n");
        }
        out
    }

    /// One frame with no header bar.
    #[cfg(test)]
    fn frame(&mut self, pane: &[String]) -> Vec<u8> {
        self.frame_with(&[], pane, &[])
    }

    /// One frame: the header bar, the transcript's rows down to the pane with the task list
    /// on their right, the pill when scrolled up, the pane. Every row is drawn on black.
    fn frame_with(&mut self, header: &[String], pane: &[String], tasks: &[String]) -> Vec<u8> {
        let (cols, lines) = self.size();
        let mut out = b"\x1b[?2026h\x1b[?25l".to_vec();
        if self.parser.screen().alternate_screen() {
            // A full-screen program: its screen as is, with no header over it.
            self.top = 0;
            let screen = self.parser.screen();
            for (row, text) in screen.rows_formatted(0, cols as u16).enumerate() {
                out.extend(format!("\x1b[{};1H\x1b[0m{BAR}\x1b[2K", row + 1).into_bytes());
                out.extend_from_slice(&on_black(&text));
            }
            let (row, col) = screen.cursor_position();
            out.extend(format!("\x1b[0m\x1b[{};{}H", row + 1, col + 1).into_bytes());
            if !screen.hide_cursor() {
                out.extend_from_slice(b"\x1b[?25h");
            }
            out.extend_from_slice(b"\x1b[?2026l");
            return out;
        }

        let pane: Vec<String> = pane
            .iter()
            .take(lines.saturating_sub(1))
            .map(|line| console::truncate_str(line, cols.saturating_sub(1), "").into_owned())
            .collect();
        // The header takes the top rows only while at least one transcript row remains.
        let top = header.len().min(lines.saturating_sub(pane.len() + 1));
        self.top = top;
        for (index, line) in header.iter().take(top).enumerate() {
            // Like the pane's rows, never into the last column: a row written there leaves the
            // terminal waiting to wrap, and some wrap at once and carry the rest onto the next row.
            out.extend(format!("\x1b[{};1H{BAR}\x1b[2K", index + 1).into_bytes());
            out.extend(
                on_bar(&console::truncate_str(line, cols.saturating_sub(1), "")).into_bytes(),
            );
        }
        // Below the header, rows are numbered as if it were not there; `place` puts them on
        // the screen (1-based).
        let place = |row: usize| row + top + 1;
        let lines = lines - top;
        let rows = lines - pane.len();
        let end = self.end();
        if self.scroll_up > 0 {
            // A scrolled view stays on the rows it shows while output arrives.
            self.scroll_up += end.saturating_sub(self.last_end);
        }
        self.last_end = end;
        self.transcript_rows = rows;
        self.scroll_up = self.scroll_up.min(end.saturating_sub(rows));
        let view_end = end - self.scroll_up;
        let view_start = view_end.saturating_sub(rows);
        self.view_start = view_start;
        let shown = self.rows(view_start, view_end);
        for row in 0..rows {
            out.extend(format!("\x1b[{};1H\x1b[0m{BAR}\x1b[2K", place(row)).into_bytes());
            let text = shown.get(row).map_or(&[][..], Vec::as_slice);
            out.extend_from_slice(&on_black(text));
        }
        if let Some(selection) = self.selection {
            for at in view_start..view_end {
                let Some((first, width)) = selection.columns(at, cols) else {
                    continue;
                };
                let (text, _) = self.row_text(at, first, width);
                out.extend(
                    format!(
                        "\x1b[{};{}H\x1b[0m{BAR}\x1b[7m{}\x1b[0m",
                        place(at - view_start),
                        first + 1,
                        text.trim_end()
                    )
                    .into_bytes(),
                );
            }
        }
        if let Some((sel_at, ref sel_id)) = self.selected_tool.clone() {
            let actual_at = if self.tool_rows.get(&sel_at) == Some(sel_id) {
                Some(sel_at)
            } else {
                self.tool_rows
                    .iter()
                    .filter(|(_, id)| *id == sel_id)
                    .map(|(r, _)| *r)
                    .max()
            };
            if let Some(at) = actual_at.filter(|at| (view_start..view_end).contains(at)) {
                let row = at - view_start;
                let (text, _) = self.row_text(at, 0, cols);
                out.extend(format!("\x1b[{};1H\x1b[0m{BAR}\x1b[2K", place(row)).into_bytes());
                out.extend(on_bar(&format!("{SELECTED_TOOL}{}", text.trim_end())).into_bytes());
            }
        }
        out.extend(task_column(tasks, cols, rows, place));
        if self.scroll_up > 0 && rows > 0 {
            let (start, _) = pill_columns(cols);
            out.extend(
                format!(
                    "\x1b[{};{}H\x1b[0m\x1b[7m{PILL}\x1b[0m",
                    place(rows - 1),
                    start + 1
                )
                .into_bytes(),
            );
        }
        for (index, line) in pane.iter().enumerate() {
            out.extend(format!("\x1b[{};1H{BAR}\x1b[2K", place(rows + index)).into_bytes());
            out.extend(on_bar(line).into_bytes());
        }
        out.extend_from_slice(b"\x1b[0m");
        // While a question in the transcript waits for an answer, the cursor is its.
        let screen = self.parser.screen();
        let (row, col) = screen.cursor_position();
        let transcript_row = self.scrollback_len() + row as usize;
        if (self.question || pane.is_empty())
            && !self.parser.screen().hide_cursor()
            && (view_start..view_end).contains(&transcript_row)
        {
            out.extend(
                format!(
                    "\x1b[{};{}H\x1b[?25h",
                    place(transcript_row - view_start),
                    col + 1
                )
                .into_bytes(),
            );
        }
        out.extend_from_slice(b"\x1b[?2026l");
        out
    }
}

/// Ctrl+C as the kitty keyboard protocol reports a press or repeat: `CSI 99 ; 5 u`, with an
/// optional `:1`/`:2` event type and other modifier bits (Caps Lock, Num Lock) set.
fn is_kitty_ctrl_c(sequence: &[u8]) -> bool {
    let Some(body) = sequence
        .strip_prefix(b"\x1b[")
        .and_then(|rest| rest.strip_suffix(b"u"))
    else {
        return false;
    };
    let text = String::from_utf8_lossy(body);
    let mut fields = text.split(';');
    let code = fields
        .next()
        .and_then(|f| f.split(':').next()?.parse::<u32>().ok());
    let mut modifier = fields.next().unwrap_or("1").split(':');
    let mods = modifier
        .next()
        .and_then(|m| m.parse::<u32>().ok())
        .unwrap_or(1);
    let event = modifier.next().unwrap_or("1");
    let bits = mods.saturating_sub(1);
    code == Some(99) && bits & 4 != 0 && bits & !(4 | 64 | 128) == 0 && event != "3"
}

fn is_kitty_release(sequence: &[u8]) -> bool {
    sequence.starts_with(b"\x1b[") && sequence.ends_with(b":3u")
}

fn parse_kitty_key(sequence: &[u8]) -> Option<(u32, u32)> {
    let body = sequence.strip_prefix(b"\x1b[")?.strip_suffix(b"u")?;
    let text = std::str::from_utf8(body).ok()?;
    let mut fields = text.split(';');
    let code = fields.next()?.split(':').next()?.parse::<u32>().ok()?;
    let mut modifier = fields.next().unwrap_or("1").split(':');
    let mods = modifier.next()?.parse::<u32>().ok().unwrap_or(1);
    if modifier.next() == Some("3") {
        return None;
    }
    Some((code, mods.saturating_sub(1) & !(64 | 128)))
}

fn is_shift_up_sequence(sequence: &[u8]) -> bool {
    matches!(sequence, b"\x1b[1;2A" | b"\x1b[1;2:1A" | b"\x1b[1;2:2A")
        || matches!(parse_kitty_key(sequence), Some((57352, 1)))
}

fn is_up_sequence(sequence: &[u8]) -> bool {
    matches!(sequence, b"\x1b[A" | b"\x1bOA")
        || matches!(parse_kitty_key(sequence), Some((57352, 0)))
}

fn is_down_sequence(sequence: &[u8]) -> bool {
    matches!(
        sequence,
        b"\x1b[B" | b"\x1bOB" | b"\x1b[1;2B" | b"\x1b[1;2:1B" | b"\x1b[1;2:2B"
    ) || matches!(parse_kitty_key(sequence), Some((57353, 0 | 1)))
}

fn is_kitty_escape(sequence: &[u8]) -> bool {
    matches!(parse_kitty_key(sequence), Some((27, 0)))
}

fn is_kitty_plain_enter(sequence: &[u8]) -> bool {
    matches!(parse_kitty_key(sequence), Some((13 | 57414, 0)))
}

/// The pill's first and last column (0-based), centered.
fn pill_columns(cols: usize) -> (usize, usize) {
    let width = console::measure_text_width(PILL);
    let start = cols.saturating_sub(width) / 2;
    (start, start + width - 1)
}

/// The length of the escape sequence at the start of `bytes`, `None` while it is incomplete.
fn sequence_len(bytes: &[u8]) -> Option<usize> {
    match bytes.get(1)? {
        b'[' => bytes[2..]
            .iter()
            .position(|b| (0x40..=0x7e).contains(b))
            .map(|offset| offset + 3),
        b'O' => bytes.get(2).map(|_| 3),
        _ => Some(2),
    }
}

/// An SGR mouse report: (button, col, row, pressed), 0-based.
fn sgr_mouse(sequence: &[u8]) -> Option<(u16, u16, u16, bool)> {
    let body = sequence.strip_prefix(b"\x1b[<")?;
    let (last, body) = body.split_last()?;
    if *last != b'M' && *last != b'm' {
        return None;
    }
    let text = std::str::from_utf8(body).ok()?;
    let mut fields = text.split(';').map(|field| field.parse::<u16>().ok());
    let (button, col, row) = (fields.next()??, fields.next()??, fields.next()??);
    Some((
        button,
        col.saturating_sub(1),
        row.saturating_sub(1),
        *last == b'M',
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(frame: &[u8]) -> String {
        console::strip_ansi_codes(&String::from_utf8_lossy(frame)).into_owned()
    }

    /// The frame as a screen of `lines` rows, by replaying it into an emulator.
    fn screen(frame: &[u8], cols: u16, lines: u16) -> Vec<String> {
        let mut parser = vt100::Parser::new(lines, cols, 0);
        parser.process(frame);
        parser
            .screen()
            .rows(0, cols)
            .map(|row| row.trim_end().to_string())
            .collect()
    }

    fn pane() -> Vec<String> {
        vec!["── rule".into(), "› typed".into()]
    }

    /// A paste longer than the session's terminal takes while the session reads nothing: the
    /// relay goes on (it used to spin until the session read, taking no output meanwhile) and
    /// delivers the rest in order.
    #[test]
    fn input_the_session_does_not_read_yet_never_stops_the_relay() {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        let (master, mut slave) = super::super::terminal::test_terminal();
        // SAFETY: settings of this test's own terminal.
        unsafe {
            let mut termios = std::mem::zeroed::<libc::termios>();
            assert_eq!(libc::tcgetattr(slave.as_raw_fd(), &mut termios), 0);
            libc::cfmakeraw(&mut termios);
            assert_eq!(
                libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &termios),
                0
            );
            let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        let pasted: Vec<u8> = (0..64 * 1024u32).map(|n| b'a' + (n % 26) as u8).collect();
        let mut pending = pasted.clone();
        write_ready(master.as_raw_fd(), &mut pending);
        assert!(!pending.is_empty() && pending.len() < pasted.len());

        let mut read = Vec::new();
        let mut buf = [0u8; 4096];
        while read.len() < pasted.len() {
            let count = slave.read(&mut buf).unwrap();
            read.extend_from_slice(&buf[..count]);
            write_ready(master.as_raw_fd(), &mut pending);
        }
        assert_eq!(read, pasted);
        assert!(pending.is_empty());
    }

    fn feed(generation: u64, text: &str) -> ChildFeed {
        ChildFeed {
            generation,
            source: text.into(),
            transcript: Arc::new(crlf(text)),
            painter: Arc::new(|_, _| Vec::new()),
            header: None,
            tasks: Vec::new(),
        }
    }

    #[test]
    fn a_child_is_drawn_like_the_session_with_its_own_pane() {
        let mut child = ChildView::new((40, 6));
        assert!(child.update(&feed(0, "› task\nreply\n")));
        let rows = screen(&child.view.frame(&pane()), 40, 6);
        assert_eq!(rows, ["› task", "reply", "", "", "── rule", "› typed"]);
        assert!(!child.update(&feed(0, "› task\nreply\n")));
    }

    #[test]
    fn a_child_that_grew_keeps_a_scrolled_view_on_its_rows() {
        let text: String = (0..30).map(|i| format!("line {i}\n")).collect();
        let mut child = ChildView::new((60, 8));
        child.update(&feed(0, &text));
        child.view.frame(&pane());
        child.view.input(b"\x1b[<64;1;1M", Instant::now());
        let before = screen(&child.view.frame(&pane()), 60, 8);

        child.update(&feed(1, &format!("{text}line 30\nline 31\n")));
        assert_eq!(screen(&child.view.frame(&pane()), 60, 8)[0], before[0]);

        // A transcript that changed rather than grew is drawn afresh.
        child.view.follow();
        child.update(&feed(2, "other\n"));
        let rows = screen(&child.view.frame(&pane()), 60, 8);
        assert_eq!(rows[0], "other");
    }

    fn clickable_view() -> (View, Vec<String>) {
        let mut view = View::new(60, 8);
        view.output(
            b"intro\r\n\x1b]7799;kory-pane;tool;call-1\x07\x1b[2m  \xe2\x96\xb8 Read file\x1b[0m\r\nafter\r\n",
        );
        let pane = vec![
            "── rule".to_string(),
            "\x1b[2m  child row\x1b[0m".to_string(),
        ];
        view.frame(&pane);
        (view, pane)
    }

    #[test]
    fn a_click_on_a_tool_call_line_selects_text_and_opens_nothing() {
        let (mut view, pane) = clickable_view();
        let input = view.input(b"\x1b[<0;5;2M\x1b[<32;9;2M\x1b[<0;9;2m", Instant::now());
        assert!(input.activate.is_none() && input.forward.is_empty());
        assert!(view.selection.is_some());
        let frame = String::from_utf8_lossy(&view.frame(&pane)).into_owned();
        assert!(frame.contains("\x1b[7m"), "{frame:?}");
    }

    #[test]
    fn a_click_on_a_child_row_opens_nothing() {
        let (mut view, pane) = clickable_view();
        let frame = view.frame(&pane);
        assert!(!String::from_utf8_lossy(&frame).contains("kory-pane"));
        assert_eq!(screen(&frame, 60, 8)[7], "  child row");
        let input = view.input(b"\x1b[<0;4;8M\x1b[<0;4;8m", Instant::now());
        assert!(input.activate.is_none() && input.forward.is_empty());
    }

    #[test]
    fn the_header_bar_sits_above_the_transcript_on_black_and_takes_no_clicks() {
        let (mut view, pane) = clickable_view();
        let header = vec!["● 2 claude".to_string(), "────".to_string()];
        let frame = view.frame_with(&header, &pane, &[]);
        let rows = screen(&frame, 60, 8);
        assert_eq!(&rows[..3], ["● 2 claude", "────", "intro"]);
        assert_eq!(rows[7], "  child row");
        let text = String::from_utf8_lossy(&frame).into_owned();
        assert!(text.contains(&on_bar("● 2 claude")) && text.contains(&on_bar("────")));

        // A press on the bar starts no selection.
        let input = view.input(b"\x1b[<0;5;1M", Instant::now());
        assert!(input.activate.is_none() && view.selection.is_none());
    }

    #[test]
    fn the_task_list_sits_on_the_right_of_the_transcript() {
        let mut view = View::new(90, 8);
        view.output(b"history line\r\n");
        let tasks = vec![
            "Tasks 1/2".to_string(),
            "● Read".to_string(),
            "◐ Fix".to_string(),
        ];
        let rows = screen(&view.frame_with(&[], &pane(), &tasks), 90, 8);
        assert!(rows[0].starts_with("history line"), "{rows:?}");
        assert!(rows[0].ends_with("│ Tasks 1/2"), "{rows:?}");
        assert!(rows[2].trim_start().starts_with("│ ◐ Fix"), "{rows:?}");
        // The pane stays the full width below it, and a narrow terminal shows no column.
        assert_eq!(rows[6], "── rule");
        let narrow = screen(&View::new(40, 8).frame_with(&[], &pane(), &tasks), 40, 8);
        assert!(
            !narrow.iter().any(|row| row.contains("Tasks")),
            "{narrow:?}"
        );
    }

    #[test]
    fn a_row_stays_black_through_every_reset_but_keeps_its_own_backgrounds() {
        let row =
            b"a\x1b[0mb\x1b[mc\x1b[49md\x1b[1;38;5;0me\x1b[48;5;4mf\x1b[0;48;2;1;2;3mg\x1b[0;31mh";
        let mut terminal = vt100::Parser::new(2, 8, 0);
        terminal.process(&on_black(row));
        assert_eq!(terminal.screen().contents(), "abcdefgh");
        for col in [0, 1, 2, 3, 4, 7] {
            assert_eq!(
                terminal.screen().cell(0, col).unwrap().bgcolor(),
                vt100::Color::Rgb(0, 0, 0)
            );
        }
        assert_eq!(
            terminal.screen().cell(0, 5).unwrap().bgcolor(),
            vt100::Color::Idx(4)
        );
        assert_eq!(
            terminal.screen().cell(0, 6).unwrap().bgcolor(),
            vt100::Color::Rgb(1, 2, 3)
        );
    }

    #[test]
    fn full_width_transcript_and_alternate_screen_rows_keep_the_last_cell() {
        for alternate in [false, true] {
            let mut view = View::new(8, 4);
            if alternate {
                view.output(b"\x1b[?1049h");
            }
            view.output(b"12345678\r\nABCDEFGH");
            let rows = screen(&view.frame(&[]), 8, 4);
            assert_eq!(rows.get(..2).unwrap(), ["12345678", "ABCDEFGH"]);
        }
    }

    #[test]
    fn the_whole_screen_is_drawn_on_black() {
        let (mut view, pane) = clickable_view();
        let header = vec!["● claude".to_string(), "────".to_string()];
        let frame = String::from_utf8_lossy(&view.frame_with(&header, &pane, &[])).into_owned();
        // Every row the frame positions (header, transcript, pane) is cleared in black, and the
        // transcript's own resets cannot bring back the terminal's background.
        for row in 1..=8 {
            let clear = format!("\x1b[{row};1H");
            let at = frame
                .find(&clear)
                .unwrap_or_else(|| panic!("row {row} not drawn"));
            let next = frame.get(at + clear.len()..).unwrap();
            assert!(
                next.starts_with(&format!("{BAR}\x1b[2K"))
                    || next.starts_with(&format!("\x1b[0m{BAR}\x1b[2K")),
                "row {row}: {next:?}"
            );
        }
    }

    #[test]
    fn bare_line_feeds_return_the_carriage_so_the_transcript_never_staircases() {
        // Written while something had the session's terminal in raw output mode (OPOST off).
        let mut view = View::new(60, 8);
        view.output(
            b"\xe2\x96\xb8 router-acp \xc2\xb7 resumed\n\xe2\x96\xb8 planner \xe2\x86\x92 opus\n",
        );
        // A line feed at the start of a chunk, after a chunk that ended mid-line.
        view.output(b"tail");
        view.output(b"\nnext\r\n");
        let rows = screen(&view.frame(&[]), 60, 8);
        assert_eq!(
            &rows[..4],
            ["▸ router-acp · resumed", "▸ planner → opus", "tail", "next"]
        );
        let log = String::from_utf8_lossy(&view.log).into_owned();
        assert_eq!(log.matches("\r\n").count(), 4, "{log:?}");
        assert!(
            !log.contains("\r\r\n"),
            "an existing CRLF is left alone: {log:?}"
        );

        // A full-screen program keeps its bare line feeds: there LF means "down one row".
        let mut full = View::new(20, 6);
        full.output(b"\x1b[?1049h\x1b[1;5Habc\ndef");
        let screen = full.parser.screen();
        let at = |col| screen.cell(1, col).map(|cell| cell.contents().to_string());
        assert_eq!(at(7).as_deref(), Some("d"), "the bare LF kept the column");
        assert_eq!(
            at(0).as_deref(),
            Some(""),
            "and did not return to the first one"
        );
    }

    #[test]
    fn the_transcript_starts_exactly_the_header_height_down_and_keeps_its_rows() {
        let banner: String = (0..30).map(|i| format!("  ▄▀ banner {i}\r\n")).collect();
        let mut plain = View::new(60, 12);
        plain.output(banner.as_bytes());
        let mut headed = View::new(60, 12);
        headed.output(banner.as_bytes());
        // Full-width header rows, as an account bar on a narrow terminal could produce.
        let header = vec!["●".repeat(60), "─".repeat(60)];
        let without = screen(&plain.frame(&pane()), 60, 12);
        let frame = headed.frame_with(&header, &pane(), &[]);
        let with = screen(&frame, 60, 12);
        assert_eq!(
            headed.top,
            header.len(),
            "the transcript's top offset is the header height"
        );
        // The transcript is bottom-aligned in both: below the header the rows are the same.
        assert_eq!(&with[2..10], &without[2..10]);
        assert_eq!(&with[10..], &without[10..], "the pane stays at the bottom");
        // Neither header row is drawn into the last column, so nothing wraps.
        assert_eq!(with[0].chars().count(), 59);
        assert_eq!(with[1].chars().count(), 59);
        // A full-screen program draws over the whole screen with no offset.
        headed.output(b"\x1b[?1049h");
        headed.frame_with(&header, &pane(), &[]);
        assert_eq!(headed.top, 0);
    }

    #[test]
    fn tool_call_marks_follow_their_lines_through_a_resize() {
        let (mut view, pane) = clickable_view();
        view.resize((30, 8));
        view.frame(&pane);
        view.input(b"\x1b[1;2A", Instant::now());
        let input = view.input(b"\r", Instant::now());
        assert_eq!(input.activate, Some(Target::ToolCall("call-1".into())));
    }

    #[test]
    fn captured_line_ends_get_their_carriage_return_once() {
        assert_eq!(crlf("a\nb\r\nc"), b"a\r\nb\r\nc");
    }

    #[test]
    fn the_pane_is_pinned_under_the_transcripts_last_rows() {
        let mut view = View::new(40, 6);
        view.output(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\n");
        let rows = screen(&view.frame(&pane()), 40, 6);
        assert_eq!(rows, ["two", "three", "four", "five", "── rule", "› typed"]);
    }

    #[test]
    fn a_short_transcript_starts_at_the_top() {
        let mut view = View::new(40, 6);
        view.output(b"only\r\n");
        let rows = screen(&view.frame(&pane()), 40, 6);
        assert_eq!(rows, ["only", "", "", "", "── rule", "› typed"]);
    }

    #[test]
    fn the_pane_never_enters_the_transcript() {
        let mut view = View::new(40, 6);
        for i in 0..20 {
            view.output(format!("line {i}\r\n").as_bytes());
            view.frame(&pane());
        }
        let transcript = plain(&view.transcript());
        assert!(!transcript.contains("typed"), "{transcript}");
        assert!(transcript.starts_with("line 0\r\n") && transcript.ends_with("line 19\r\n"));
    }

    #[test]
    fn scrolling_up_keeps_the_view_on_its_rows_and_shows_the_pill() {
        let mut view = View::new(60, 8);
        for i in 0..30 {
            view.output(format!("line {i}\r\n").as_bytes());
        }
        view.frame(&pane());
        let input = view.input(b"\x1b[<64;1;1M", Instant::now());
        assert!(input.scrolled && input.forward.is_empty());
        let rows = screen(&view.frame(&pane()), 60, 8);
        assert_eq!(rows[0], "line 21");
        assert!(rows[5].contains("Jump to bottom (click) ↓"), "{rows:?}");

        view.output(b"line 30\r\nline 31\r\n");
        let rows = screen(&view.frame(&pane()), 60, 8);
        assert_eq!(
            rows[0], "line 21",
            "new output does not move a scrolled view"
        );

        let (start, _) = pill_columns(60);
        let click = format!("\x1b[<0;{};6M", start + 2);
        assert!(view.input(click.as_bytes(), Instant::now()).scrolled);
        let rows = screen(&view.frame(&pane()), 60, 8);
        assert_eq!(rows[5], "line 31", "the pill jumps to the live end");
    }

    #[test]
    fn typing_returns_to_the_live_end_and_reaches_the_session() {
        let mut view = View::new(60, 8);
        for i in 0..30 {
            view.output(format!("line {i}\r\n").as_bytes());
        }
        view.frame(&pane());
        view.input(b"\x1b[5~", Instant::now());
        assert!(view.scroll_up > 0);
        let input = view.input(b"x\x1b[A", Instant::now());
        assert_eq!(input.forward, b"x\x1b[A");
        assert_eq!(view.scroll_up, 0);
    }

    #[test]
    fn dragging_highlights_and_copies_the_text_through_the_terminal() {
        let mut view = View::new(40, 8);
        view.output(b"first line\r\nsecond line\r\nthird\r\n");
        view.frame(&pane());
        assert!(!view.input(b"\x1b[<0;3;1M", Instant::now()).scrolled);
        let drag = view.input(b"\x1b[<32;4;2M", Instant::now());
        assert!(drag.scrolled && drag.forward.is_empty());
        let frame = view.frame(&pane());
        assert!(
            String::from_utf8_lossy(&frame).contains("\x1b[7mrst line"),
            "the selection is highlighted"
        );
        assert!(view.input(b"\x1b[<0;4;2m", Instant::now()).scrolled);
        let copied = BASE64_STANDARD.encode("rst line\nseco");
        assert!(
            String::from_utf8_lossy(&view.take_clipboard(|text| {
                assert_eq!(text, "rst line\nseco");
            }))
            .contains(&format!("]52;c;{copied}\x07")),
            "the text reaches both clipboard paths"
        );
        assert!(view.selection.is_some(), "it stays highlighted");
        assert!(view.input(b"x", Instant::now()).scrolled);
        assert!(view.selection.is_none(), "typing drops it");
    }

    #[test]
    fn a_click_copies_nothing_and_a_wrapped_line_copies_as_one() {
        let mut view = View::new(10, 8);
        view.output(b"abcdefghijklmn\r\nnext\r\n");
        view.frame(&pane());
        view.input(b"\x1b[<0;1;1M\x1b[<0;1;1m", Instant::now());
        assert!(view.selection.is_none());
        assert!(view
            .take_clipboard(|_| panic!("a click must not copy"))
            .is_empty());
        view.input(b"\x1b[<0;1;1M\x1b[<32;2;3M\x1b[<0;2;3m", Instant::now());
        let copied = BASE64_STANDARD.encode("abcdefghijklmn\nne");
        assert!(String::from_utf8_lossy(&view.take_clipboard(|text| {
            assert_eq!(text, "abcdefghijklmn\nne");
        }))
        .contains(&copied));
    }

    #[test]
    fn right_click_copies_the_selection_once_and_clears_its_highlight() {
        let mut view = View::new(40, 6);
        for i in 0..12 {
            view.output(format!("line {i}\r\n").as_bytes());
        }
        view.frame(&pane());
        view.input(b"\x1b[5~", Instant::now());
        view.frame(&pane());
        let before = screen(&view.frame(&pane()), 40, 6);
        // Select backwards, then right-click elsewhere (over the pane).
        view.input(b"\x1b[<0;4;3M\x1b[<32;1;2M\x1b[<0;1;2m", Instant::now());
        view.take_clipboard(|_| {});
        let mut terminal = vt100::Parser::new(6, 40, 0);
        terminal.process(&view.frame(&pane()));
        assert!(terminal.screen().cell(1, 0).unwrap().inverse());
        let input = view.input(b"\x1b[<2;30;6M", Instant::now());
        assert!(input.scrolled && input.forward.is_empty() && input.activate.is_none());
        let mut local_copy = String::new();
        let copied = view.take_clipboard(|text| local_copy = text.to_owned());
        assert_eq!(local_copy, "line 7\nline");
        assert_eq!(
            copied,
            format!("\x1b]52;c;{}\x07", BASE64_STANDARD.encode(&local_copy)).as_bytes()
        );
        let frame = view.frame(&pane());
        terminal.process(&frame);
        assert!(!terminal.screen().cell(1, 0).unwrap().inverse());
        assert_eq!(
            screen(&frame, 40, 6),
            before,
            "copying does not jump to the bottom"
        );

        let input = view.input(b"\x1b[<2;30;6m\x1b[<2;1;1M", Instant::now());
        assert!(!input.scrolled && input.forward.is_empty() && input.activate.is_none());
        assert!(view
            .take_clipboard(|_| panic!("release or an empty selection must not copy"))
            .is_empty());
    }

    #[test]
    fn a_kitty_encoded_ctrl_c_is_an_interrupt() {
        let mut view = View::new(40, 6);
        let input = view.input(
            b"\x1b[99;5u\x1b[99;5:1u\x1b[99;69u\x1b[99;5:3u",
            Instant::now(),
        );
        assert_eq!(
            input.interrupt, 3,
            "press, explicit press and Caps Lock held"
        );
        assert_eq!(
            input.interrupts[0], b"\x1b[99;5u",
            "kept for a session reading keys"
        );
        assert!(
            input.forward.is_empty(),
            "the release means nothing: {:?}",
            input.forward
        );
        assert!(!is_kitty_ctrl_c(b"\x1b[99;7u"), "Ctrl+Alt+C is another key");
        assert!(!is_kitty_ctrl_c(b"\x1b[99u"), "a plain c");
    }

    #[test]
    fn kitty_keyboard_push_and_pop_reach_the_real_terminal() {
        let mut view = View::new(40, 6);
        view.output(b"\x1b[>1u");
        view.output(b"\x1b[<u");
        assert_eq!(
            String::from_utf8(view.forwarded()).unwrap(),
            "\x1b[>1u\x1b[<u"
        );
    }

    #[test]
    fn ctrl_c_and_split_sequences() {
        let mut view = View::new(40, 6);
        let now = Instant::now();
        let input = view.input(b"a\x03\x1b[", now);
        assert_eq!(input.interrupt, 1);
        assert_eq!(input.forward, b"a");
        assert!(view.holding_input());
        let input = view.input(b"B", now);
        assert_eq!(input.forward, b"\x1b[B");
        view.input(b"\x1b", now);
        let input = view.input(b"", now + HELD_INPUT);
        assert_eq!(
            input.forward, b"\x1b",
            "a lone Escape goes through once input pauses"
        );
    }

    #[test]
    fn a_full_screen_program_gets_the_screen_and_the_mouse() {
        let mut view = View::new(40, 6);
        view.output(b"transcript\r\n\x1b[?1049h\x1b[?1000h\x1b[?1006h\x1b[Hview");
        let rows = screen(&view.frame(&pane()), 40, 6);
        assert_eq!(rows[0], "view");
        assert!(!rows.iter().any(|row| row.contains("typed")));
        assert_eq!(
            view.input(b"\x1b[<0;3;2M", Instant::now()).forward,
            b"\x1b[<0;3;2M"
        );
        view.output(b"\x1b[?1049l");
        let rows = screen(&view.frame(&pane()), 40, 6);
        assert_eq!(rows[0], "transcript");
    }

    #[test]
    fn titles_progress_and_keyboard_modes_reach_the_real_terminal() {
        let mut view = View::new(40, 6);
        view.output(b"\x1b]2;kory\x07\x1b]9;4;1;50\x07\x1b[>1u\x1b[?2004h");
        let forwarded = String::from_utf8(view.forwarded()).unwrap();
        assert!(forwarded.contains("\x1b]2;kory\x07"), "{forwarded:?}");
        assert!(forwarded.contains("\x1b]9;4;1;50\x07"), "{forwarded:?}");
        assert!(forwarded.contains("\x1b[>1u"), "{forwarded:?}");
        assert!(forwarded.ends_with("\x1b[?2004h"), "{forwarded:?}");
    }

    #[test]
    fn a_question_takes_the_cursor() {
        let mut view = View::new(40, 6);
        view.output(format!("{SUSPEND}Allow? ").as_bytes());
        let frame = String::from_utf8_lossy(&view.frame(&pane())).into_owned();
        assert!(
            frame.ends_with("\x1b[1;8H\x1b[?25h\x1b[?2026l"),
            "{frame:?}"
        );
        view.output(RESUME.as_bytes());
        let frame = String::from_utf8_lossy(&view.frame(&pane())).into_owned();
        assert!(!frame.contains("\x1b[?25h"), "{frame:?}");
    }

    /// Switching to a narrower monitor and back must not cut lines for good, and the narrow
    /// screen wraps them instead of cutting them.
    #[test]
    fn a_narrower_terminal_rewraps_and_a_wider_one_restores() {
        let mut view = View::new(40, 8);
        view.output(b"0123456789abcdefghijklmnopqrstuvwxyzABCD\r\n");
        view.resize((20, 8));
        let rows = screen(&view.frame(&[]), 20, 8);
        assert_eq!(&rows[..2], ["0123456789abcdefghij", "klmnopqrstuvwxyzABCD"]);
        view.resize((40, 8));
        let rows = screen(&view.frame(&[]), 40, 8);
        assert_eq!(rows[0], "0123456789abcdefghijklmnopqrstuvwxyzABCD");
    }

    #[test]
    fn a_shorter_terminal_keeps_the_newest_output() {
        let mut view = View::new(40, 10);
        for i in 0..8 {
            view.output(format!("line {i}\r\n").as_bytes());
        }
        view.resize((40, 5));
        let rows = screen(&view.frame(&[]), 40, 5);
        assert_eq!(rows[rows.len() - 1], "line 7", "{rows:?}");
        let transcript = plain(&view.transcript());
        assert!(transcript.starts_with("line 0\r\n"), "{transcript}");
    }

    #[test]
    fn clear_marker_resets_transcript_and_preserves_following_bytes() {
        let mut view = View::new(60, 8);
        view.output(b"old splash line 1\r\nold splash line 2\r\n");
        view.output(format!("{CLEAR}fresh header line\r\n").as_bytes());
        let transcript = plain(&view.transcript());
        assert!(!transcript.contains("old splash"), "{transcript:?}");
        assert!(transcript.contains("fresh header line"), "{transcript:?}");
    }

    #[test]
    fn clearing_the_transcript_preserves_paste_mode_even_in_the_same_read() {
        for already_forwarded in [false, true] {
            let mut view = View::new(60, 8);
            if already_forwarded {
                view.output(b"\x1b[?2004h");
                assert_eq!(view.forwarded(), b"\x1b[?2004h");
            }
            view.output(format!("\x1b[?2004h{CLEAR}fresh prompt").as_bytes());
            assert!(view.parser.screen().bracketed_paste());
            let forwarded = view.forwarded();
            assert_eq!(
                forwarded,
                if already_forwarded {
                    b"".as_slice()
                } else {
                    b"\x1b[?2004h"
                }
            );
            view.output(b"\x1b[?2004l");
            assert_eq!(view.forwarded(), b"\x1b[?2004l");
        }
    }

    #[test]
    fn resizing_after_scrollback_trimming_does_not_disable_paste() {
        let mut view = View::new(60, 8);
        view.output(b"\x1b[?2004h");
        assert_eq!(view.forwarded(), b"\x1b[?2004h");
        view.output(&b"output\r\n".repeat(LOG_LIMIT / 8 + 1));
        assert!(view.log.len() < LOG_LIMIT);
        view.resize((80, 12));
        assert!(view.parser.screen().bracketed_paste());
        assert!(
            view.forwarded().is_empty(),
            "resize must not disable paste on the real terminal"
        );
    }

    #[test]
    fn shift_up_highlights_last_tool_call_in_green_and_arrows_navigate_in_place() {
        let mut view = View::new(60, 10);
        let mark1 = "\x1b]7799;kory-pane;tool;call-1\x07";
        let mark2 = "\x1b]7799;kory-pane;tool;call-2\x07";
        view.output(
            format!(
                "intro\r\n{mark1}🤔 checking build\r\nmiddle\r\n{mark2}🔀 kory · CodingGeneral → opus\r\n"
            )
            .as_bytes(),
        );
        let p = pane();
        view.frame(&p);

        // Plain Up is NOT intercepted before Shift+Up: it goes to the session for input history.
        let plain_up = view.input(b"\x1b[A", Instant::now());
        assert_eq!(plain_up.forward, b"\x1b[A");
        assert!(view.selected_tool.is_none());

        // Shift+Up selects the last tool call right inside the transcript in green.
        let step1 = view.input(b"\x1b[1;2A", Instant::now());
        assert!(step1.forward.is_empty());
        assert_eq!(
            view.selected_tool.as_ref().map(|(_, id)| id.as_str()),
            Some("call-2")
        );
        let painted = String::from_utf8_lossy(&view.frame(&p)).into_owned();
        assert!(
            painted.contains(&on_bar(&format!(
                "{SELECTED_TOOL}🔀 kory · CodingGeneral → opus"
            ))),
            "{painted:?}"
        );

        // Once selected, normal Up moves to the previous tool call without holding Shift.
        let step2 = view.input(b"\x1b[A", Instant::now());
        assert!(step2.forward.is_empty());
        assert_eq!(
            view.selected_tool.as_ref().map(|(_, id)| id.as_str()),
            Some("call-1")
        );

        // Enter on a selected tool call activates it directly.
        let enter = view.input(b"\r", Instant::now());
        assert!(enter.forward.is_empty());
        assert_eq!(enter.activate, Some(Target::ToolCall("call-1".into())));

        // Normal Down moves forward, and Down past the last clears selection back to input.
        view.input(b"\x1b[B", Instant::now());
        assert_eq!(
            view.selected_tool.as_ref().map(|(_, id)| id.as_str()),
            Some("call-2")
        );
        view.input(b"\x1b[B", Instant::now());
        assert!(view.selected_tool.is_none());
    }

    #[test]
    fn copying_rendered_markdown_from_history_copies_raw_markdown() {
        use crate::session::markdown::render_markdown;
        use crate::session::output::Theme;

        let raw = "## Heading\n\nHere is **bold**, *italic*, `code`, and [Rust](https://rust-lang.org).\n\n- first **item**\n- [x] done\n\n> quoted *text*\n\n```rust\nfn main() {}\n```\n";
        let rendered = render_markdown(raw, Theme::Dark, true, true);

        let mut view = View::new(100, 30);
        view.output(rendered.as_bytes());
        view.frame(&pane());

        // What is shown on screen is rendered markdown (no **, *, ##, or ```).
        let shown: Vec<String> = (0..view.end())
            .map(|r| view.row_text(r, 0, 100).0.trim_end().to_string())
            .collect();
        assert_eq!(shown[0], "Heading");
        assert_eq!(
            shown[2],
            "Here is bold, italic, code, and Rust (https://rust-lang.org)."
        );
        assert_eq!(shown[4], "• first item");
        assert_eq!(shown[5], "☑ done");
        assert_eq!(shown[7], "│ quoted text");
        assert_eq!(shown[9], "┌─ rust");
        assert_eq!(shown[10], "│ fn main() {}");
        assert_eq!(shown[11], "└───");

        // Selecting the whole rendered block copies the exact raw markdown.
        let full = view.selected_text(Selection {
            anchor: (0, 0),
            head: (11, 99),
        });
        assert_eq!(full, raw.trim_end());

        // Selecting just the link label copies the markdown link.
        let link_only = view.selected_text(Selection {
            anchor: (2, 32),
            head: (2, 35),
        });
        assert_eq!(link_only, "[Rust](https://rust-lang.org)");

        // Selecting just the URL inside parens copies the bare URL.
        let url_only = view.selected_text(Selection {
            anchor: (2, 38),
            head: (2, 58),
        });
        assert_eq!(url_only, "https://rust-lang.org");

        // Selecting just the inner code line strips the visual `│ ` border.
        let code_only = view.selected_text(Selection {
            anchor: (10, 0),
            head: (10, 30),
        });
        assert_eq!(code_only, "fn main() {}");
    }

    #[test]
    fn raw_markdown_copy_survives_wrapping_and_resize() {
        use crate::session::markdown::render_markdown;
        use crate::session::output::Theme;

        let raw = "Alpha **bold phrase that wraps** omega.\n";
        let rendered = render_markdown(raw, Theme::Dark, true, true);

        let mut view = View::new(80, 10);
        view.output(rendered.as_bytes());
        view.resize((20, 10));
        view.frame(&pane());

        let end_row = view.end().saturating_sub(1);
        assert!(end_row >= 1, "line should wrap at width 20");
        let copied = view.selected_text(Selection {
            anchor: (0, 0),
            head: (end_row, 19),
        });
        assert_eq!(copied, raw.trim_end());
    }

    #[test]
    fn copying_rendered_markdown_table_copies_raw_markdown_table() {
        use crate::session::markdown::render_markdown;
        use crate::session::output::Theme;

        let raw = "| Name | Value |\n| --- | --- |\n| **foo** | `bar` |\n";
        let rendered = render_markdown(raw, Theme::Dark, true, true);

        let mut view = View::new(80, 15);
        view.output(rendered.as_bytes());
        view.frame(&pane());

        let end_row = view.end().saturating_sub(1);
        let copied = view.selected_text(Selection {
            anchor: (0, 0),
            head: (end_row, 79),
        });
        assert_eq!(copied, raw.trim_end());
    }
}
