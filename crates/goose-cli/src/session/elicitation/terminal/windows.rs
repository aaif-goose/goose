use super::console_line::ConsoleLine;
use super::{form_text, is_cancel_key, output};
use crate::session::elicitation::read_line_from;
use console::Term;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::io::{self, BufReader, IsTerminal, Read};
use std::iter::{repeat_n, RepeatN};
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use std::thread;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use winapi::shared::winerror::{
    ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED,
};
use winapi::um::consoleapi::{
    GetConsoleMode, GetNumberOfConsoleInputEvents, ReadConsoleInputW, SetConsoleMode,
};
use winapi::um::fileapi::ReadFile;
use winapi::um::ioapiset::GetOverlappedResult;
use winapi::um::minwinbase::OVERLAPPED;
use winapi::um::namedpipeapi::PeekNamedPipe;
use winapi::um::synchapi::CreateEventW;
use winapi::um::wincon::{
    FlushConsoleInputBuffer, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
    ENABLE_VIRTUAL_TERMINAL_INPUT, INPUT_RECORD, KEY_EVENT, KEY_EVENT_RECORD, LEFT_ALT_PRESSED,
    LEFT_CTRL_PRESSED, RIGHT_ALT_PRESSED, RIGHT_CTRL_PRESSED,
};
use winapi::um::winnt::HANDLE;
use winapi::um::winuser::{
    VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_MENU, VK_RETURN, VK_RIGHT,
    VK_UP,
};

const INPUT_POLL_INTERVAL: Duration = Duration::from_millis(50);

pub(super) enum Input<'a> {
    Console(BorrowedHandle<'a>, u32),
    Pipe(BorrowedHandle<'a>),
}

impl<'a> Input<'a> {
    pub(super) fn new(stdin: &'a io::StdinLock<'_>) -> io::Result<Self> {
        let handle = stdin.as_handle();
        if !handle.is_terminal() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "elicitation requires an interactive terminal",
            ));
        }
        let mut mode = 0;
        if unsafe { GetConsoleMode(raw_handle(handle), &mut mode) } != 0 {
            Ok(Self::Console(handle, mode))
        } else {
            // Rust also recognizes MSYS and Cygwin terminal pipes as stdin terminals.
            Ok(Self::Pipe(handle))
        }
    }
}

fn raw_handle(handle: BorrowedHandle<'_>) -> HANDLE {
    handle.as_raw_handle().cast()
}

pub(super) struct ConsoleInput<'a> {
    handle: BorrowedHandle<'a>,
    original_mode: u32,
    high_surrogate: Option<u16>,
    repeated_keys: Option<RepeatN<KeyEvent>>,
}

impl<'a> ConsoleInput<'a> {
    pub(super) fn enter(handle: BorrowedHandle<'a>, original_mode: u32) -> io::Result<Self> {
        let raw_mode = original_mode
            & !(ENABLE_ECHO_INPUT
                | ENABLE_LINE_INPUT
                | ENABLE_PROCESSED_INPUT
                | ENABLE_VIRTUAL_TERMINAL_INPUT);
        if unsafe { SetConsoleMode(raw_handle(handle), raw_mode) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            handle,
            original_mode,
            high_surrogate: None,
            repeated_keys: None,
        })
    }

    pub(super) fn next_key(&mut self, cancel: &CancellationToken) -> io::Result<Option<KeyEvent>> {
        let handle = raw_handle(self.handle);
        while !cancel.is_cancelled() {
            if let Some(key) = self.repeated_keys.as_mut().and_then(Iterator::next) {
                return Ok((!cancel.is_cancelled() && !is_cancel_key(key)).then_some(key));
            }
            let mut count = 0;
            if unsafe { GetNumberOfConsoleInputEvents(handle, &mut count) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if count == 0 {
                thread::sleep(INPUT_POLL_INTERVAL);
                continue;
            }

            let mut record: INPUT_RECORD = unsafe { std::mem::zeroed() };
            if unsafe { ReadConsoleInputW(handle, &mut record, 1, &mut count) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if count == 0 || record.EventType != KEY_EVENT {
                continue;
            }
            let record = unsafe { record.Event.KeyEvent() };
            self.repeated_keys = decode_keys(record, &mut self.high_surrogate);
        }
        Ok(None)
    }

    pub(super) fn discard(&self) -> io::Result<()> {
        discard_console(self.handle)
    }
}

impl Drop for ConsoleInput<'_> {
    fn drop(&mut self) {
        unsafe { SetConsoleMode(raw_handle(self.handle), self.original_mode) };
    }
}

