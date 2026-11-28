use crate::keys::Key;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::io::{self, Read, Write};
use std::num::NonZeroU16;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, TryRecvError};

pub struct EmbeddedTerminal {
    parser: vt100::Parser,
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    output: Receiver<Result<Vec<u8>, String>>,
    query_tail: Vec<u8>,
    exited: bool,
}

impl EmbeddedTerminal {
    pub fn spawn(cwd: &Path) -> Result<Self, String> {
        let system = native_pty_system();
        let size = PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = system.openpty(size).map_err(|error| error.to_string())?;
        let mut command = CommandBuilder::new_default_prog();
        command.cwd(cwd);
        command.env("TERM", "xterm-256color");
        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|error| error.to_string())?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| error.to_string())?;
        let (sender, output) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(size) => {
                        if sender.send(Ok(buffer[..size].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = sender.send(Err(error.to_string()));
                        break;
                    }
                }
            }
        });

        let writer = pair
            .master
            .take_writer()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            parser: vt100::Parser::new(
                NonZeroU16::new(size.rows).expect("nonzero terminal rows"),
                NonZeroU16::new(size.cols).expect("nonzero terminal columns"),
                1000,
            ),
            master: pair.master,
            writer,
            child,
            output,
            query_tail: Vec::new(),
            exited: false,
        })
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.writer.write_all(bytes)?;
        self.writer.flush()
    }

    pub fn send_key(&mut self, key: &Key) -> io::Result<()> {
        let bytes = key_bytes(key)?;
        self.write(&bytes)
    }

    pub fn paste(&mut self, text: &str) -> io::Result<()> {
        self.write(text.as_bytes())
    }

    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), String> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| error.to_string())?;
        self.parser.set_size(
            NonZeroU16::new(rows).expect("nonzero terminal rows"),
            NonZeroU16::new(cols).expect("nonzero terminal columns"),
        );
        Ok(())
    }

    pub fn is_exited(&mut self) -> io::Result<bool> {
        if self.exited {
            return Ok(true);
        }
        self.exited = self.child.try_wait()?.is_some();
        Ok(self.exited)
    }

    pub fn update(&mut self) -> (bool, Option<String>) {
        let mut changed = false;
        let mut message = None;
        loop {
            match self.output.try_recv() {
                Ok(Ok(bytes)) => {
                    self.parser.process(&bytes);
                    if let Err(error) = self.respond_to_cursor_queries(&bytes) {
                        message = Some(format!("Could not reply to terminal query: {error}"));
                    }
                    changed = true;
                }
                Ok(Err(error)) => {
                    message = Some(format!("Could not read terminal output: {error}"));
                    break;
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }

        if !self.exited {
            match self.child.try_wait() {
                Ok(Some(_)) => {
                    self.exited = true;
                    changed = true;
                }
                Ok(None) => {}
                Err(error) => {
                    self.exited = true;
                    message = Some(format!("Could not check terminal process: {error}"));
                    changed = true;
                }
            }
        }

        (changed, message)
    }

    fn respond_to_cursor_queries(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut query_bytes = std::mem::take(&mut self.query_tail);
        query_bytes.extend_from_slice(bytes);
        let (row, col) = self.parser.screen().cursor_position();

        for sequence in query_bytes.windows(4) {
            if sequence == b"\x1b[6n" {
                self.write(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes())?;
            }
        }

        let tail_start = query_bytes.len().saturating_sub(3);
        self.query_tail
            .extend_from_slice(&query_bytes[tail_start..]);
        Ok(())
    }
}

impl Drop for EmbeddedTerminal {
    fn drop(&mut self) {
        if !self.exited {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn key_bytes(key: &Key) -> io::Result<Vec<u8>> {
    let mut name = key.name.as_str();
    let mut control = false;
    let mut meta = false;
    loop {
        if let Some(rest) = name.strip_prefix("C-") {
            control = true;
            name = rest;
        } else if let Some(rest) = name.strip_prefix("M-") {
            meta = true;
            name = rest;
        } else {
            break;
        }
    }

    if !control && !meta {
        if let Some(ch) = key.ch {
            return Ok(ch.to_string().into_bytes());
        }
    }

    let mut bytes = Vec::new();
    if meta {
        bytes.push(0x1b);
    }
    if control {
        let byte = match name {
            "SPC" => 0,
            "?" => 0x7f,
            "[" => 0x1b,
            "\\" => 0x1c,
            "]" => 0x1d,
            "^" => 0x1e,
            "_" => 0x1f,
            "<up>" => {
                bytes.extend_from_slice(b"\x1b[1;5A");
                return Ok(bytes);
            }
            "<down>" => {
                bytes.extend_from_slice(b"\x1b[1;5B");
                return Ok(bytes);
            }
            "<right>" => {
                bytes.extend_from_slice(b"\x1b[1;5C");
                return Ok(bytes);
            }
            "<left>" => {
                bytes.extend_from_slice(b"\x1b[1;5D");
                return Ok(bytes);
            }
            value if value.len() == 1 => {
                let byte = value.as_bytes()[0].to_ascii_lowercase();
                if byte.is_ascii_lowercase() {
                    byte - b'a' + 1
                } else {
                    return Err(unsupported_key(&key.name));
                }
            }
            _ => return Err(unsupported_key(&key.name)),
        };
        bytes.push(byte);
    } else {
        bytes.extend(key_sequence(name).ok_or_else(|| unsupported_key(&key.name))?);
    }
    Ok(bytes)
}

fn key_sequence(name: &str) -> Option<Vec<u8>> {
    let sequence: &[u8] = match name {
        "RET" => b"\r",
        "TAB" => b"\t",
        "DEL" => b"\x7f",
        "ESC" => b"\x1b",
        "S-TAB" => b"\x1b[Z",
        "<up>" => b"\x1b[A",
        "<down>" => b"\x1b[B",
        "<right>" => b"\x1b[C",
        "<left>" => b"\x1b[D",
        "<home>" => b"\x1b[H",
        "<end>" => b"\x1b[F",
        "<pageup>" => b"\x1b[5~",
        "<pagedown>" => b"\x1b[6~",
        "<insert>" => b"\x1b[2~",
        "<delete>" => b"\x1b[3~",
        "<f1>" => b"\x1bOP",
        "<f2>" => b"\x1bOQ",
        "<f3>" => b"\x1bOR",
        "<f4>" => b"\x1bOS",
        "<f5>" => b"\x1b[15~",
        "<f6>" => b"\x1b[17~",
        "<f7>" => b"\x1b[18~",
        "<f8>" => b"\x1b[19~",
        "<f9>" => b"\x1b[20~",
        "<f10>" => b"\x1b[21~",
        "<f11>" => b"\x1b[23~",
        "<f12>" => b"\x1b[24~",
        _ if name.chars().count() == 1 => return Some(name.as_bytes().to_vec()),
        _ => return None,
    };
    Some(sequence.to_vec())
}

fn unsupported_key(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("unsupported terminal key: {name}"),
    )
}

#[cfg(test)]
mod tests {
    use super::key_bytes;
    use crate::keys::Key;

    #[test]
    fn terminal_key_encoding_handles_text_control_and_meta_keys() {
        let cases = [
            ("a", Some('a'), b"a".as_slice()),
            ("C-c", None, b"\x03".as_slice()),
            ("M-x", None, b"\x1bx".as_slice()),
            ("C-M-c", None, b"\x1b\x03".as_slice()),
            ("<up>", None, b"\x1b[A".as_slice()),
        ];

        for (name, ch, expected) in cases {
            let key = Key {
                name: name.to_string(),
                ch,
            };
            assert_eq!(key_bytes(&key).unwrap(), expected, "key: {name}");
        }
    }
}
