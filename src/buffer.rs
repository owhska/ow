//! Text buffer: lines of text, cursor/mark, undo/redo, file I/O.
use crate::syntax::Highlighter;
use image::DynamicImage;
use ratatui::style::Style;
use ropey::{Rope, RopeSlice};
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

impl Pos {
    pub fn new(line: usize, col: usize) -> Self {
        Pos { line, col }
    }
}

#[derive(Clone, Debug)]
pub enum LineMeta {
    None,
    File {
        path: String,
        staged: bool,
    },
    Commit(String),
    Grep {
        path: String,
        line: usize,
        match_start: usize,
        match_end: usize,
    },
    LspCode {
        language: String,
        start: usize,
    },
    Path(PathBuf),
    Buf(String),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum BufKind {
    File,
    GitStatus,
    GitLog,
    GitDiff,
    GitBlame,
    Grep,
    Run,
    Terminal,
    Dired,
    List,
    Help,
    Image,
}

impl BufKind {
    /// Returns true if line numbers should be displayed for this buffer kind.
    pub fn shows_line_numbers(self) -> bool {
        !matches!(
            self,
            BufKind::Dired
                | BufKind::GitStatus
                | BufKind::GitLog
                | BufKind::GitDiff
                | BufKind::GitBlame
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImageRenderMode {
    Quadrants,
    Graphic,
}

/// Git gutter marks (0 = none).
pub const MARK_ADDED: u8 = 1;
pub const MARK_MODIFIED: u8 = 2;
pub const MARK_DELETED: u8 = 3;

struct Edit {
    start: Pos,
    removed: String,
    inserted: String,
    group: u64,
    before: Pos,
}

struct LineUndo {
    group: u64,
    before: String,
    after: String,
}

pub struct Buffer {
    pub name: String,
    pub path: Option<PathBuf>,
    pub sql_server: Option<String>,
    pub http_request: bool,
    pub sql_result: bool,
    pub sql_table_header_line: Option<usize>,
    pub syntax_start_line: Option<usize>,
    #[cfg(test)]
    pub lines: Vec<String>,
    text: Rope,
    pub modified: bool,
    pub cursor: Pos,
    pub mark: Option<Pos>,
    pub mark_active: bool,
    pub top: usize,
    pub left: usize,
    pub goal: Option<usize>,
    pub kind: BufKind,
    pub read_only: bool,
    pub ro_attempt: bool,
    pub version: u64,
    pub crlf: bool,
    pub final_nl: bool,
    pub mtime: Option<SystemTime>,
    pub file_size: Option<u64>,
    pub hl: Highlighter,
    pub meta: Vec<LineMeta>,
    pub use_tabs: bool,
    pub tab_width: usize,
    pub indent_unit: usize,
    pub git_marks: Vec<u8>,
    pub git_marks_version: u64,
    pub git_tracked: bool,
    pub group: u64,
    grouping: bool,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    line_undo: HashMap<usize, LineUndo>,
    saved_len: Option<usize>,
    pub image_data: Option<DynamicImage>,
    pub image_zoom: f32,
    pub image_pan_x: i32,
    pub image_pan_y: i32,
    pub image_render_mode: ImageRenderMode,
    pub image_graphic_dirty: bool,
    pub image_last_rendered_area: (u16, u16, u16, u16),
}

pub fn byte_of(s: &str, col: usize) -> usize {
    s.char_indices().nth(col).map(|(i, _)| i).unwrap_or(s.len())
}

fn line_content(slice: RopeSlice<'_>) -> String {
    let len = slice.len_chars();
    let content_len = if len > 0 && slice.char(len - 1) == '\n' {
        len - 1
    } else {
        len
    };
    slice.slice(..content_len).to_string()
}

pub fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn end_after(start: Pos, text: &str) -> Pos {
    let nl = text.matches('\n').count();

    if nl == 0 {
        Pos::new(start.line, start.col + text.chars().count())
    } else {
        Pos::new(
            start.line + nl,
            text.rsplit('\n').next().unwrap_or("").chars().count(),
        )
    }
}

impl Buffer {
    pub fn new(name: &str) -> Self {
        Buffer {
            name: name.to_string(),
            path: None,
            sql_server: None,
            http_request: false,
            sql_result: false,
            sql_table_header_line: None,
            syntax_start_line: None,
            #[cfg(test)]
            lines: vec![String::new()],
            text: Rope::new(),
            modified: false,
            cursor: Pos::default(),
            mark: None,
            mark_active: false,
            top: 0,
            left: 0,
            goal: None,
            kind: BufKind::File,
            read_only: false,
            ro_attempt: false,
            version: 0,
            crlf: false,
            final_nl: true,
            mtime: None,
            file_size: None,
            hl: Highlighter::plain(),
            meta: Vec::new(),
            use_tabs: false,
            tab_width: 4,
            indent_unit: 4,
            git_marks: Vec::new(),
            git_marks_version: u64::MAX,
            git_tracked: false,
            group: 0,
            grouping: false,
            undo: Vec::new(),
            redo: Vec::new(),
            line_undo: HashMap::new(),
            saved_len: Some(0),
            image_data: None,
            image_zoom: 1.0,
            image_pan_x: 0,
            image_pan_y: 0,
            image_render_mode: ImageRenderMode::Quadrants,
            image_graphic_dirty: true,
            image_last_rendered_area: (0, 0, 0, 0),
        }
    }

    #[cfg(test)]
    pub fn from_text(name: &str, text: &str) -> Self {
        let mut buffer = Buffer::new(name);
        buffer.set_text(text);
        buffer
    }

    /// Replace whole contents without recording undo (load / special buffers).
    pub fn set_text(&mut self, text: &str) {
        self.crlf = text.contains("\r\n");
        let normalized;
        let content = if self.crlf {
            normalized = text.replace("\r\n", "\n");
            normalized.as_str()
        } else {
            text
        };
        self.final_nl = content.ends_with('\n') || content.is_empty();

        let body = content.strip_suffix('\n').unwrap_or(content);
        self.text = Rope::from_str(body);
        #[cfg(test)]
        {
            self.lines = body.split('\n').map(|line| line.to_string()).collect();
        }

        self.undo.clear();
        self.redo.clear();
        self.line_undo.clear();
        self.saved_len = Some(0);
        self.modified = false;
        self.version += 1;
        self.hl.invalidate(0);
        self.cursor = self.clamp(self.cursor);
        self.detect_indent();
    }

    fn detect_indent(&mut self) {
        let (mut tabs, mut spaces) = (0, 0);

        for line in 0..self.line_count().min(500) {
            let line = self.line_text(line).unwrap_or_default();
            match line.chars().next() {
                Some('\t') => tabs += 1,
                Some(' ') => {
                    if line.starts_with("  ") {
                        spaces += 1;
                    }
                }
                _ => {}
            }
        }

        self.use_tabs = tabs > spaces;

        if !self.use_tabs && spaces > 0 {
            // Guess indent unit from the smallest non-zero indent.
            let min_indent = (0..self.line_count().min(500))
                .filter_map(|line| self.line_text(line))
                .filter(|line| line.starts_with(' '))
                .map(|line| line.len() - line.trim_start().len())
                .filter(|&indent| indent > 0)
                .min()
                .unwrap_or(4);

            self.indent_unit = if (2..=8).contains(&min_indent) {
                min_indent
            } else {
                4
            };
        }

        if let Some(file_name) = self
            .path
            .as_ref()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
        {
            if file_name == "Makefile"
                || file_name == "makefile"
                || file_name.ends_with(".go")
                || file_name.ends_with(".mk")
            {
                self.use_tabs = true;
            }
        }
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let mut buffer = Buffer::new(&name);
        buffer.path = Some(path.to_path_buf());

        // Check if it's an image
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_image = matches!(
            ext.as_str(),
            "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "bmp"
                | "ico"
                | "tiff"
                | "tif"
                | "avif"
                | "qoi"
        );

        if is_image {
            if let Ok(img) = image::open(path) {
                buffer.kind = BufKind::Image;
                buffer.image_data = Some(img);
                buffer.read_only = true;
                if let Ok(metadata) = std::fs::metadata(path) {
                    buffer.mtime = metadata.modified().ok();
                    buffer.file_size = Some(metadata.len());
                }
                return Ok(buffer);
            }
        }

        let file = std::fs::File::open(path)?;
        let mapping = if file.metadata()?.len() > 0 {
            // The mapping is detached before this editor replaces the file.
            Some(unsafe { memmap2::MmapOptions::new().map(&file)? })
        } else {
            None
        };
        let bytes = mapping.as_deref().unwrap_or(&[]);
        let binary = bytes.iter().take(8192).any(|&byte| byte == 0);
        let text = String::from_utf8_lossy(bytes);

        let first = text.lines().next().unwrap_or("").to_string();
        buffer.hl = Highlighter::detect(Some(path), &first);
        buffer.set_text(&text);
        drop(mapping);
        buffer.read_only = binary;
        if let Ok(metadata) = std::fs::metadata(path) {
            buffer.mtime = metadata.modified().ok();
            buffer.file_size = Some(metadata.len());
        }

        Ok(buffer)
    }

    pub fn redetect(&mut self) {
        let first = self.line_text(0).unwrap_or_default();
        self.hl = Highlighter::detect(self.path.as_deref(), &first);
        self.hl.invalidate(0);
    }

    pub fn text(&self) -> String {
        let mut text = self.text.to_string();
        if self.final_nl {
            text.push('\n');
        }
        text
    }

    pub fn append_line(&mut self, line: String) {
        let offset = self.text.len_chars();
        self.text.insert(offset, &format!("\n{line}"));
        #[cfg(test)]
        self.refresh_test_lines();
    }

    pub fn replace_line(&mut self, index: usize, line: String) {
        if index >= self.line_count() {
            return;
        }
        let start = self.text.line_to_char(index);
        let end = start + self.text.line(index).chars().count()
            - usize::from(self.text.line(index).to_string().ends_with('\n'));
        self.text.remove(start..end);
        self.text.insert(start, &line);
        #[cfg(test)]
        self.refresh_test_lines();
    }

    pub fn save(&mut self, path: Option<&Path>) -> io::Result<()> {
        let target = path
            .map(|path| path.to_path_buf())
            .or_else(|| self.path.clone())
            .ok_or_else(|| io::Error::other("no file name"))?;

        let add_final_nl = !self.final_nl && (self.line_count() > 1 || self.line_len(0) > 0);
        let mut file = std::fs::File::create(&target)?;
        for chunk in self.text.chunks() {
            if self.crlf {
                file.write_all(chunk.replace('\n', "\r\n").as_bytes())?;
            } else {
                file.write_all(chunk.as_bytes())?;
            }
        }
        if self.final_nl || add_final_nl {
            file.write_all(if self.crlf { b"\r\n" } else { b"\n" })?;
        }
        if add_final_nl {
            self.final_nl = true;
        }

        if let Ok(metadata) = std::fs::metadata(&target) {
            self.mtime = metadata.modified().ok();
            self.file_size = Some(metadata.len());
        }

        if self.path.as_deref() != Some(target.as_path()) {
            self.path = Some(target.clone());
            self.name = target
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            self.redetect();
        }

        self.saved_len = Some(self.undo.len());
        self.modified = false;

        Ok(())
    }

    // ------------------------------------------------------------ queries
    pub fn line_count(&self) -> usize {
        self.text.len_lines()
    }

    pub fn char_count(&self) -> usize {
        self.text.len_chars()
    }

    pub fn line_text(&self, line: usize) -> Option<String> {
        if line >= self.line_count() {
            return None;
        }
        Some(line_content(self.text.line(line)))
    }

    pub fn line_len(&self, line: usize) -> usize {
        if line >= self.line_count() {
            return 0;
        }
        let slice = self.text.line(line);
        let len = slice.len_chars();
        len - usize::from(len > 0 && slice.char(len - 1) == '\n')
    }

    pub fn clamp(&self, pos: Pos) -> Pos {
        let last_line = self.line_count().saturating_sub(1);
        let line = pos.line.min(last_line);

        Pos::new(line, pos.col.min(self.line_len(line)))
    }

    pub fn end(&self) -> Pos {
        let last_line = self.line_count().saturating_sub(1);
        Pos::new(last_line, self.line_len(last_line))
    }

    pub fn char_at(&self, pos: Pos) -> Option<char> {
        if pos.col >= self.line_len(pos.line) {
            return None;
        }
        self.text.line(pos.line).chars().nth(pos.col)
    }

    pub fn next_pos(&self, pos: Pos) -> Option<Pos> {
        if pos.col < self.line_len(pos.line) {
            Some(Pos::new(pos.line, pos.col + 1))
        } else if pos.line + 1 < self.line_count() {
            Some(Pos::new(pos.line + 1, 0))
        } else {
            None
        }
    }

    pub fn prev_pos(&self, pos: Pos) -> Option<Pos> {
        if pos.col > 0 {
            Some(Pos::new(pos.line, pos.col - 1))
        } else if pos.line > 0 {
            Some(Pos::new(pos.line - 1, self.line_len(pos.line - 1)))
        } else {
            None
        }
    }

    pub fn forward_word(&self, mut pos: Pos) -> Pos {
        loop {
            match self.char_at(pos) {
                Some(c) if is_word(c) => break,
                Some(_) => pos.col += 1,
                None => match self.next_pos(pos) {
                    Some(next) => pos = next,
                    None => return pos,
                },
            }
        }

        while let Some(c) = self.char_at(pos) {
            if is_word(c) {
                pos.col += 1;
            } else {
                break;
            }
        }

        pos
    }

    pub fn backward_word(&self, mut pos: Pos) -> Pos {
        loop {
            match self.prev_pos(pos) {
                None => return pos,
                Some(previous) => {
                    if self.char_at(previous).is_some_and(is_word) {
                        break;
                    }

                    pos = previous;
                }
            }
        }

        while let Some(previous) = self.prev_pos(pos) {
            if self.char_at(previous).is_some_and(is_word) {
                pos = previous;
            } else {
                break;
            }
        }

        pos
    }

    pub fn text_in(&self, a: Pos, b: Pos) -> String {
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        let (a, b) = (self.clamp(a), self.clamp(b));

        if a.line == b.line {
            let start = self.text.line_to_char(a.line) + a.col;
            let end = self.text.line_to_char(b.line) + b.col;
            return self.text.slice(start..end).to_string();
        }

        let start = self.text.line_to_char(a.line) + a.col;
        let end = self.text.line_to_char(b.line) + b.col;
        self.text.slice(start..end).to_string()
    }

    pub fn indent_of(&self, line: usize) -> String {
        self.line_text(line)
            .unwrap_or_default()
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect()
    }

    // ------------------------------------------------------------ editing
    fn raw_replace(&mut self, start: Pos, end: Pos, text: &str) -> Pos {
        let start_char = self.text.line_to_char(start.line) + start.col;
        let end_char = self.text.line_to_char(end.line) + end.col;
        self.text.remove(start_char..end_char);
        self.text.insert(start_char, text);
        #[cfg(test)]
        self.refresh_test_lines();
        self.version += 1;
        self.modified = true;
        self.hl.invalidate(start.line);

        end_after(start, text)
    }

    #[cfg(test)]
    fn refresh_test_lines(&mut self) {
        self.lines = self
            .text
            .lines()
            .map(|line| {
                let text = line.to_string();
                text.strip_suffix('\n').unwrap_or(&text).to_string()
            })
            .collect();
    }

    /// The single primitive all edits go through. Returns the end of the
    /// inserted text.
    ///
    /// Every successful primitive edit receives its own undo group unless an
    /// explicit transaction is active. Insert sessions and rectangular edits
    /// use transactions so a logical user action is undone atomically.
    pub fn replace(&mut self, start: Pos, end: Pos, text: &str) -> Pos {
        let (start, end) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };

        let (start, end) = (self.clamp(start), self.clamp(end));

        if self.read_only {
            self.ro_attempt = true;
            return start;
        }

        let removed = self.text_in(start, end);

        if removed.is_empty() && text.is_empty() {
            return start;
        }

        let line_undo = (start.line == end.line && !removed.contains('\n') && !text.contains('\n'))
            .then(|| (start.line, self.line_text(start.line).unwrap_or_default()));
        let edit_group = if self.grouping {
            self.group
        } else {
            self.group.saturating_add(1)
        };
        let before = self.cursor;
        let end_pos = self.raw_replace(start, end, text);

        if self.saved_len.is_some_and(|saved| self.undo.len() < saved) {
            self.saved_len = None;
        }

        if !self.grouping {
            self.group += 1;
        }

        if let Some((line, before_line)) = line_undo {
            let before = self
                .line_undo
                .get(&line)
                .filter(|undo| undo.group == edit_group)
                .map(|undo| undo.before.clone())
                .unwrap_or(before_line);
            self.line_undo.insert(
                line,
                LineUndo {
                    group: edit_group,
                    before,
                    after: self.line_text(line).unwrap_or_default(),
                },
            );
        } else {
            self.line_undo.clear();
        }

        self.undo.push(Edit {
            start,
            removed,
            inserted: text.to_string(),
            group: self.group,
            before,
        });

        self.redo.clear();

        end_pos
    }

    pub fn restore_line(&mut self, line: usize) -> bool {
        let Some(undo) = self.line_undo.get(&line) else {
            return false;
        };
        if undo.after != self.line_text(line).unwrap_or_default() || undo.before == undo.after {
            return false;
        }
        let before = undo.before.clone();
        let end = Pos::new(line, self.line_len(line));
        self.replace(Pos::new(line, 0), end, &before);
        self.line_undo.remove(&line);
        true
    }

    /// Group a sequence of primitive edits into one undo step.
    pub fn begin_undo_group(&mut self) {
        if !self.grouping {
            self.group += 1;
            self.grouping = true;
        }
    }

    pub fn end_undo_group(&mut self) {
        self.grouping = false;
    }

    pub fn is_undo_grouping(&self) -> bool {
        self.grouping
    }

    pub fn insert(&mut self, at: Pos, text: &str) -> Pos {
        self.replace(at, at, text)
    }

    pub fn delete(&mut self, a: Pos, b: Pos) {
        self.replace(a, b, "");
    }

    pub fn undo(&mut self) -> bool {
        let Some(group) = self.undo.last().map(|edit| edit.group) else {
            return false;
        };

        // Collect every edit belonging to this undo group. With the current
        // one-edit-per-group policy, this is normally exactly one edit, but
        // the loop remains correct if grouped edits are ever reintroduced.
        let mut batch = Vec::new();

        while self.undo.last().is_some_and(|edit| edit.group == group) {
            batch.push(self.undo.pop().unwrap());
        }

        // `batch` is newest-first. Undo must apply it newest-first.
        for edit in &batch {
            let end = end_after(edit.start, &edit.inserted);
            self.raw_replace(edit.start, end, &edit.removed);
        }

        // Redo must replay the edits in their original chronological order.
        for edit in batch.into_iter().rev() {
            self.redo.push(edit);
        }

        // The cursor returns to its position before the oldest edit in the
        // undone group.
        if let Some(oldest) = self.redo.last() {
            self.cursor = self.clamp(oldest.before);
        }

        self.modified = self.saved_len != Some(self.undo.len());

        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(group) = self.redo.last().map(|edit| edit.group) else {
            return false;
        };

        // Collect every edit belonging to this redo group. `redo` stores edits
        // in chronological order, but popping yields newest-first order.
        let mut batch = Vec::new();

        while self.redo.last().is_some_and(|edit| edit.group == group) {
            batch.push(self.redo.pop().unwrap());
        }

        let mut cursor = self.cursor;

        // Reapply in chronological order: the oldest edit first.
        for edit in batch.into_iter().rev() {
            let end = end_after(edit.start, &edit.removed);
            cursor = self.raw_replace(edit.start, end, &edit.inserted);

            self.undo.push(edit);
        }

        self.cursor = self.clamp(cursor);
        self.modified = self.saved_len != Some(self.undo.len());

        true
    }

    // ---------------------------------------------------------- searching
    pub fn smart_case(query: &str) -> bool {
        query.chars().any(|c| c.is_uppercase())
    }

    fn fold(c: char, case_sensitive: bool) -> char {
        if case_sensitive {
            c
        } else {
            c.to_lowercase().next().unwrap_or(c)
        }
    }

    fn find_in_line(
        &self,
        line: usize,
        query: &[char],
        case_sensitive: bool,
        from: usize,
        backward_before: Option<usize>,
    ) -> Option<usize> {
        let chars: Vec<char> = self
            .line_text(line)?
            .chars()
            .map(|c| Self::fold(c, case_sensitive))
            .collect();

        if query.is_empty() || chars.len() < query.len() {
            return None;
        }

        let last = chars.len() - query.len();

        match backward_before {
            None => (from..=last).find(|&index| chars[index..index + query.len()] == *query),
            Some(limit) => (0..=last.min(limit))
                .rev()
                .find(|&index| chars[index..index + query.len()] == *query),
        }
    }

    /// First match starting at or after `from`. Returns `(start, end)`.
    pub fn find_forward(&self, from: Pos, query: &str, wrap: bool) -> Option<(Pos, Pos)> {
        let case_sensitive = Self::smart_case(query);
        let query: Vec<char> = query
            .chars()
            .map(|c| Self::fold(c, case_sensitive))
            .collect();

        let line_count = self.line_count();
        let from = self.clamp(from);

        for offset in 0..=line_count {
            let line = from.line + offset;

            if line >= line_count && !wrap {
                break;
            }

            let line = line % line_count;
            let start_column = if offset == 0 { from.col } else { 0 };

            if let Some(column) =
                self.find_in_line(line, &query, case_sensitive, start_column, None)
            {
                return Some((Pos::new(line, column), Pos::new(line, column + query.len())));
            }
        }

        None
    }

    /// Last match whose start is strictly before `from`.
    pub fn find_backward(&self, from: Pos, query: &str, wrap: bool) -> Option<(Pos, Pos)> {
        let case_sensitive = Self::smart_case(query);
        let query: Vec<char> = query
            .chars()
            .map(|c| Self::fold(c, case_sensitive))
            .collect();

        let line_count = self.line_count();
        let from = self.clamp(from);

        for offset in 0..=line_count {
            if offset > from.line && !wrap {
                break;
            }

            let line = (from.line + line_count - (offset % line_count)) % line_count;

            let limit = if offset == 0 {
                if from.col == 0 {
                    continue;
                }

                from.col - 1
            } else {
                usize::MAX
            };

            if let Some(column) = self.find_in_line(line, &query, case_sensitive, 0, Some(limit)) {
                return Some((Pos::new(line, column), Pos::new(line, column + query.len())));
            }
        }

        None
    }

    // ------------------------------------------------------------ styling
    pub fn line_styles_with_text(
        &mut self,
        line: usize,
        current_line: &str,
    ) -> Option<Arc<[Style]>> {
        let text = &self.text;
        self.hl
            .line_styles_for_line(self.line_count(), line, current_line, |index| {
                Some(line_content(text.line(index)))
            })
    }

    pub fn line_styles_from_with_text(
        &mut self,
        start_line: usize,
        line: usize,
        current_line: &str,
    ) -> Option<Arc<[Style]>> {
        let relative_line = line.checked_sub(start_line)?;
        let line_count = self.line_count().saturating_sub(start_line);
        let text = &self.text;
        self.hl
            .line_styles_for_line(line_count, relative_line, current_line, |index| {
                Some(line_content(text.line(start_line + index)))
            })
    }

    pub fn set_special(&mut self, text: &str, meta: Vec<LineMeta>) {
        self.read_only = false;
        self.set_text(text);
        self.read_only = true;
        self.meta = meta;
        self.sql_result = false;
        self.sql_table_header_line = None;
        self.syntax_start_line = None;
        self.modified = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_and_undo() {
        let mut buffer = Buffer::from_text("t", "hello\nworld\n");

        buffer.insert(Pos::new(0, 5), ", there\nnew");
        assert_eq!(buffer.lines, vec!["hello, there", "new", "world"]);

        buffer.delete(Pos::new(0, 0), Pos::new(1, 1));
        assert_eq!(buffer.lines, vec!["ew", "world"]);

        assert!(buffer.undo());
        assert_eq!(buffer.lines, vec!["hello, there", "new", "world"]);

        assert!(buffer.undo());
        assert_eq!(buffer.lines, vec!["hello", "world"]);

        assert!(!buffer.modified);
        assert!(buffer.redo());
        assert_eq!(buffer.lines, vec!["hello, there", "new", "world"]);

        assert_eq!(buffer.text(), "hello, there\nnew\nworld\n");
    }

    #[test]
    fn delete_then_undo_restores_text() {
        let mut buffer = Buffer::from_text("t", "hello\n");
        buffer.insert(Pos::new(0, 5), "X");
        assert_eq!(buffer.lines[0], "helloX");

        buffer.delete(Pos::new(0, 5), Pos::new(0, 6));
        assert_eq!(buffer.lines[0], "hello");

        assert!(buffer.undo());
        assert_eq!(buffer.lines[0], "helloX");
    }

    #[test]
    fn delete_empty_line_and_undo() {
        let mut buffer = Buffer::from_text("t", "a\n\nb\n");
        buffer.delete(Pos::new(1, 0), Pos::new(2, 0));
        assert_eq!(buffer.lines, vec!["a", "b"]);

        assert!(buffer.undo());
        assert_eq!(buffer.lines, vec!["a", "", "b"]);
    }

    #[test]
    fn unicode_cols() {
        let mut buffer = Buffer::from_text("t", "açaí\n");
        buffer.insert(Pos::new(0, 2), "X");

        assert_eq!(buffer.lines[0], "açXaí");
        assert_eq!(buffer.text_in(Pos::new(0, 1), Pos::new(0, 4)), "çXa");
    }

    #[test]
    fn search() {
        let buffer = Buffer::from_text("t", "foo Bar\nbaz foo\n");

        let (start, end) = buffer.find_forward(Pos::new(0, 1), "foo", false).unwrap();
        assert_eq!((start, end), (Pos::new(1, 4), Pos::new(1, 7)));

        assert!(buffer.find_forward(Pos::new(1, 5), "foo", false).is_none());
        assert!(buffer.find_forward(Pos::new(1, 5), "foo", true).is_some());

        let (start, _) = buffer.find_backward(Pos::new(1, 4), "foo", false).unwrap();
        assert_eq!(start, Pos::new(0, 0));

        assert!(buffer.find_forward(Pos::new(0, 0), "bar", false).is_some());
        assert!(buffer.find_forward(Pos::new(0, 0), "bAr", false).is_none());
    }

    #[test]
    fn words() {
        let buffer = Buffer::from_text("t", "foo  bar_baz\nqux\n");

        assert_eq!(buffer.forward_word(Pos::new(0, 0)), Pos::new(0, 3));
        assert_eq!(buffer.forward_word(Pos::new(0, 3)), Pos::new(0, 12));
        assert_eq!(buffer.forward_word(Pos::new(0, 12)), Pos::new(1, 3));
        assert_eq!(buffer.backward_word(Pos::new(0, 12)), Pos::new(0, 5));
        assert_eq!(buffer.backward_word(Pos::new(1, 0)), Pos::new(0, 5));
    }

    #[test]
    fn crlf_roundtrip() {
        let mut buffer = Buffer::from_text("t", "a\r\nb\r\n");
        assert!(buffer.crlf);
        assert_eq!(buffer.lines, vec!["a", "b"]);

        let directory = std::env::temp_dir().join(format!("mgrs-{}", std::process::id()));

        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("x.txt");

        buffer.save(Some(&path)).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"a\r\nb\r\n");

        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn loaded_file_edit_and_save() {
        let path = std::env::temp_dir().join(format!(
            "ow-mapped-buffer-{}-{}.txt",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, "hello\nworld\n").unwrap();

        let mut buffer = Buffer::load(&path).unwrap();
        buffer.insert(Pos::new(1, 5), "!");
        buffer.save(None).unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello\nworld!\n");
        std::fs::remove_file(path).unwrap();
    }
}
