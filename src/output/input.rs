use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static RESIZED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_sigwinch(_: libc::c_int) {
    RESIZED.store(true, Ordering::SeqCst);
}

fn take_resized() -> bool {
    RESIZED.swap(false, Ordering::SeqCst)
}

pub(super) fn terminal_size() -> (usize, usize) {
    for fd in [libc::STDOUT_FILENO, libc::STDERR_FILENO, libc::STDIN_FILENO] {
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        let ok = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) };
        if ok == 0 && size.ws_col > 0 && size.ws_row > 0 {
            return (size.ws_col as usize, size.ws_row as usize);
        }
    }
    let width = std::env::var("COLUMNS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(80);
    let height = std::env::var("LINES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(24);
    (width, height)
}

/// Raw keyboard mode without mouse reporting.
pub(super) struct RawMode {
    original: libc::termios,
    prev_winch: Option<libc::sigaction>,
}

impl RawMode {
    pub(super) fn enter() -> io::Result<Self> {
        let fd = libc::STDIN_FILENO;
        let mut original: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut original) } != 0 {
            return Err(io::Error::last_os_error());
        }

        let mut raw = original;
        raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN);
        raw.c_iflag &= !(libc::IXON | libc::ICRNL | libc::BRKINT | libc::INPCK | libc::ISTRIP);
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }

        RESIZED.store(false, Ordering::SeqCst);
        let mut prev_winch: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut new_winch: libc::sigaction = unsafe { std::mem::zeroed() };
        new_winch.sa_sigaction = handle_sigwinch as *const () as usize;
        let prev_winch =
            if unsafe { libc::sigaction(libc::SIGWINCH, &new_winch, &mut prev_winch) } == 0 {
                Some(prev_winch)
            } else {
                None
            };

        Ok(Self {
            original,
            prev_winch,
        })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.original);
            if let Some(prev) = &self.prev_winch {
                libc::sigaction(libc::SIGWINCH, prev, std::ptr::null_mut());
            }
        }
    }
}

pub(super) struct PromptSession {
    _raw: RawMode,
}

impl PromptSession {
    pub(super) fn enter() -> io::Result<Self> {
        let raw = RawMode::enter()?;
        print!("\x1b[?1000h\x1b[?1006h");
        io::stdout().flush()?;
        Ok(Self { _raw: raw })
    }
}

impl Drop for PromptSession {
    fn drop(&mut self) {
        print!("\x1b[?1006l\x1b[?1000l");
        let _ = io::stdout().flush();
    }
}

pub(super) enum InputEvent {
    Char(char),
    Enter,
    Backspace,
    Up,
    Down,
    Resize,
    Interrupt,
    CursorPosition { row: usize },
    MousePress { button: u8, y: usize },
    MouseRelease,
    Other,
}

enum ParseResult {
    Event(InputEvent, usize),
    Incomplete,
    Invalid(usize),
}

pub(super) struct InputReader {
    pending: Vec<u8>,
}

impl InputReader {
    pub(super) fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    pub(super) fn next_event(&mut self) -> io::Result<InputEvent> {
        let mut buffer = [0u8; 64];
        loop {
            if take_resized() {
                return Ok(InputEvent::Resize);
            }
            if self.pending.is_empty() {
                let count = match read_input(&mut buffer, -1) {
                    Ok(count) => count,
                    Err(err) if err.kind() == io::ErrorKind::Interrupted && take_resized() => {
                        return Ok(InputEvent::Resize);
                    }
                    Err(err) => return Err(err),
                };
                if count == 0 {
                    return Ok(InputEvent::Interrupt);
                }
                self.pending.extend_from_slice(&buffer[..count]);
                continue;
            }

            match parse_event(&self.pending) {
                ParseResult::Event(event, used) => {
                    self.pending.drain(..used);
                    return Ok(event);
                }
                ParseResult::Invalid(used) => {
                    self.pending.drain(..used.max(1));
                }
                ParseResult::Incomplete => {
                    let timeout = if self.pending.first() == Some(&0x1b) {
                        30
                    } else {
                        -1
                    };
                    let count = read_input(&mut buffer, timeout)?;
                    if count == 0 {
                        if self.pending.first() == Some(&0x1b) {
                            self.pending.remove(0);
                            return Ok(InputEvent::Other);
                        }
                        self.pending.clear();
                        continue;
                    }
                    self.pending.extend_from_slice(&buffer[..count]);
                }
            }
        }
    }
}

fn read_input(buffer: &mut [u8], timeout_ms: i32) -> io::Result<usize> {
    let fd = libc::STDIN_FILENO;
    loop {
        if timeout_ms >= 0 {
            let mut pollfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let result = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
            if result < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    if RESIZED.load(Ordering::SeqCst) {
                        return Err(error);
                    }
                    continue;
                }
                return Err(error);
            }
            if result == 0 {
                return Ok(0);
            }
        }

        let count =
            unsafe { libc::read(fd, buffer.as_mut_ptr().cast::<libc::c_void>(), buffer.len()) };
        if count < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                if RESIZED.load(Ordering::SeqCst) {
                    return Err(error);
                }
                continue;
            }
            return Err(error);
        }
        return Ok(count as usize);
    }
}

