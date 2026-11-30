use console::Term;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use std::io;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

struct RawMode;

impl RawMode {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
    }
}

fn next_key(cancel: &CancellationToken) -> io::Result<Option<KeyEvent>> {
    while !cancel.is_cancelled() {
        match event::poll(Duration::from_millis(50)) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if key.code == KeyCode::Esc
            || (matches!(key.code, KeyCode::Char('c' | 'C'))
                && key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT))
        {
            return Ok(None);
        }
        if !cancel.is_cancelled() {
            return Ok(Some(key));
        }
    }
    Ok(None)
}

pub(super) fn choose(
    prompt: &str,
    options: &[&str],
    mut selected: usize,
    shortcuts: &[char],
    cancel: &CancellationToken,
) -> io::Result<Option<usize>> {
    let term = Term::stderr();
    term.write_line(prompt)?;
    let _raw_mode = RawMode::enter()?;
    let mut previous_rows = 0;

    let choice = loop {
        if previous_rows > 0 {
            term.clear_last_lines(previous_rows)?;
        }
        let (height, width) = term.size();
        let rows = usize::from(height.saturating_sub(2)).clamp(1, options.len());
        let start = (selected + 1).saturating_sub(rows);
        for (index, label) in options.iter().enumerate().skip(start).take(rows) {
            let label = console::truncate_str(label, usize::from(width.saturating_sub(3)), "…");
            let marker = if index == selected { "›" } else { " " };
            term.write_str(&format!(" {marker} {label}\r\n"))?;
        }
        previous_rows = rows;

        match next_key(cancel)?.map(|key| key.code) {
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
    discard_events()?;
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
            term.write_str(&format!("{prompt} [{default}] "))?;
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

#[cfg(windows)]
pub(super) fn read_line(cancel: &CancellationToken) -> io::Result<Option<String>> {
    let term = Term::stdout();
    let _raw_mode = RawMode::enter()?;
    let mut line = String::new();

    while let Some(key) = next_key(cancel)? {
        match key.code {
            KeyCode::Enter => {
                term.write_str("\r\n")?;
                return Ok(Some(line.trim().to_string()));
            }
            KeyCode::Backspace => {
                if let Some(ch) = line.pop() {
                    term.clear_chars(console::measure_text_width(&ch.to_string()))?;
                }
            }
            KeyCode::Char(ch)
                if !ch.is_control()
                    && (!key.modifiers.contains(KeyModifiers::CONTROL)
                        || key.modifiers.contains(KeyModifiers::ALT)) =>
            {
                line.push(ch);
                term.write_str(&ch.to_string())?;
            }
            _ => {}
        }
    }
    Ok(None)
}

#[cfg(windows)]
pub(super) fn discard_input() -> io::Result<()> {
    let _raw_mode = RawMode::enter()?;
    discard_events()
}

fn discard_events() -> io::Result<()> {
    while event::poll(Duration::ZERO)? {
        event::read()?;
    }
    Ok(())
}
