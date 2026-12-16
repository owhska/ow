//! ow: a Micro GNU Emacs clone in Rust with built-in git and wide syntax highlighting.
mod ai;
mod buffer;
mod clipboard;
mod editor;
#[cfg(test)]
mod editor_tests;
mod formatting;
mod git;
mod image_widget;
mod keys;
mod langs;
mod lsp;
mod mcp;
mod syntax;
mod terminal;
mod ui;

use editor::Editor;
use ratatui::DefaultTerminal;
use ratatui::crossterm::cursor::SetCursorStyle;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use std::io::{self, Write};
use std::time::Duration;

const HELP: &str = "ow - Micro GNU Emacs in Rust, with built-in git and syntax highlighting

Usage: ow [+LINE] [FILE...]
       ow --list-languages | --version | --help

Keys (Emacs): C-x C-f find-file, C-x C-s save, C-x C-c / M-q quit, C-s/C-r search,
M-% query-replace, M-x commands, C-h b all bindings.
Git:     C-x g status, C-x v = diff, C-x v l log, C-x v g blame, C-x v a stage,
         C-x v c commit, C-x v o checkout, C-x v n/p hunks, C-x v F/P pull/push.
AI:      M-x ai-select-provider/model, M-x ai-set-api-key,
         M-x toggle-ai-completion (disabled by default).
SQL:     M-x sql-command selects a local MCP database; M-x sql-refresh-schema reloads tables;
         M-RET or C-c C-r runs statement under cursor / selection; M-x sql-stop cancels it.
Project: C-x p f find file in project, C-x p g grep project, M-g n/p next/prev match.
LSP:     M-x lsp toggle (saved in ~/.config/ow/ow.json), M-x lsp-servers install/update;
         SPC v ww workspace symbols, SPC v ca code action, SPC v rr references, SPC v rn rename;
         ]d / d[ next/previous diagnostic; gd definition, K hover, gK signature.
Theme:   M-x set-theme; saved in ~/.config/ow/ow.json. OW_THEME=github-dark|<theme> overrides it.
Format:  M-x toggle-format-on-save (saved in ~/.config/ow/ow.json);
         formatter rules in ~/.config/ow/formater.";

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Copy to the system clipboard through the terminal (OSC 52).
fn osc52(text: &str) {
    if text.len() > 100_000 {
        return;
    }
    let mut out = io::stdout();
    let _ = write!(out, "\x1b]52;c;{}\x07", base64(text.as_bytes()));
    let _ = out.flush();
}

fn run(term: &mut DefaultTerminal, ed: &mut Editor) -> io::Result<()> {
    let mut redraw = true;

    loop {
        if redraw {
            term.draw(|f| ui::render(f, ed))?;
            redraw = false;
        }
        if ed.quit {
            return Ok(());
        }
        if let Some(c) = ed.clip.take() {
            osc52(&c);
            clipboard::set_clipboard(&c);
        }
        if event::poll(Duration::from_millis(16))? {
            loop {
                match event::read()? {
                    Event::Key(k) => {
                        ed.on_key(k);
                        redraw = true;
                    }
                    Event::Paste(s) => {
                        ed.on_paste(&s);
                        redraw = true;
                    }
                    Event::Mouse(m) => {
                        ed.on_mouse(m);
                        redraw = true;
                    }
                    Event::Resize(_, _) => redraw = true,
                    _ => {}
                }
                if ed.quit || !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
        redraw |= ed.tick();
    }
}

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{HELP}");
        return Ok(());
    }
    if args.iter().any(|a| a == "--version") {
        println!("ow {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|a| a == "--list-languages") {
        for n in syntax::Highlighter::list_names() {
            println!("{n}");
        }
        return Ok(());
    }

    let mut ed = Editor::new();
    let has_files = args.iter().any(|a| !a.starts_with('+'));
    if !has_files {
        ed.restore_session();
    }
    let mut line: Option<usize> = None;
    let mut first_idx: Option<usize> = None;
    for a in &args {
        if let Some(n) = a.strip_prefix('+').and_then(|n| n.parse::<usize>().ok()) {
            line = Some(n);
            continue;
        }
        ed.find_file(a);
        // find_file (arquivo ou diretório/dired) deixa o buffer aberto como atual
        if first_idx.is_none() {
            first_idx = Some(ed.cur);
        }
        if let Some(n) = line.take() {
            ed.goto_line_in_cur(n, 0);
        }
    }
    // show the first file or directory given
    if let Some(idx) = first_idx {
        let msg = ed.msg.clone();
        ed.switch_to(idx);
        ed.msg = msg;
    }
    ed.refresh_git_info();
    ed.refresh_marks();

    let mut term = ratatui::init();
    let _ = execute!(
        io::stdout(),
        SetCursorStyle::SteadyBlock,
        EnableBracketedPaste,
        EnableMouseCapture
    );
    #[cfg(unix)]
    let _ = execute!(
        io::stdout(),
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    );
    let res = run(&mut term, &mut ed);
    ed.save_session();
    #[cfg(unix)]
    let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
    let _ = execute!(
        io::stdout(),
        SetCursorStyle::DefaultUserShape,
        DisableBracketedPaste,
        DisableMouseCapture
    );
    image_widget::clear_terminal_graphics();
    ratatui::restore();
    res
}
