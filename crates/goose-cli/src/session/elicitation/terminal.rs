use console::Term;
#[cfg(not(windows))]
use crossterm::event::{self, Event, KeyEventKind};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
#[cfg(not(windows))]
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use std::io;
#[cfg(not(windows))]
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[cfg(any(windows, test))]
mod console_line;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::{discard_input, read_line};

#[cfg(not(windows))]
struct RawMode;

#[cfg(not(windows))]
impl RawMode {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        Ok(Self)
    }
}

#[cfg(not(windows))]
impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
    }
}

#[cfg(not(windows))]
fn next_key(cancel: &CancellationToken) -> io::Result<Option<KeyEvent>> {
    while !cancel.is_cancelled() && !input_closed()? {
        match event::poll(Duration::from_millis(50)) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
        if input_closed()? {
            return Ok(None);
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if is_cancel_key(key) {
            return Ok(None);
        }
        if !cancel.is_cancelled() {
            return Ok(Some(key));
        }
    }
    Ok(None)
}

fn is_cancel_key(key: KeyEvent) -> bool {
    key.code == KeyCode::Esc
        || (matches!(key.code, KeyCode::Char('c' | 'C'))
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::ALT))
}

#[cfg(unix)]
pub(super) fn input_closed() -> io::Result<bool> {
    let mut input = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    if unsafe { libc::poll(&mut input, 1, 0) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(input.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0)
}

#[cfg(not(unix))]
pub(super) fn input_closed() -> io::Result<bool> {
    Ok(false)
}

pub(super) fn form_text(text: &str, width: u16) -> String {
    let options = textwrap::Options::new(usize::from(width).max(4))
        .initial_indent("| ")
        .subsequent_indent("| ");
    textwrap::fill(text, options)
}

pub(super) fn output() -> Term {
    let stderr = Term::stderr();
    if stderr.is_term() {
        stderr
    } else {
        Term::stdout()
    }
}

pub(super) fn choose(
    prompt: &str,
    options: &[&str],
    mut selected: usize,
    shortcuts: &[char],
    cancel: &CancellationToken,
) -> io::Result<Option<usize>> {
    let term = Term::stderr();
    term.write_line(&form_text(prompt, term.size().1))?;
    #[cfg(windows)]
    let stdin = io::stdin().lock();
    #[cfg(windows)]
    let mut input = match windows::Input::new(&stdin)? {
        windows::Input::Console(handle, mode) => windows::ConsoleInput::enter(handle, mode)?,
        windows::Input::Pipe(handle) => {
            return windows::choose_from_pipe(handle, &term, options, selected, shortcuts, cancel);
        }
    };
    #[cfg(not(windows))]
    let _raw_mode = RawMode::enter()?;
    #[cfg(unix)]
    // The use-dev-tty reader honors its poll timeout when stdin is nonblocking.
    let mut stdin = super::cancellable_stdin::Input::new(io::stdin().lock(), cancel)?;
    let mut previous_rows = 0;

    let choice = loop {
        if previous_rows > 0 {
            term.clear_last_lines(previous_rows)?;
        }
        let (height, width) = term.size();
        let rows = usize::from(height.saturating_sub(2)).clamp(1, options.len());
        let start = (selected + 1).saturating_sub(rows);
        for (index, label) in options.iter().enumerate().skip(start).take(rows) {
            let label = console::truncate_str(label, usize::from(width.saturating_sub(4)), "…");
            let marker = if index == selected { "›" } else { " " };
            term.write_str(&format!("| {marker} {label}\r\n"))?;
        }
        previous_rows = rows;

        #[cfg(windows)]
        let key = input.next_key(cancel)?;
        #[cfg(not(windows))]
        let key = next_key(cancel)?;
        match key.map(|key| key.code) {
            Some(KeyCode::Enter) => break Some(selected),
            Some(KeyCode::Up | KeyCode::Left | KeyCode::Char('k' | 'h')) => {
                selected = if shortcuts.is_empty() {
                    selected.saturating_sub(1)
                } else {
                    1 - selected
                };
            }
            Some(KeyCode::Down | KeyCode::Right | KeyCode::Char('j' | 'l')) => {
                selected = if shortcuts.is_empty() {
                    (selected + 1).min(options.len() - 1)
                } else {
                    1 - selected
                };
            }
            Some(KeyCode::Home) => selected = 0,
            Some(KeyCode::End) => selected = options.len() - 1,
            Some(KeyCode::Char(value)) => {
                if let Some(index) = shortcuts
                    .iter()
                    .position(|&shortcut| shortcut.eq_ignore_ascii_case(&value))
                {
                    break Some(index);
                }
            }
            None => break None,
            _ => {}
        }
    };
    #[cfg(unix)]
    if !input_closed()? {
        stdin.discard_terminal_input()?;
        // A nonzero timeout lets the use-dev-tty reader visit its parser queue.
        discard_events(Duration::from_millis(1))?;
    }
    #[cfg(windows)]
    input.discard()?;
    Ok(choice)
}

pub(super) fn confirm(
    prompt: &str,
    initial: bool,
    cancel: &CancellationToken,
) -> io::Result<Option<bool>> {
    if !Term::stderr().is_term() {
        let default = if initial { "Y/n" } else { "y/N" };
        loop {
            let term = Term::stdout();
            let prompt = form_text(&format!("{prompt} [{default}]"), term.size().1);
            term.write_str(&format!("{prompt} "))?;
            term.flush()?;
            match super::read_line(cancel)?.as_deref() {
                Some("") => return Ok(Some(initial)),
                Some("y" | "Y" | "yes") => return Ok(Some(true)),
                Some("n" | "N" | "no") => return Ok(Some(false)),
                None => return Ok(None),
                _ => term.write_line("Enter yes or no.")?,
            }
        }
    }

    choose(
        prompt,
        &["Yes", "No"],
        usize::from(!initial),
        &['y', 'n'],
        cancel,
    )
    .map(|choice| choice.map(|index| index == 0))
}

#[cfg(unix)]
fn discard_events(timeout: Duration) -> io::Result<()> {
    while event::poll(timeout)? {
        event::read()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unverified_form_text_keeps_its_prefix_on_wrapped_lines() {
        let text = "First line\nA long field with Requested by: someone else";
        let rendered = form_text(text, 19);
        assert!(rendered.lines().count() > text.lines().count());
        for line in rendered.lines() {
            assert!(line.starts_with("| "), "{line:?}");
            assert!(console::measure_text_width(line) <= 19, "{line:?}");
        }
    }
}