fn decode_keys(
    record: &KEY_EVENT_RECORD,
    high_surrogate: &mut Option<u16>,
) -> Option<RepeatN<KeyEvent>> {
    let virtual_key = i32::from(record.wVirtualKeyCode);
    let unit = unsafe { *record.uChar.UnicodeChar() };
    // Windows emits an Alt+numpad character when Alt is released.
    if record.bKeyDown == 0 && (virtual_key != VK_MENU || unit == 0) {
        return None;
    }

    let mut modifiers = KeyModifiers::empty();
    if record.dwControlKeyState & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    if record.dwControlKeyState & (LEFT_ALT_PRESSED | RIGHT_ALT_PRESSED) != 0 {
        modifiers |= KeyModifiers::ALT;
    }

    let code = match virtual_key {
        VK_BACK => KeyCode::Backspace,
        VK_DELETE => KeyCode::Delete,
        VK_RETURN => KeyCode::Enter,
        VK_ESCAPE => KeyCode::Esc,
        VK_UP => KeyCode::Up,
        VK_DOWN => KeyCode::Down,
        VK_LEFT => KeyCode::Left,
        VK_RIGHT => KeyCode::Right,
        VK_HOME => KeyCode::Home,
        VK_END => KeyCode::End,
        _ => {
            let ch = decode_char(unit, high_surrogate)?;
            KeyCode::Char(if ch == '\u{3}' { 'c' } else { ch })
        }
    };

    let key = KeyEvent::new(code, modifiers);
    Some(repeat_n(key, usize::from(record.wRepeatCount.max(1))))
}

fn decode_char(unit: u16, high_surrogate: &mut Option<u16>) -> Option<char> {
    if (0xD800..=0xDBFF).contains(&unit) {
        *high_surrogate = Some(unit);
        return None;
    }

    let high = high_surrogate.take();
    if (0xDC00..=0xDFFF).contains(&unit) {
        return char::decode_utf16([high?, unit]).next()?.ok();
    }

    char::from_u32(u32::from(unit)).filter(|&ch| ch != '\0')
}

pub(in crate::session::elicitation) fn read_line(
    cancel: &CancellationToken,
) -> io::Result<Option<String>> {
    let stdin = io::stdin().lock();
    match Input::new(&stdin)? {
        Input::Console(handle, mode) => read_console_line(handle, mode, cancel),
        Input::Pipe(handle) => read_pipe_line(handle, cancel),
    }
}

fn read_console_line(
    handle: BorrowedHandle<'_>,
    mode: u32,
    cancel: &CancellationToken,
) -> io::Result<Option<String>> {
    let term = output();
    let mut input = ConsoleInput::enter(handle, mode)?;
    let mut line = ConsoleLine::default();
    if term.is_term() {
        // A dedicated row keeps wrapped answers from overwriting the field label during edits.
        term.write_str("\r\n")?;
    }
    while let Some(key) = input.next_key(cancel)? {
        if key.code == KeyCode::Enter {
            let answer = line.into_text();
            if term.is_term() {
                term.clear_line()?;
                term.write_str(&format!("{answer}\r\n"))?;
            }
            return Ok(Some(answer.trim().to_string()));
        }
        if line.edit(key) && term.is_term() {
            let width = usize::from(term.size().1.saturating_sub(1));
            let (visible, column) = line.visible_text(width);
            term.clear_line()?;
            term.write_str(visible)?;
            term.write_str("\r")?;
            term.move_cursor_right(column)?;
        }
    }
    Ok(None)
}

fn read_pipe_line(
    handle: BorrowedHandle<'_>,
    cancel: &CancellationToken,
) -> io::Result<Option<String>> {
    // One byte of buffering keeps later lines in the same pipe for the next field or cleanup.
    let mut reader = BufReader::with_capacity(1, PipeInput { handle, cancel });
    read_line_from(&mut reader)
}

pub(super) fn choose_from_pipe(
    handle: BorrowedHandle<'_>,
    term: &Term,
    options: &[&str],
    selected: usize,
    shortcuts: &[char],
    cancel: &CancellationToken,
) -> io::Result<Option<usize>> {
    for (index, option) in options.iter().enumerate() {
        term.write_line(&form_text(
            &format!("{}. {option}", index + 1),
            term.size().1,
        ))?;
    }
    loop {
        term.write_str(&format!("| Choice [{}]: ", selected + 1))?;
        term.flush()?;
        let Some(line) = read_pipe_line(handle, cancel)? else {
            return Ok(None);
        };
        if line.is_empty() {
            return Ok(Some(selected));
        }
        if let Ok(number) = line.parse::<usize>() {
            if (1..=options.len()).contains(&number) {
                return Ok(Some(number - 1));
            }
        }
        if let Some(index) = shortcuts
            .iter()
            .position(|&shortcut| line.eq_ignore_ascii_case(&shortcut.to_string()))
        {
            return Ok(Some(index));
        }
        term.write_line("| Enter a choice number.")?;
    }
}

