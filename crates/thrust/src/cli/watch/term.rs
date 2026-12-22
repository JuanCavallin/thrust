//! The terminal: raw input, the alternate screen, size, and input bytes as keys and clicks.

use std::io::Write;

use super::app::Key;

/// Alternate screen, hidden cursor, SGR mouse reports, bracketed paste.
const ENTER: &str = "\x1b[?1049h\x1b[?25l\x1b[?1000h\x1b[?1006h\x1b[?2004h";
const LEAVE: &str = "\x1b[?2004l\x1b[?1006l\x1b[?1000l\x1b[?25h\x1b[?1049l";

/// The terminal as it was; dropping it puts it back.
pub(super) struct Raw {
    #[cfg(windows)]
    modes: [(windows_sys::Win32::Foundation::HANDLE, u32); 2],
    #[cfg(unix)]
    mode: libc::termios,
}

impl Raw {
    #[cfg(windows)]
    pub fn enter() -> std::io::Result<Raw> {
        use windows_sys::Win32::System::Console::{
            ENABLE_ECHO_INPUT, ENABLE_EXTENDED_FLAGS, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
            ENABLE_PROCESSED_OUTPUT, ENABLE_QUICK_EDIT_MODE, ENABLE_VIRTUAL_TERMINAL_INPUT,
            ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE,
            STD_OUTPUT_HANDLE, SetConsoleMode,
        };
        let get = |id| {
            // SAFETY: GetStdHandle takes no pointers; the mode is written to a local.
            let h = unsafe { GetStdHandle(id) };
            let mut mode = 0;
            if unsafe { GetConsoleMode(h, &mut mode) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok((h, mode))
        };
        let modes = [get(STD_INPUT_HANDLE)?, get(STD_OUTPUT_HANDLE)?];
        let raw = Raw { modes };
        let input = (modes[0].1
            & !(ENABLE_ECHO_INPUT
                | ENABLE_LINE_INPUT
                | ENABLE_PROCESSED_INPUT
                | ENABLE_QUICK_EDIT_MODE))
            | ENABLE_EXTENDED_FLAGS
            | ENABLE_VIRTUAL_TERMINAL_INPUT;
        let output = modes[1].1 | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
        // SAFETY: the handles are this process's console handles, checked above.
        if unsafe { SetConsoleMode(modes[0].0, input) } == 0
            || unsafe { SetConsoleMode(modes[1].0, output) } == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        print(ENTER);
        Ok(raw)
    }

    #[cfg(unix)]
    pub fn enter() -> std::io::Result<Raw> {
        // SAFETY: termios is plain data that tcgetattr fills.
        let mut mode: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut mode) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut raw = mode;
        // SAFETY: cfmakeraw and tcsetattr read and write the local struct only.
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        print(ENTER);
        Ok(Raw { mode })
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        print(LEAVE);
        #[cfg(windows)]
        for (handle, mode) in self.modes {
            // SAFETY: restores the modes read from these console handles.
            unsafe { windows_sys::Win32::System::Console::SetConsoleMode(handle, mode) };
        }
        #[cfg(unix)]
        // SAFETY: restores the attributes read from stdin.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.mode);
        }
    }
}

/// Writes to the terminal; a closed one is noticed by the input side.
pub(super) fn print(s: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(s.as_bytes());
    let _ = out.flush();
}

/// Columns and rows of the terminal, 80×24 when it does not say.
pub(super) fn size() -> (usize, usize) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{
            CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo, GetStdHandle, STD_OUTPUT_HANDLE,
        };
        // SAFETY: the info struct is plain data the call fills.
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut info) };
        let w = i32::from(info.srWindow.Right) - i32::from(info.srWindow.Left) + 1;
        let h = i32::from(info.srWindow.Bottom) - i32::from(info.srWindow.Top) + 1;
        if ok != 0 && w > 0 && h > 0 {
            return (w as usize, h as usize);
        }
    }
    #[cfg(unix)]
    {
        // SAFETY: TIOCGWINSZ fills the local winsize.
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) };
        if ok == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
            return (ws.ws_col.into(), ws.ws_row.into());
        }
    }
    (80, 24)
}

const PASTE_END: &str = "\x1b[201~";

/// Turns reads of the terminal into keys, keeping what one read cuts in two.
#[derive(Default)]
pub(super) struct Decoder {
    held: String,
    pasting: bool,
    /// The last pasted character was a line end, so the next one of a CRLF is skipped.
    line_end: bool,
}