pub(super) fn query_cursor_position(reader: &mut InputReader) -> Option<usize> {
    print!("\x1b[6n");
    let _ = io::stdout().flush();
    let deadline = Instant::now() + Duration::from_millis(150);
    let mut buffer = [0u8; 64];
    loop {
        if let Some((start, end, row)) = find_cursor_report(&reader.pending) {
            reader.pending.drain(start..end);
            return Some(row);
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let remaining = (deadline - now).as_millis().min(i32::MAX as u128) as i32;
        match read_input(&mut buffer, remaining.max(1)) {
            Ok(0) | Err(_) => return None,
            Ok(count) => reader.pending.extend_from_slice(&buffer[..count]),
        }
    }
}

fn find_cursor_report(bytes: &[u8]) -> Option<(usize, usize, usize)> {
    let mut index = 0;
    while index + 3 < bytes.len() {
        if bytes[index] == 0x1b && bytes[index + 1] == b'[' {
            let row_start = index + 2;
            let mut cursor = row_start;
            while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                cursor += 1;
            }
            if cursor > row_start && cursor < bytes.len() && bytes[cursor] == b';' {
                let col_start = cursor + 1;
                let mut col_end = col_start;
                while col_end < bytes.len() && bytes[col_end].is_ascii_digit() {
                    col_end += 1;
                }
                if col_end > col_start && col_end < bytes.len() && bytes[col_end] == b'R' {
                    let row = std::str::from_utf8(&bytes[row_start..cursor])
                        .ok()
                        .and_then(|text| text.parse().ok())?;
                    return Some((index, col_end + 1, row));
                }
            }
        }
        index += 1;
    }
    None
}

fn parse_event(bytes: &[u8]) -> ParseResult {
    if bytes.is_empty() {
        return ParseResult::Incomplete;
    }

    if bytes[0] != 0x1b {
        let event = match bytes[0] {
            3 => InputEvent::Interrupt,
            b'\r' | b'\n' => InputEvent::Enter,
            8 | 127 => InputEvent::Backspace,
            byte if (32..=126).contains(&byte) => InputEvent::Char(byte as char),
            _ => InputEvent::Other,
        };
        return ParseResult::Event(event, 1);
    }

    if bytes.len() < 2 {
        return ParseResult::Incomplete;
    }

    match bytes[1] {
        b'[' => parse_csi(bytes),
        b'O' => {
            if bytes.len() < 3 {
                return ParseResult::Incomplete;
            }
            let event = match bytes[2] {
                b'A' => InputEvent::Up,
                b'B' => InputEvent::Down,
                _ => InputEvent::Other,
            };
            ParseResult::Event(event, 3)
        }
        _ => ParseResult::Event(InputEvent::Other, 1),
    }
}

fn parse_csi(bytes: &[u8]) -> ParseResult {
    let mut end = 2;
    while end < bytes.len() && !(0x40..=0x7e).contains(&bytes[end]) {
        end += 1;
    }
    if end >= bytes.len() {
        return ParseResult::Incomplete;
    }

    let final_byte = bytes[end];
    let sequence = &bytes[2..end];
    let used = end + 1;

    if (final_byte == b'M' || final_byte == b'm') && sequence.first() == Some(&b'<') {
        let Ok(text) = std::str::from_utf8(&sequence[1..]) else {
            return ParseResult::Invalid(used);
        };
        let numbers: Vec<u32> = text
            .split(';')
            .filter_map(|part| part.parse().ok())
            .collect();
        if numbers.len() < 3 {
            return ParseResult::Invalid(used);
        }
        let event = if final_byte == b'M' {
            InputEvent::MousePress {
                button: numbers[0].min(u32::from(u8::MAX)) as u8,
                y: numbers[2] as usize,
            }
        } else {
            InputEvent::MouseRelease
        };
        return ParseResult::Event(event, used);
    }

    match final_byte {
        b'A' => return ParseResult::Event(InputEvent::Up, used),
        b'B' => return ParseResult::Event(InputEvent::Down, used),
        b'R' if let Ok(text) = std::str::from_utf8(sequence) => {
            if let Some(row) = text
                .split(';')
                .next()
                .and_then(|part| part.parse::<usize>().ok())
            {
                return ParseResult::Event(InputEvent::CursorPosition { row }, used);
            }
        }
        _ => {}
    }

    ParseResult::Event(InputEvent::Other, used)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sgr_mouse_and_cursor_report_events() {
        let ParseResult::Event(InputEvent::MousePress { button, y }, used) =
            parse_event(b"\x1b[<0;12;5M")
        else {
            panic!("expected mouse press");
        };
        assert_eq!(button, 0);
        assert_eq!(y, 5);
        assert_eq!(used, b"\x1b[<0;12;5M".len());

        let ParseResult::Event(InputEvent::CursorPosition { row }, used) =
            parse_event(b"\x1b[12;1R")
        else {
            panic!("expected cursor position");
        };
        assert_eq!(row, 12);
        assert_eq!(used, b"\x1b[12;1R".len());

        assert!(matches!(
            parse_event(b"\x1b[A"),
            ParseResult::Event(InputEvent::Up, 3)
        ));
        assert!(matches!(
            parse_event(b"\x1b[B"),
            ParseResult::Event(InputEvent::Down, 3)
        ));
        assert!(matches!(
            parse_event(b"\x1bOA"),
            ParseResult::Event(InputEvent::Up, 3)
        ));
        assert!(matches!(
            parse_event(b"\x1bOB"),
            ParseResult::Event(InputEvent::Down, 3)
        ));
    }
}