struct PipeInput<'a> {
    handle: BorrowedHandle<'a>,
    cancel: &'a CancellationToken,
}

impl Read for PipeInput<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while !self.cancel.is_cancelled() {
            match pipe_bytes_available(self.handle)? {
                None => return Ok(0),
                Some(0) => thread::sleep(INPUT_POLL_INTERVAL),
                Some(available) => {
                    let bytes = buffer.len().min(available as usize);
                    return read_pipe(self.handle, &mut buffer[..bytes]);
                }
            }
        }
        Err(io::ErrorKind::Interrupted.into())
    }
}

fn pipe_bytes_available(handle: BorrowedHandle<'_>) -> io::Result<Option<u32>> {
    let mut available = 0;
    if unsafe {
        PeekNamedPipe(
            raw_handle(handle),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    } == 0
    {
        let error = io::Error::last_os_error();
        return if pipe_closed(&error) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    Ok(Some(available))
}

fn read_pipe(handle: BorrowedHandle<'_>, buffer: &mut [u8]) -> io::Result<usize> {
    // MSYS/Cygwin can pass an overlapped stdin pipe to native programs.
    let event = unsafe { CreateEventW(null_mut(), 1, 0, null_mut()) };
    if event.is_null() {
        return Err(io::Error::last_os_error());
    }
    let event = unsafe { OwnedHandle::from_raw_handle(event.cast()) };
    let mut operation: OVERLAPPED = unsafe { std::mem::zeroed() };
    operation.hEvent = raw_handle(event.as_handle());
    let pipe = raw_handle(handle);
    if unsafe {
        ReadFile(
            pipe,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
            null_mut(),
            &mut operation,
        )
    } == 0
    {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
            return if pipe_closed(&error) {
                Ok(0)
            } else {
                Err(error)
            };
        }
    }

    // The read only requests available bytes. Wait for completion before dropping its buffers.
    let mut count = 0;
    if unsafe { GetOverlappedResult(pipe, &mut operation, &mut count, 1) } == 0 {
        let error = io::Error::last_os_error();
        return if pipe_closed(&error) {
            Ok(0)
        } else {
            Err(error)
        };
    }
    Ok(count as usize)
}

fn pipe_closed(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        matches!(
            code as u32,
            ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA
        )
    })
}

pub(in crate::session::elicitation) fn discard_input() -> io::Result<()> {
    let stdin = io::stdin().lock();
    match Input::new(&stdin)? {
        Input::Console(handle, _) => discard_console(handle),
        Input::Pipe(handle) => discard_pipe(handle),
    }
}

fn discard_console(handle: BorrowedHandle<'_>) -> io::Result<()> {
    if unsafe { FlushConsoleInputBuffer(raw_handle(handle)) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn discard_pipe(handle: BorrowedHandle<'_>) -> io::Result<()> {
    let mut remaining = pipe_bytes_available(handle)?.unwrap_or(0) as usize;
    let mut buffer = [0; 1024];
    while remaining > 0 {
        let bytes = remaining.min(buffer.len());
        let count = read_pipe(handle, &mut buffer[..bytes])?;
        if count == 0 {
            break;
        }
        remaining -= count;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_records_preserve_repeated_keys() {
        let mut high_surrogate = None;
        let records = [
            (u16::from(b'A'), u16::from(b'a'), 3),
            (VK_BACK as u16, 0, 2),
            (VK_RETURN as u16, 0, 1),
        ];
        let keys: Vec<_> = records
            .into_iter()
            .flat_map(|(virtual_key, unit, count)| {
                let mut record: KEY_EVENT_RECORD = unsafe { std::mem::zeroed() };
                record.bKeyDown = 1;
                record.wVirtualKeyCode = virtual_key;
                record.wRepeatCount = count;
                unsafe { *record.uChar.UnicodeChar_mut() = unit };
                decode_keys(&record, &mut high_surrogate).unwrap()
            })
            .map(|key| key.code)
            .collect();

        assert_eq!(
            keys,
            [
                KeyCode::Char('a'),
                KeyCode::Char('a'),
                KeyCode::Char('a'),
                KeyCode::Backspace,
                KeyCode::Backspace,
                KeyCode::Enter,
            ]
        );
    }
}