impl Decoder {
    pub fn feed(&mut self, text: &str) -> Vec<Key> {
        let all = std::mem::take(&mut self.held) + text;
        let mut out = Vec::new();
        let mut rest = all.as_str();
        while let Some(c) = rest.chars().next() {
            if self.pasting {
                if let Some(after) = rest.strip_prefix(PASTE_END) {
                    self.pasting = false;
                    rest = after;
                    continue;
                }
                if PASTE_END.starts_with(rest) {
                    self.held = rest.to_owned();
                    break;
                }
                rest = &rest[c.len_utf8()..];
                match c {
                    '\r' | '\n' => {
                        if !(c == '\n' && self.line_end) {
                            out.push(Key::Paste(' '));
                        }
                    }
                    '\t' => out.push(Key::Paste(' ')),
                    c if !c.is_control() => out.push(Key::Paste(c)),
                    _ => {}
                }
                self.line_end = c == '\r';
                continue;
            }
            let start = rest;
            rest = &rest[c.len_utf8()..];
            match c {
                '\x1b' => {
                    if rest.is_empty() {
                        // Alone it is the Escape key; after other input it may start a sequence.
                        if start.len() == all.len() {
                            out.push(Key::Esc);
                        } else {
                            self.held = start.to_owned();
                        }
                    } else if let Some(seq) =
                        rest.strip_prefix('[').or_else(|| rest.strip_prefix('O'))
                    {
                        // A sequence ends at its first byte in `@`..=`~`.
                        let Some(end) = seq.find(|c: char| ('@'..='~').contains(&c)) else {
                            self.held = start.to_owned();
                            break;
                        };
                        let (params, tail) = seq.split_at(end);
                        let last = tail.chars().next().unwrap_or_default();
                        rest = &tail[last.len_utf8()..];
                        if (params, last) == ("200", '~') {
                            self.pasting = true;
                        } else {
                            out.extend(sequence(params, last));
                        }
                    } else {
                        out.push(Key::Esc);
                    }
                }
                '\r' | '\n' => out.push(Key::Enter),
                '\t' => out.push(Key::Tab),
                '\x7f' | '\x08' => out.push(Key::Backspace),
                '\x03' => out.push(Key::CtrlC),
                '\x15' => out.push(Key::CtrlU),
                c if !c.is_control() => out.push(Key::Char(c)),
                _ => {}
            }
        }
        out
    }

    /// Called when input pauses: a held Escape was a key press; a cut sequence is dropped.
    pub fn flush(&mut self) -> Vec<Key> {
        if self.pasting {
            return Vec::new();
        }
        match std::mem::take(&mut self.held).as_str() {
            "\x1b" => vec![Key::Esc],
            _ => Vec::new(),
        }
    }
}

fn sequence(params: &str, last: char) -> Option<Key> {
    // SGR mouse: `<button;column;rowM` on press.
    if let Some(mouse) = params.strip_prefix('<') {
        let mut n = mouse.split(';').map(|p| p.parse::<u16>().ok());
        let (button, x, y) = (n.next()??, n.next()??, n.next()??);
        return match (button, last) {
            (0, 'M') => Some(Key::Click(x.checked_sub(1)?, y.checked_sub(1)?)),
            (64, 'M') => Some(Key::PageUp),
            (65, 'M') => Some(Key::PageDown),
            _ => None,
        };
    }
    match (params, last) {
        (_, 'A') => Some(Key::Up),
        (_, 'B') => Some(Key::Down),
        (_, 'C') => Some(Key::Right),
        (_, 'D') => Some(Key::Left),
        (_, 'Z') => Some(Key::BackTab),
        ("5", '~') => Some(Key::PageUp),
        ("6", '~') => Some(Key::PageDown),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(text: &str) -> Vec<Key> {
        Decoder::default().feed(text)
    }

    #[test]
    fn input_bytes_become_keys_and_clicks() {
        assert_eq!(
            keys("\x1b[A\x1b[Bq\r"),
            [Key::Up, Key::Down, Key::Char('q'), Key::Enter]
        );
        assert_eq!(keys("\x1b"), [Key::Esc]);
        assert_eq!(keys("\x1b[<0;5;3M\x1b[<0;5;3m"), [Key::Click(4, 2)]);
        assert_eq!(
            keys("\x1b[Z\x1b[6~\x7f"),
            [Key::BackTab, Key::PageDown, Key::Backspace]
        );
    }

    #[test]
    fn a_sequence_cut_between_reads_is_not_typed() {
        let mut d = Decoder::default();
        assert_eq!(d.feed("a\x1b[<0;5"), [Key::Char('a')]);
        assert_eq!(d.feed(";3M"), [Key::Click(4, 2)]);
        assert_eq!(d.feed("b\x1b"), [Key::Char('b')]);
        assert_eq!(d.flush(), [Key::Esc]);
    }

    #[test]
    fn pasted_text_is_never_a_command() {
        let mut d = Decoder::default();
        let mut got = d.feed("\x1b[200~q\r\n1\x1b[20");
        got.extend(d.feed("1~\r"));
        assert_eq!(
            got,
            [
                Key::Paste('q'),
                Key::Paste(' '),
                Key::Paste('1'),
                Key::Enter
            ]
        );
    }
}
