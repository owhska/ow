// Vim modal editing layer for ow

impl Editor {
    pub fn handle_vim_key(&mut self, key: Key) -> bool {
        let is_vertical = (self.buf().kind == BufKind::Dired || self.vim_mode != VimMode::Insert)
            && matches!(key.name.as_str(), "j" | "k" | "<up>" | "<down>");
        let is_wrapped_vertical = self.vim_pending == "g" && matches!(key.name.as_str(), "j" | "k");
        if !is_vertical {
            self.vim_goal_col = None;
            self.buf_mut().goal = None;
        }
        if !is_vertical && !is_wrapped_vertical {
            self.vim_display_goal_col = None;
        }
        if self.buf().kind == BufKind::Dired {
            let n = key.name.as_str();
            if n == ":" {
                return self.handle_vim_normal(key);
            }
            if n == "SPC" || self.vim_pending.starts_with("SPC") {
                return self.handle_vim_normal(key);
            }
            if n == "C-x" {
                return false;
            }
            if n == "C-h" {
                return false;
            }
            if n == "C-e" {
                return false;
            }
            if n.starts_with("M-") || n.starts_with("C-M-") {
                return false;
            }
            let meta = self.buf().meta.get(self.buf().cursor.line).cloned();
            let is_entry = self.buf().cursor.line > 1;
            let cur_dir = self.dired_current_dir().unwrap_or_else(|| self.cwd.clone());

            // ---- gg sequence ----
            if self.vim_pending == "g" {
                self.vim_pending.clear();
                if n == "g" {
                    let last_line = self.buf().line_count().saturating_sub(1);
                    self.buf_mut().cursor = Pos::new(1.min(last_line), 2);
                }
                return true;
            }

            match n {
                // --- File operations (differ from vim defaults) ---
                "c" => {
                    if is_entry {
                        if let Some(LineMeta::Path(p)) = meta.clone() {
                            self.copy_file(p);
                            return true;
                        }
                    }
                }
                "x" => {
                    if is_entry {
                        if let Some(LineMeta::Path(p)) = meta.clone() {
                            self.cut_file(p);
                            return true;
                        }
                    }
                }
                "p" => {
                    self.paste_file(cur_dir);
                    return true;
                }
                "%" => {
                    self.start_prompt(Prompt::new(
                        "Create (name or dir/): ",
                        PKind::DiredCreate(cur_dir),
                        None,
                    ));
                    return true;
                }
                "d" => {
                    if is_entry {
                        if let Some(LineMeta::Path(p)) = meta.clone() {
                            self.delete_file(p);
                            return true;
                        }
                    }
                }
                "r" => {
                    if is_entry {
                        if let Some(LineMeta::Path(p)) = meta.clone() {
                            let old_name = p
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .to_string();
                            let label = format!("Rename {} to: ", old_name);

                            self.start_prompt(Prompt::new(
                                &label,
                                PKind::DiredRename { dir: cur_dir, source: p },
                                None,
                            ));
                            return true;
                        }
                    }
                }
                "R" => {
                    self.dired_refresh();
                    return true;
                }

                // --- Vim-style navigation ---
                "j" | "<down>" => {
                    self.vim_move_vertical(true);
                    return true;
                }
                "k" | "<up>" => {
                    self.vim_move_vertical(false);
                    return true;
                }
                "l" | "<right>" | "RET" => {
                    self.visit_line();
                    return true;
                }
                "h" | "<left>" => {
                    // Go up to the parent directory.
                    if let Some(parent) = cur_dir.parent().map(|p| p.to_path_buf()) {
                        self.open_dir_at(&parent, Some(&cur_dir));
                    }
                    return true;
                }
                "G" => {
                    self.eob();
                    return true;
                }
                "g" => {
                    self.vim_pending = "g".to_string();
                    self.say("g-");
                    return true;
                }
                "C-f" | "C-d" => {
                    self.scroll_down();
                    return true;
                }
                "C-b" | "C-u" => {
                    self.scroll_up();
                    return true;
                }
                "q" => {
                    let i = self.cur;
                    self.kill_buffer_idx(i);
                    return true;
                }
                "n" => {
                    self.next_line();
                    return true;
                }

                // --- Let C-g through ---
                "C-g" => return false,

                // --- Block everything else ---
                _ => return true,
            }
        }

        match self.vim_mode {
            VimMode::Normal => self.handle_vim_normal(key),
            VimMode::Insert => self.handle_vim_insert(key),
            VimMode::Visual | VimMode::VisualLine | VimMode::VisualBlock => self.handle_vim_visual(key),
        }
    }

    // -------------------------------------------------------- Insert Mode
    fn vim_begin_insert_recording(&mut self, prefix: Option<char>) {
        self.vim_mode = VimMode::Insert;
        self.vim_recording_insert = true;
        self.vim_insert_record.clear();
        self.vim_insert_prefix = prefix;
        self.buf_mut().begin_undo_group();
    }

    fn handle_vim_insert(&mut self, key: Key) -> bool {
        let n = key.name.as_str();
        if self.vim_recording_insert && !matches!(n, "ESC" | "C-[")
            && !(matches!(n, "TAB" | "S-TAB")
                && (!self.completion.items.is_empty() || self.ai_suggestion.is_some()))
            && (key.ch.is_some() || matches!(n, "SPC" | "RET" | "DEL" | "TAB" | "S-TAB"))
        {
            self.vim_insert_record.push(key.clone());
        }

        if !self.vim_multi_cursors.is_empty() {
            if let Some(c) = key.ch.or_else(|| if n == "SPC" { Some(' ') } else { None }) {
                let mut positions = self.vim_multi_cursors.clone();
                positions.push(self.buf().cursor);
                positions.sort();
                positions.dedup();
                let main = self.buf().cursor;
                let b = self.buf_mut();
                for pos in positions.iter().rev() { b.insert(*pos, &c.to_string()); }
                let shifted = |pos: Pos| {
                    let before = positions.iter().filter(|p| p.line == pos.line && p.col <= pos.col).count();
                    Pos::new(pos.line, pos.col + before)
                };
                let new_main = shifted(main);
                self.vim_multi_cursors = positions.iter().filter(|p| **p != main).map(|p| shifted(*p)).collect();
                self.buf_mut().cursor = new_main;
                return true;
            }
            if !matches!(n, "ESC" | "C-[") { self.vim_multi_cursors.clear(); }
        }

        // Replace mode overwrites existing characters instead of inserting.
        if self.vim_replace_mode {
            match n {
                "ESC" | "C-[" => {
                    self.completion.clear();
                    self.vim_replace_mode = false;
                    self.vim_mode = VimMode::Normal;
                    if self.vim_recording_insert {
                        self.buf_mut().end_undo_group();
                        self.vim_recording_insert = false;
                        if !self.vim_insert_record.is_empty() || self.vim_insert_prefix.is_some() {
                            self.vim_last_insert = std::mem::take(&mut self.vim_insert_record);
                            self.vim_last_insert_prefix = self.vim_insert_prefix.take();
                        }
                    }
                    if self.buf().cursor.col > 0 { self.buf_mut().cursor.col -= 1; }
                    return true;
                }
                "RET" => {
                    self.newline_indent();
                    return true;
                }
                "DEL" => { self.backward_char(); return true; }
                _ => if let Some(c) = key.ch {
                    let b = self.buf_mut();
                    let at = b.cursor;
                    if let Some(next) = b.next_pos(at) {
                        b.delete(at, next);
                    }
                    b.insert(at, &c.to_string());
                    return true;
                }
            }
        }

        match n {
            "ESC" | "C-[" => {
                self.completion.clear();
                self.vim_mode = VimMode::Normal;
                self.vim_multi_cursors.clear();
                if self.vim_recording_insert {
                    self.buf_mut().end_undo_group();
                    self.vim_recording_insert = false;
                    if !self.vim_insert_record.is_empty() || self.vim_insert_prefix.is_some() {
                        self.vim_last_insert = std::mem::take(&mut self.vim_insert_record);
                        self.vim_last_insert_prefix = self.vim_insert_prefix.take();
                    } else {
                        self.vim_insert_prefix = None;
                    }
                }
                let b = self.buf_mut();
                if b.cursor.col > 0 {
                    b.cursor.col -= 1;
                }
                return true;
            }
            "RET" => {
                self.newline_indent();
                return true;
            }
            "DEL" => {
                // Auto-pair backspace: if between an empty pair (), {}, [], "", '', <>
                let b = self.buf_mut();

                if b.cursor.col > 0 && b.cursor.line < b.line_count() {
                    let line = b.line_text(b.cursor.line).unwrap_or_default();
                    let col = b.cursor.col;
                    let chars: Vec<char> = line.chars().collect();

                    if col <= chars.len() && col > 0 {
                        let prev = chars[col - 1];
                        let next = chars.get(col).copied();

                        let is_pair = matches!(
                            (prev, next),
                            ('(', Some(')'))
                                | ('{', Some('}'))
                                | ('[', Some(']'))
                                | ('"', Some('"'))
                                | ('\'', Some('\''))
                                | ('<', Some('>'))
                        );

                        if is_pair {
                            let at = Pos::new(b.cursor.line, col - 1);
                            let end = Pos::new(b.cursor.line, col + 1);

                            b.delete(at, end);
                            b.cursor = at;

                            return true;
                        }
                    }
                }

                self.delete_backward();
                return true;
            }
            "M-a" => {
                if self.accept_ai_suggestion() {
                    return true;
                }
            }
            "TAB" => {
                if !self.completion.items.is_empty() {
                    self.cycle_completion(true);
                    return true;
                }
                self.indent_tab();
                return true;
            }
            "S-TAB" => {
                if !self.completion.items.is_empty() {
                    self.cycle_completion(false);
                    return true;
                }
                self.unindent();
                return true;
            }

            // Arrow navigation remains available while inserting text.
            "<left>" => {
                let b = self.buf_mut();

                if b.cursor.col > 0 {
                    b.cursor.col -= 1;
                } else if b.cursor.line > 0 {
                    b.cursor.line -= 1;
                    b.cursor.col = b.line_len(b.cursor.line);
                }

                return true;
            }
            "<right>" => {
                let b = self.buf_mut();

                if let Some(next) = b.next_pos(b.cursor) {
                    b.cursor = next;
                }

                return true;
            }
            "<up>" => {
                let b = self.buf_mut();

                if b.cursor.line > 0 {
                    b.cursor.line -= 1;
                    b.cursor.col = b.cursor.col.min(b.line_len(b.cursor.line));
                }

                return true;
            }
            "<down>" => {
                let b = self.buf_mut();

                if b.cursor.line + 1 < b.line_count() {
                    b.cursor.line += 1;
                    b.cursor.col = b.cursor.col.min(b.line_len(b.cursor.line));
                }

                return true;
            }

            _ => {}
        }

        // Auto-pairing: inoremap ( ()<Left>, etc.
        if self.auto_pair {
            if let Some(c) = key.ch {
                let b = self.buf_mut();

                if b.cursor.line < b.line_count() {
                    let line = b.line_text(b.cursor.line).unwrap_or_default();
                    let chars: Vec<char> = line.chars().collect();

                    // If the user types a closing delimiter that is already in
                    // front of the cursor, skip over it instead of inserting it.
                    if b.cursor.col < chars.len()
                        && chars[b.cursor.col] == c
                        && matches!(c, ')' | '}' | ']' | '"' | '\'' | '>')
                    {
                        b.cursor.col += 1;
                        return true;
                    }
                }

                match c {
                    '(' => {
                        self.insert_pair("()");
                        return true;
                    }
                    '{' => {
                        self.insert_pair("{}");
                        return true;
                    }
                    '[' => {
                        self.insert_pair("[]");
                        return true;
                    }
                    '"' => {
                        self.insert_pair("\"\"");
                        return true;
                    }
                    '\'' => {
                        self.insert_pair("''");
                        return true;
                    }
                    '<' => {
                        self.insert_pair("<>");
                        return true;
                    }
                    _ => {}
                }
            }
        }

        // Return false so normal_key can run self-insert-command for regular chars.
        false
    }

    fn insert_pair(&mut self, pair: &str) {
        let b = self.buf_mut();
        let at = b.cursor;
        b.insert(at, pair);
        b.cursor.col += 1;
    }

    // -------------------------------------------------------- Visual Mode
    fn vim_move_vertical(&mut self, down: bool) {
        let cursor = self.buf().cursor;
        if self.vim_goal_col.is_none() {
            self.buf_mut().goal = None;
        }
        let goal = *self.vim_goal_col.get_or_insert(cursor.col);
        let last_line = self.buf().line_count().saturating_sub(1);
        let line = if down {
            cursor.line.saturating_add(1).min(last_line)
        } else {
            cursor.line.saturating_sub(1)
        };
        let buffer = self.buf_mut();
        buffer.cursor.line = line;
        buffer.cursor.col = goal.min(buffer.line_len(line));
    }

    fn vim_move_wrapped_line(&mut self, down: bool, count: usize) {
        if !self.wrap {
            for _ in 0..count.max(1) {
                self.vim_move_vertical(down);
            }
            return;
        }

        let width = self.text_w.saturating_sub(4).max(1);
        let buffer = self.buf();
        let mut visual_lines = Vec::new();
        for line_index in 0..buffer.line_count() {
            let line = buffer.line_text(line_index).unwrap_or_default();
            for (start, end) in crate::editor::wrap_segments(&line, buffer.tab_width, width) {
                visual_lines.push((line_index, start, end));
            }
        }
        if visual_lines.is_empty() {
            return;
        }

        let cursor = buffer.cursor;
        let line = buffer.line_text(cursor.line).unwrap_or_default();
        let display_column = crate::editor::display_col(&line, cursor.col, buffer.tab_width);
        let current = visual_lines
            .iter()
            .enumerate()
            .find(|(index, (line_index, start, end))| {
                let last_segment = visual_lines
                    .get(index + 1)
                    .is_none_or(|(next_line, _, _)| *next_line != cursor.line);
                *line_index == cursor.line
                    && display_column >= *start
                    && (display_column < *end || (last_segment && display_column <= *end))
            })
            .map(|(index, _)| index)
            .unwrap_or_else(|| {
                visual_lines.iter().rposition(|(line_index, _, _)| *line_index == cursor.line).unwrap_or(0)
            });
        let goal = *self.vim_display_goal_col.get_or_insert(display_column.saturating_sub(visual_lines[current].1));
        let target = if down {
            current.saturating_add(count).min(visual_lines.len() - 1)
        } else {
            current.saturating_sub(count)
        };
        let (target_line, start, end) = visual_lines[target];
        let target_display = start.saturating_add(goal).min(end);
        let target_text = self.buf().line_text(target_line).unwrap_or_default();
        let col = crate::editor::col_from_display(&target_text, target_display, self.buf().tab_width);
        self.buf_mut().cursor = Pos::new(target_line, col);
    }

    fn vim_word_forward_big(&self, mut position: Pos, count: usize) -> Pos {
        let buffer = self.buf();
        for _ in 0..count.max(1) {
            while buffer.char_at(position).is_some_and(|c| !c.is_whitespace()) {
                let Some(next) = buffer.next_pos(position) else { break };
                position = next;
            }
            while buffer.char_at(position).is_some_and(char::is_whitespace) {
                let Some(next) = buffer.next_pos(position) else { break };
                position = next;
            }
        }
        position
    }

    fn vim_word_backward_big(&self, mut position: Pos, count: usize) -> Pos {
        let buffer = self.buf();
        for _ in 0..count.max(1) {
            if let Some(previous) = buffer.prev_pos(position) {
                position = previous;
            }
            while buffer.char_at(position).is_some_and(char::is_whitespace) {
                let Some(previous) = buffer.prev_pos(position) else { break };
                position = previous;
            }
            while let Some(previous) = buffer.prev_pos(position) {
                if buffer.char_at(previous).is_none_or(char::is_whitespace) {
                    break;
                }
                position = previous;
            }
        }
        position
    }

    fn vim_word_end_backward(&self, mut position: Pos, count: usize, big: bool) -> Pos {
        let buffer = self.buf();
        let class = |character: char| {
            if character.is_whitespace() {
                0
            } else if big || crate::buffer::is_word(character) {
                1
            } else {
                2
            }
        };
        for _ in 0..count.max(1) {
            if let Some(previous) = buffer.prev_pos(position) {
                position = previous;
            }
            while buffer.char_at(position).is_some_and(char::is_whitespace) {
                let Some(previous) = buffer.prev_pos(position) else { break };
                position = previous;
            }
            let Some(current) = buffer.char_at(position) else { continue };
            let current_class = class(current);
            while let Some(next) = buffer.next_pos(position) {
                if !buffer.char_at(next).is_some_and(|character| class(character) == current_class) {
                    break;
                }
                position = next;
            }
        }
        position
    }

    pub(crate) fn vim_scroll_half_page(&mut self, down: bool) {
        let amount = (self.text_h.saturating_sub(2) / 2).max(1);
        let buffer = self.buf_mut();
        let last = buffer.line_count().saturating_sub(1);
        if down {
            buffer.top = buffer.top.saturating_add(amount).min(last);
            buffer.cursor.line = buffer.cursor.line.saturating_add(amount).min(last);
        } else {
            buffer.top = buffer.top.saturating_sub(amount);
            buffer.cursor.line = buffer.cursor.line.saturating_sub(amount);
        }
        buffer.cursor.col = buffer.cursor.col.min(buffer.line_len(buffer.cursor.line));
    }

    fn vim_restore_line(&mut self) {
        let line = self.buf().cursor.line;
        if self.buf_mut().restore_line(line) {
            self.buf_mut().cursor = Pos::new(line, 0);
            self.say("Restored line");
        } else {
            self.say("No recent single-line change to restore");
        }
    }

    fn vim_jump_declaration(&mut self, global: bool) {
        let Some(identifier) = self.word_under_cursor() else {
            self.say("No identifier under cursor");
            return;
        };
        let cursor_line = self.buf().cursor.line;
        let mut declarations = Vec::new();
        for line_index in 0..self.buf().line_count() {
            let line = self.buf().line_text(line_index).unwrap_or_default();
            let characters: Vec<char> = line.chars().collect();
            let needle: Vec<char> = identifier.chars().collect();
            let Some(column) = find_identifier(&characters, &needle) else { continue };
            if is_declaration_line(&characters, column, needle.len()) {
                declarations.push((line_index, column));
            }
        }
        let location = if global {
            declarations.first().copied()
        } else {
            declarations
                .iter()
                .copied()
                .filter(|(line, _)| *line <= cursor_line)
                .last()
                .or_else(|| declarations.first().copied())
        };
        if let Some((line, col)) = location {
            self.buf_mut().cursor = Pos::new(line, col);
        } else {
            self.say(format!("No declaration found for {identifier} in this file"));
        }
    }

    fn vim_join_line(&mut self, count: usize) {
        let line = self.buf().cursor.line;
        self.buf_mut().begin_undo_group();
        for _ in 0..count.max(1) {
            if line + 1 >= self.buf().line_count() {
                break;
            }
            let end = Pos::new(line, self.buf().line_len(line));
            self.buf_mut().delete(end, Pos::new(line + 1, 0));
        }
        let col = self.buf().cursor.col.min(self.buf().line_len(line));
        self.buf_mut().cursor = Pos::new(line, col);
        self.buf_mut().end_undo_group();
    }

    fn vim_reflow_paragraph(&mut self) {
        let buffer = self.buf();
        let mut first = buffer.cursor.line;
        let mut last = buffer.cursor.line;
        while first > 0 && buffer.line_text(first - 1).is_some_and(|line| !line.trim().is_empty()) {
            first -= 1;
        }
        while last + 1 < buffer.line_count()
            && buffer.line_text(last + 1).is_some_and(|line| !line.trim().is_empty())
        {
            last += 1;
        }
        let lines = (first..=last)
            .filter_map(|line| buffer.line_text(line))
            .collect::<Vec<_>>();
        let indentation = lines.first().map(|line| {
            line.chars().take_while(|character| character.is_whitespace()).collect::<String>()
        }).unwrap_or_default();
        let words = lines.iter().flat_map(|line| line.split_whitespace()).collect::<Vec<_>>();
        let width = if self.text_w > 0 {
            self.text_w.saturating_sub(indentation.chars().count() + 4).max(1)
        } else {
            76
        };
        let mut output = Vec::new();
        let mut current = indentation.clone();
        for word in words {
            let separator = usize::from(current.trim() != "");
            if current.chars().count() + separator + word.chars().count() > width
                && current.trim() != ""
            {
                output.push(std::mem::replace(&mut current, indentation.clone()));
            }
            if current.trim() != "" {
                current.push(' ');
            }
            current.push_str(word);
        }
        if !current.trim().is_empty() || output.is_empty() {
            output.push(current);
        }
        let replacement = output.join("\n");
        let append_newline = last + 1 < buffer.line_count();
        let start = Pos::new(first, 0);
        let end = if append_newline { Pos::new(last + 1, 0) } else { buffer.end() };
        let cursor_col = buffer.cursor.col;
        let replacement = if append_newline {
            format!("{replacement}\n")
        } else {
            replacement
        };
        let buffer = self.buf_mut();
        buffer.begin_undo_group();
        buffer.delete(start, end);
        buffer.insert(start, &replacement);
        buffer.cursor = Pos::new(first, cursor_col.min(buffer.line_len(first)));
        buffer.end_undo_group();
    }

    fn vim_word_end_forward(&self, mut position: Pos, count: usize, big: bool) -> Pos {
        let buffer = self.buf();
        let class = |character: char| {
            if character.is_whitespace() {
                0
            } else if big || crate::buffer::is_word(character) {
                1
            } else {
                2
            }
        };
        for iteration in 0..count.max(1) {
            if iteration > 0 {
                if let Some(next) = buffer.next_pos(position) {
                    position = next;
                }
            }
            while buffer.char_at(position).is_some_and(char::is_whitespace) {
                let Some(next) = buffer.next_pos(position) else { break };
                position = next;
            }
            let Some(current) = buffer.char_at(position) else { continue };
            let current_class = class(current);
            while let Some(next) = buffer.next_pos(position) {
                if !buffer.char_at(next).is_some_and(|character| class(character) == current_class) {
                    break;
                }
                position = next;
            }
        }
        position
    }

    fn vim_move_to_last_nonblank(&mut self) {
        let buffer = self.buf_mut();
        let text = buffer.line_text(buffer.cursor.line).unwrap_or_default();
        buffer.cursor.col = text.chars()
            .enumerate()
            .filter(|(_, character)| !character.is_whitespace())
            .map(|(column, _)| column)
            .last()
            .unwrap_or(0);
    }

    fn vim_move_to_screen_middle(&mut self) {
        let height = self.text_h.max(1);
        let buffer = self.buf_mut();
        let line = buffer.top.saturating_add(height / 2).min(buffer.line_count().saturating_sub(1));
        buffer.cursor.line = line;
        buffer.cursor.col = buffer.cursor.col.min(buffer.line_len(line));
    }

    fn vim_apply_screen_position(&mut self, command: &str) {
        let height = self.text_h.max(1);
        match command {
            "z" => {
                let buffer = self.buf_mut();
                buffer.top = buffer.cursor.line.saturating_sub(height / 2);
            }
            "t" => {
                let buffer = self.buf_mut();
                buffer.top = buffer.cursor.line;
            }
            "b" => {
                let buffer = self.buf_mut();
                buffer.top = buffer.cursor.line.saturating_sub(height.saturating_sub(1));
            }
            _ => self.say("Unsupported screen position"),
        }
    }

    fn vim_transform_visual(&mut self, operation: char) {
        if self.vim_mode == VimMode::VisualBlock {
            let Some((first, last, left, right)) = self.vim_block_bounds() else { return };
            self.buf_mut().begin_undo_group();
            for line in (first..=last).rev() {
                let length = self.buf().line_len(line);
                let start = left.min(length);
                let end = (right + 1).min(length);
                if start >= end {
                    continue;
                }
                let text = self.buf().text_in(Pos::new(line, start), Pos::new(line, end));
                let replacement = transform_case(&text, operation);
                let buffer = self.buf_mut();
                buffer.delete(Pos::new(line, start), Pos::new(line, end));
                buffer.insert(Pos::new(line, start), &replacement);
            }
            self.buf_mut().end_undo_group();
            let col = left.min(self.buf().line_len(first));
            self.buf_mut().cursor = Pos::new(first, col);
        } else {
            let buffer = self.buf();
            let Some(mark) = buffer.mark else { return };
            let cursor = buffer.cursor;
            let (start, end) = if self.vim_mode == VimMode::VisualLine {
                let first = mark.line.min(cursor.line);
                let last = mark.line.max(cursor.line);
                (
                    Pos::new(first, 0),
                    if last + 1 < buffer.line_count() {
                        Pos::new(last + 1, 0)
                    } else {
                        buffer.end()
                    },
                )
            } else {
                let (start, mut end) = if mark <= cursor { (mark, cursor) } else { (cursor, mark) };
                if let Some(next) = buffer.next_pos(end) {
                    end = next;
                }
                (start, end)
            };
            let text = buffer.text_in(start, end);
            let replacement = transform_case(&text, operation);
            let buffer = self.buf_mut();
            buffer.begin_undo_group();
            buffer.delete(start, end);
            buffer.insert(start, &replacement);
            buffer.end_undo_group();
            buffer.cursor = start;
        }
        self.buf_mut().mark_active = false;
        self.vim_mode = VimMode::Normal;
    }

    fn handle_vim_visual(&mut self, key: Key) -> bool {
        let n = key.name.as_str();

        if self.vim_pending == "z" {
            self.vim_pending.clear();
            self.vim_apply_screen_position(n);
            return true;
        }
        if self.vim_pending == "g" {
            self.vim_pending.clear();
            match n {
                "e" | "E" => {
                    let position = self.vim_word_end_backward(self.buf().cursor, 1, n == "E");
                    self.buf_mut().cursor = position;
                    return true;
                }
                "j" | "k" => {
                    self.vim_move_wrapped_line(n == "j", 1);
                    return true;
                }
                "_" => {
                    self.vim_move_to_last_nonblank();
                    return true;
                }
                "~" => {
                    self.vim_transform_visual('~');
                    return true;
                }
                _ => {}
            }
        } else if n == "g" {
            self.vim_pending = "g".to_string();
            return true;
        }

        if self.vim_pending == "SPC" || self.vim_pending == "SPC c" {
            let chord = format!("{} {}", self.vim_pending, n);
            match chord.as_str() {
                "SPC c" => {
                    self.vim_pending = chord;
                    self.say("SPC c -");
                    return true;
                }
                "SPC c m" => {
                    self.vim_pending.clear();
                    self.comment_dwim();
                    self.vim_mode = VimMode::Normal;
                    return true;
                }
                _ => self.vim_pending.clear(),
            }

        }
        if n == "SPC" {
            self.vim_pending = "SPC".to_string();
            self.say("SPC -");
            return true;
        }

        match n {
            "v" if self.vim_mode == VimMode::VisualBlock => { self.vim_mode = VimMode::Visual; return true; }
            "V" if self.vim_mode == VimMode::VisualBlock => { self.vim_mode = VimMode::VisualLine; return true; }
            "C-v" if self.vim_mode == VimMode::VisualBlock => { self.vim_mode = VimMode::Visual; return true; }
            "ESC" | "C-[" | "C-g" => {
                self.vim_mode = VimMode::Normal;
                self.buf_mut().mark_active = false;
                return true;
            }
            "o" | "O" => {
                let buffer = self.buf_mut();
                if let Some(mark) = buffer.mark {
                    buffer.mark = Some(buffer.cursor);
                    buffer.cursor = mark;
                }
                return true;
            }
            "u" | "U" => {
                self.vim_transform_visual(if n == "u" { 'u' } else { 'U' });
                return true;
            }
            "~" => {
                self.vim_transform_visual('~');
                return true;
            }

            // Move selected lines: K and J as requested.
            "K" => {
                self.move_selected_lines(true);
                return true;
            }
            "J" => {
                self.move_selected_lines(false);
                return true;
            }

            // Delete selection.
            "d" | "x" => {
                if self.vim_mode == VimMode::VisualBlock { self.vim_block_delete(false); }
                else { self.delete_visual_selection(); }
                self.vim_mode = VimMode::Normal;
                return true;
            }

            // Change selection.
            "c" => {
                if self.vim_mode == VimMode::VisualBlock {
                    let bounds = self.vim_block_bounds();
                    self.buf_mut().begin_undo_group();
                    self.vim_block_delete(true);
                    if let Some((lo, hi, left, _)) = bounds {
                        self.vim_multi_cursors = (lo + 1..=hi).map(|line| Pos::new(line, left.min(self.buf().line_len(line)))).collect();
                    }
                } else {
                    self.buf_mut().begin_undo_group();
                    self.delete_visual_selection();
                }
                self.vim_begin_insert_recording(None);
                return true;
            }

            // Yank selection.
            "y" => {
                if self.vim_mode == VimMode::VisualBlock { self.vim_block_yank(); }
                else { self.yank_visual_selection(); }
                self.vim_mode = VimMode::Normal;
                self.copy_to_system_clipboard();
                return true;
            }
            "p" | "P" if self.vim_mode != VimMode::VisualBlock => {
                self.vim_replace_visual_selection();
                return true;
            }
            ">" => {
                self.vim_shift_visual_indent(true);
                return true;
            }
            "<" => {
                self.vim_shift_visual_indent(false);
                return true;
            }
            "=" => {
                let Some(mark) = self.buf().mark else { return true; };
                let cursor = self.buf().cursor;
                self.vim_indent_lines(mark.line.min(cursor.line), mark.line.max(cursor.line));
                self.vim_mode = VimMode::Normal;
                return true;
            }

            // Movements.
            "h" | "<left>" => {
                self.backward_char();
                return true;
            }
            "j" | "<down>" => {
                self.vim_move_vertical(true);
                return true;
            }
            "k" | "<up>" => {
                self.vim_move_vertical(false);
                return true;
            }
            "l" | "<right>" => {
                self.forward_char();
                return true;
            }
            "w" => {
                self.vim_forward_word();
                return true;
            }
            "W" => {
                let position = self.vim_word_forward_big(self.buf().cursor, 1);
                self.buf_mut().cursor = position;
                return true;
            }
            "b" => {
                let cursor = self.buf().cursor;
                self.bwd_word();
                if self.buf().cursor == cursor {
                    self.say("Beginning of buffer");
                }
                return true;
            }
            "B" => {
                let position = self.vim_word_backward_big(self.buf().cursor, 1);
                self.buf_mut().cursor = position;
                return true;
            }
            "e" => {
                self.vim_forward_end_word();
                return true;
            }
            "E" => {
                let position = self.vim_word_end_forward(self.buf().cursor, 1, true);
                self.buf_mut().cursor = position;
                return true;
            }
            "M" => {
                self.vim_move_to_screen_middle();
                return true;
            }
            "{" => {
                self.backward_paragraph();
                return true;
            }
            "}" => {
                self.forward_paragraph();
                return true;
            }
            "z" => {
                self.vim_pending = "z".to_string();
                return true;
            }

            // Page navigation is Vim-owned; never reuse Emacs cursor motions.
            "C-f" => {
                self.vim_scroll_half_page(true);
                return true;
            }
            "C-d" => {
                self.scroll_down();
                return true;
            }
            "C-b" | "C-u" => {
                if n == "C-b" {
                    self.vim_scroll_half_page(false);
                } else {
                    self.scroll_up();
                }
                return true;
            }

            "0" | "<home>" => {
                self.bol();
                return true;
            }
            "$" | "<end>" | "L" | "S-l" => {
                self.eol();
                return true;
            }
            "^" | "H" | "S-h" => {
                self.back_to_indentation();
                return true;
            }
            "G" => {
                self.eob();
                return true;
            }

            _ => {}
        }

        true
    }

    fn vim_replace_visual_selection(&mut self) {
        let text = match self.vim_register.take() {
            Some(reg) if matches!(reg, '+' | '*') => crate::clipboard::get_clipboard(),
            Some(reg) => self.vim_registers.get(&reg).cloned(),
            None => self.vim_registers
                .get(&'0')
                .cloned()
                .or_else(|| crate::clipboard::get_clipboard())
                .or_else(|| self.kill_ring.last().cloned()),
        };
        let Some(text) = text else {
            self.say("Register is empty");
            return;
        };

        self.delete_visual_selection();
        self.insert_yank(&text);
        self.vim_mode = VimMode::Normal;
    }

    fn vim_shift_visual_indent(&mut self, right: bool) {
        let Some(mark) = self.buf().mark else { return; };
        if self.buf().read_only {
            self.say("Buffer is read-only");
            return;
        }

        let cursor = self.buf().cursor;
        let first = mark.line.min(cursor.line);
        let last = mark.line.max(cursor.line);
        let unit = self.indent_unit_str();
        let old_cursor_indent = self.buf().indent_of(cursor.line).chars().count();
        let old_mark_indent = self.buf().indent_of(mark.line).chars().count();
        self.buf_mut().group += 1;

        for line in first..=last {
            let text = self.buf().line_text(line).unwrap_or_default();
            if right {
                if !text.is_empty() {
                    self.buf_mut().insert(Pos::new(line, 0), &unit);
                }
            } else {
                let indent = self.buf().indent_of(line);
                let remove = if indent.starts_with('\t') {
                    1
                } else {
                    indent.chars().take(self.buf().indent_unit.max(1)).count()
                };
                if remove > 0 {
                    self.buf_mut().delete(Pos::new(line, 0), Pos::new(line, remove));
                }
            }
        }

        let new_cursor_indent = self.buf().indent_of(cursor.line).chars().count();
        let new_mark_indent = self.buf().indent_of(mark.line).chars().count();
        let adjust = |pos: Pos, old: usize, new: usize| {
            let col = if pos.col <= old {
                new
            } else {
                new + pos.col - old
            };
            Pos::new(pos.line, col)
        };
        let b = self.buf_mut();
        b.cursor = b.clamp(adjust(cursor, old_cursor_indent, new_cursor_indent));
        b.mark = Some(b.clamp(adjust(mark, old_mark_indent, new_mark_indent)));
        b.mark_active = true;
        self.say(if right { "Indented selection" } else { "Unindented selection" });
    }

    // -------------------------------------------------------- Normal Mode
    fn handle_vim_normal(&mut self, key: Key) -> bool {
        let n = key.name.as_str();

        if self.vim_pending == "z" {
            self.vim_pending.clear();
            self.vim_apply_screen_position(n);
            return true;
        }

        // Conflict navigation: ]c / [c.
        if self.vim_pending == "]" || self.vim_pending == "[" {
            let forward = self.vim_pending == "]";
            self.vim_pending.clear();
            if n == "c" {
                self.vim_jump_conflict(forward);
            } else if n == "d" {
                self.lsp_diagnostic_jump(forward);
            }
            return true;
        }

        // Multi-key Vim commands: marks, find motions and register selection.
        if matches!(self.vim_pending.as_str(), "mark-set" | "mark-jump" | "mark-line" | "find-f" | "find-F" | "find-t" | "find-T" | "register") {
            let pending = std::mem::take(&mut self.vim_pending);
            if let Some(c) = key.ch {
                match pending.as_str() {
                    "mark-set" if c.is_ascii_lowercase() => { self.vim_marks.insert(c, self.buf().cursor); self.say(format!("Mark {c} set")); }
                    "mark-jump" | "mark-line" if c.is_ascii_lowercase() => {
                        if let Some(p) = self.vim_marks.get(&c).copied() {
                            self.buf_mut().cursor = if pending == "mark-line" { Pos::new(p.line, 0) } else { p };
                        } else { self.say(format!("Unknown mark: {c}")); }
                    }
                    "find-f" | "find-F" | "find-t" | "find-T" => {
                        let direction = if pending == "find-f" || pending == "find-t" { 1 } else { -1 };
                        let till = pending == "find-t" || pending == "find-T";
                        self.vim_last_find = Some((c, if direction > 0 { if till {'t'} else {'f'} } else if till {'T'} else {'F'}));
                                let found = self.vim_find_char(c, direction, till);
                                self.say(if found { "" } else { "Character not found on line" });
                    }
                    "register" => {
                        if c.is_ascii_alphanumeric() || matches!(c, '+' | '*') { self.vim_register = Some(c); }
                    }
                    _ => {}
                }
            }
            return true;
        }

        if self.vim_replace_mode {
            match n {
                "ESC" | "C-[" => { self.vim_replace_mode = false; self.vim_mode = VimMode::Normal; return true; }
                "RET" => { self.newline_indent(); return true; }
                "DEL" => { self.backward_char(); return true; }
                _ => if let Some(c) = key.ch {
                    let b = self.buf_mut();
                    let at = b.cursor;
                    if let Some(next) = b.next_pos(at) { b.group += 1; b.delete(at, next); b.insert(at, &c.to_string()); }
                    else { b.insert(at, &c.to_string()); }
                    return true;
                }
            }
        }

        // While a leader sequence (SPC ...) is pending, skip these single-key
        // commands so keys like f/t/m/n reach the leader table below.
        let leader_pending = self.vim_pending.starts_with("SPC");
        if !leader_pending && n == "[" && self.vim_op == Some('d') {
            self.vim_op = None;
            self.vim_count = 0;
            self.vim_operator_count = 0;
            self.lsp_diagnostic_jump(false);
            return true;
        }
        match if leader_pending { "" } else { n } {
            "]" | "[" => { self.vim_pending = n.to_string(); return true; }
            "m" => { self.vim_pending = "mark-set".into(); return true; }
            "'" => { self.vim_pending = "mark-line".into(); return true; }
            "`" => { self.vim_pending = "mark-jump".into(); return true; }
            "\"" => { self.vim_pending = "register".into(); return true; }
            "f" => { self.vim_pending = "find-f".into(); self.say("f: "); return true; }
            "F" => { self.vim_pending = "find-F".into(); self.say("F: "); return true; }
            "t" => { self.vim_pending = "find-t".into(); self.say("t: "); return true; }
            "T" => { self.vim_pending = "find-T".into(); self.say("T: "); return true; }
            ";" => { if let Some((c, kind)) = self.vim_last_find { let dir = if kind == 'f' || kind == 't' {1} else {-1}; self.vim_find_char(c, dir, kind == 't' || kind == 'T'); } return true; }
            "," => { if let Some((c, kind)) = self.vim_last_find { let dir = if kind == 'f' || kind == 't' {-1} else {1}; self.vim_find_char(c, dir, kind == 't' || kind == 'T'); } return true; }
            "n" | "N" => {
                if !self.last_search.is_empty() {
                    let forward = if n == "n" { self.last_search_forward } else { !self.last_search_forward };
                    let cur = self.buf().cursor;
                    let found = if forward {
                        // começa uma coluna depois, para não achar o match onde já está
                        let from = Pos::new(cur.line, cur.col + 1);
                        self.buf().find_forward(from, &self.last_search, true)
                    } else {
                        self.buf().find_backward(cur, &self.last_search, true)
                    };
                    if let Some((a, e)) = found {
                        self.buf_mut().cursor = a;
                        self.search_highlight = Some((self.cur, a, e));
                    }
                }
                return true;
            }
            "%" => { self.vim_match_pair(); return true; }
            "R" => { self.vim_begin_insert_recording(Some('R')); self.vim_replace_mode = true; self.say("REPLACE -- INSERT -- (ESC to exit)"); return true; }
            "C-n" => { self.vim_select_all_occurrences(); return true; }
            "." => { self.vim_repeat_last_insert(); return true; }
            "*" | "#" => {
                if let Some(word) = self.word_under_cursor() {
                    self.last_search = word.clone();
                    self.last_search_forward = n == "*";
                    let cur = self.buf().cursor;
                    let found = if n == "*" {
                        let from = Pos::new(cur.line, cur.col + 1);
                        self.buf().find_forward(from, &word, true)
                    } else {
                        self.buf().find_backward(cur, &word, true)
                    };
                    if let Some((a, e)) = found {
                        self.buf_mut().cursor = a;
                        self.search_highlight = Some((self.cur, a, e));
                    }
                }
                return true;
            }
            _ => {}
        }

        // Vim count prefix (e.g. 3j, 2dw, 4yy). Zero remains a motion.
        if !leader_pending && self.vim_op.is_none() && n.len()==1 && n.chars().next().is_some_and(|c| c.is_ascii_digit() && (c!='0' || self.vim_count>0)) {
            let digit=n.parse::<usize>().unwrap_or(0);
            if self.vim_count < 1_000_000 { self.vim_count=self.vim_count.saturating_mul(10).saturating_add(digit); }
            return true;
        }

        // 1. If replace character is pending: r <char>
        if self.vim_replace_next {
            self.vim_replace_next = false;

            if let Some(c) = key.ch {
                let b = self.buf_mut();

                if b.cursor.line < b.line_count() {
                    let at = b.cursor;

                    if let Some(next) = b.next_pos(at) {
                        b.group += 1;
                        b.delete(at, next);
                        b.insert(at, &c.to_string());
                        b.cursor = at;
                    }
                }
            } else if n == "RET" {
                let b = self.buf_mut();
                let at = b.cursor;

                if let Some(next) = b.next_pos(at) {
                    b.group += 1;
                    b.delete(at, next);
                    b.insert(at, "\n");
                    b.cursor = at;
                }
            }

            return true;
        }

        // 2. Composable Vim operators: d/c/y + motions, counts and text objects.
        if let Some(op) = self.vim_op {
            if n.len()==1 && n.chars().next().is_some_and(|c| c.is_ascii_digit() && (c!='0' || self.vim_count>0)) {
                let digit=n.parse::<usize>().unwrap_or(0);
                if self.vim_count < 1_000_000 { self.vim_count=self.vim_count.saturating_mul(10).saturating_add(digit); }
                return true;
            }
            if n == "ESC" || n == "C-[" {
                self.vim_op = None;
                self.vim_pending.clear();
                self.vim_count = 0;
                self.vim_operator_count = 0;
                return true;
            }
            if self.vim_pending == "op-g" {
                self.vim_pending.clear();
                let start = self.buf().cursor;
                let count = self.vim_operator_count.max(1) * self.vim_count.max(1);
                let (end, linewise) = match n {
                    "g" => (Pos::new(0, 0), true),
                    "_" => {
                        let text = self.buf().line_text(start.line).unwrap_or_default();
                        let col = text.chars().enumerate()
                            .filter(|(_, character)| !character.is_whitespace())
                            .map(|(column, _)| column)
                            .last()
                            .unwrap_or(start.col);
                        let end = Pos::new(start.line, col);
                        (self.buf().next_pos(end).unwrap_or(end), false)
                    }
                    "e" | "E" => {
                        let position = self.vim_word_end_backward(start, count, n == "E");
                        (self.buf().next_pos(position).unwrap_or(position), false)
                    }
                    _ => {
                        self.vim_op = None;
                        self.vim_count = 0;
                        self.vim_operator_count = 0;
                        self.say("Unsupported g motion");
                        return true;
                    }
                };
                self.vim_apply_operator(op, start, end, linewise);
                self.vim_op = None;
                self.vim_count = 0;
                self.vim_operator_count = 0;
                return true;
            }
            if self.vim_pending == "op-i" || self.vim_pending == "op-a" {
                let around = self.vim_pending == "op-a";
                self.vim_pending.clear();
                if let Some((a,z)) = self.vim_object_range(n, around) {
                    self.vim_apply_operator(op,a,z,false);
                } else {
                    self.say("Unsupported text object");
                }
                self.vim_op=None;
                self.vim_count=0;
                return true;
            }
            if n == "i" || n == "a" {
                self.vim_pending = (if n=="i" {"op-i"} else {"op-a"}).to_string();
                return true;
            }
            if n=="g" {
                self.vim_pending="op-g".to_string();
                return true;
            }
            let count = self.vim_operator_count.max(1) * self.vim_count.max(1);
            let start = self.buf().cursor;
            let mut end = start;
            let mut linewise = false;
            if n.len()==1 && n.chars().next()==Some(op) {
                linewise=true;
                end=Pos::new((start.line+count-1).min(self.buf().line_count()-1),0);
            } else { match n {
                "w" => end=self.vim_word_forward_pos(start,count),
                "W" => end=self.vim_word_forward_big(start,count),
                "b" => end=self.vim_word_backward_pos(start,count),
                "B" => end=self.vim_word_backward_big(start,count),
                "e" => {
                    end=start;
                    for _ in 0..count {
                        self.buf_mut().cursor=end;
                        self.vim_forward_end_word();
                        end=self.buf().cursor;
                    }
                    self.buf_mut().cursor=start;
                    if let Some(next)=self.buf().next_pos(end) { end=next; }
                }
                "E" => {
                    end = self.vim_word_end_forward(start, count, true);
                    if let Some(next) = self.buf().next_pos(end) { end = next; }
                }
                "$" => { linewise=false; end=Pos::new(start.line,(start.line..(start.line+count).min(self.buf().line_count())).last().map(|l| self.buf().line_len(l)).unwrap_or(start.col)); }
                "0" | "^" | "_" => { end=Pos::new(start.line, if n=="0" {0} else {self.buf().indent_of(start.line).chars().count()}); }
                "h" | "<left>" => { for _ in 0..count { if let Some(p)=self.buf().prev_pos(end) {end=p;} } }
                "l" | "<right>" => { for _ in 0..count { if let Some(p)=self.buf().next_pos(end) {end=p;} } }
                "j" | "<down>" => { linewise=true; end=Pos::new((start.line+count).min(self.buf().line_count()-1),start.col); }
                "k" | "<up>" => { linewise=true; end=Pos::new(start.line.saturating_sub(count),start.col); }
                "G" => { linewise=true; end=self.buf().end(); }
                _ => {
                    self.vim_op=None; self.vim_pending.clear();
                    self.vim_count=0; self.vim_operator_count=0;
                    self.say("Unsupported operator motion");
                    return true;
                }
            }}
            self.vim_apply_operator(op,start,end,linewise);
            self.vim_op=None;
            self.vim_count=0;
            self.vim_operator_count=0;
            return true;
        }

        // 3. Leader key sequence: SPC ...
        if !self.vim_pending.is_empty() && self.vim_pending.starts_with("SPC") {
            let chord = format!("{} {}", self.vim_pending, n);

            match chord.as_str() {
                // <leader>f: file finder (project-find-file)
                "SPC f" => {
                    self.vim_pending.clear();
                    self.project_find_file();
                    return true;
                }
                "SPC a" => { self.vim_pending.clear(); self.add_quick_file(); return true; }
                "SPC A" => { self.vim_pending.clear(); self.quick_files_cmd(); return true; }
                "SPC 1" => { self.vim_pending.clear(); self.quick_file_at(1); return true; }
                "SPC 2" => { self.vim_pending.clear(); self.quick_file_at(2); return true; }
                "SPC 3" => { self.vim_pending.clear(); self.quick_file_at(3); return true; }
                "SPC 4" => { self.vim_pending.clear(); self.quick_file_at(4); return true; }
                "SPC r f" => { self.vim_pending.clear(); self.recent_files_cmd(); return true; }
                "SPC r s" => { self.vim_pending.clear(); self.search_history_cmd(); return true; }
                "SPC b m" => { self.vim_pending.clear(); self.bookmark_current_file(); return true; }
                "SPC b b" => { self.vim_pending.clear(); self.bookmark_list(); return true; }
                "SPC b d" => { self.vim_pending.clear(); self.remove_current_file_bookmark(); return true; }
                "SPC c m" => {
                    self.vim_pending.clear();
                    self.comment_dwim();
                    return true;
                }
                "SPC c f" => {
                    self.vim_pending.clear();
                    self.copy_current_file_path();
                    return true;
                }

                // Git namespace: <leader>g ...
                "SPC g s" => {
                    self.vim_pending.clear();
                    self.git_status();
                    return true;
                }
                "SPC g d" => {
                    self.vim_pending.clear();
                    self.git_diff_file();
                    return true;
                }
                "SPC g D" => {
                    self.vim_pending.clear();
                    self.git_diff_repo();
                    return true;
                }
                "SPC g l" => {
                    self.vim_pending.clear();
                    self.git_log(false);
                    return true;
                }
                "SPC g L" => {
                    self.vim_pending.clear();
                    self.git_log(true);
                    return true;
                }
                "SPC g b" => {
                    self.vim_pending.clear();
                    self.git_blame();
                    return true;
                }
                "SPC g B" => {
                    self.vim_pending.clear();
                    self.git_blame_line();
                    return true;
                }
                "SPC g a" => {
                    self.vim_pending.clear();
                    self.git_stage_file(true);
                    return true;
                }
                "SPC g u" => {
                    self.vim_pending.clear();
                    self.git_stage_file(false);
                    return true;
                }
                "SPC g c" => {
                    self.vim_pending.clear();
                    self.git_commit_cmd(false);
                    return true;
                }
                "SPC g A" => {
                    self.vim_pending.clear();
                    self.git_commit_cmd(true);
                    return true;
                }
                "SPC g o" => {
                    self.vim_pending.clear();
                    self.git_checkout_cmd();
                    return true;
                }
                "SPC g r" => {
                    self.vim_pending.clear();
                    self.git_restore_cmd();
                    return true;
                }
                "SPC g n" => {
                    self.vim_pending.clear();
                    self.git_hunk(true);
                    return true;
                }
                "SPC g p" => {
                    self.vim_pending.clear();
                    self.git_hunk(false);
                    return true;
                }
                "SPC g F" => {
                    self.vim_pending.clear();
                    self.git_pull();
                    return true;
                }
                "SPC g P" => {
                    self.vim_pending.clear();
                    self.git_push();
                    return true;
                }
                "SPC g z" => { self.vim_pending.clear(); self.git_stash_save(); return true; }
                "SPC g Z" => { self.vim_pending.clear(); self.git_stash_apply_latest(); return true; }
                "SPC g X" => { self.vim_pending.clear(); self.git_stash_drop_latest(); return true; }
                "SPC g S" => { self.vim_pending.clear(); self.git_stash_list(); return true; }
                "SPC g m" => { self.vim_pending.clear(); self.git_merge_resolve(); return true; }
                "SPC g C" => { self.vim_pending.clear(); self.vim_resolve_conflict(true); return true; }
                "SPC g T" => { self.vim_pending.clear(); self.vim_resolve_conflict(false); return true; }
                "SPC v d" => {
                    self.vim_pending.clear();
                    self.lsp_diagnostic_float();
                    return true;
                }
                "SPC v w w" => {
                    self.vim_pending.clear();
                    self.lsp_workspace_symbols();
                    return true;
                }
                "SPC v c a" => {
                    self.vim_pending.clear();
                    self.lsp_code_actions();
                    return true;
                }
                "SPC v r r" => {
                    self.vim_pending.clear();
                    self.lsp_references();
                    return true;
                }
                "SPC v r n" => {
                    self.vim_pending.clear();
                    self.lsp_rename();
                    return true;
                }

                // Project grep moved here to free <leader>g for Git.
                "SPC SPC" => {
                    self.vim_pending.clear();
                    self.project_grep_cmd();
                    return true;
                }

                // <leader>e: Explore (:Explore / dired)
                "SPC e" => {
                    self.vim_pending.clear();
                    self.dired_cmd();
                    return true;
                }

                // <leader><Tab>: :tabnext
                "SPC TAB" => {
                    self.vim_pending.clear();
                    self.next_buffer();
                    return true;
                }

                // <leader><S-Tab>: :tabprevious
                "SPC S-TAB" => {
                    self.vim_pending.clear();
                    self.prev_buffer();
                    return true;
                }

                // <leader>t: :term
                "SPC t" => {
                    self.vim_pending.clear();
                    self.open_terminal();
                    return true;
                }

                // <leader>ww: :w
                "SPC w w" => {
                    self.vim_pending.clear();
                    self.save_cmd();
                    return true;
                }

                // <leader>wq: :q (close current window; quit if last window)
                "SPC w q" => {
                    self.vim_pending.clear();

                    if self.windows.len() > 1 {
                        self.delete_window();
                    } else {
                        self.quit_cmd();
                    }

                    return true;
                }

                // <leader>q: :tabclose
                "SPC q" => {
                    self.vim_pending.clear();
                    self.kill_buffer_cmd();
                    return true;
                }
                "SPC l w" => {
                    self.vim_pending.clear();
                    self.toggle_line_wrap();
                    return true;
                }

                // <leader>s: vimgrep / isearch
                "SPC s" => {
                    self.vim_pending.clear();
                    self.isearch_start(true);
                    return true;
                }

                // <leader>wv: :vsplit
                "SPC w v" => {
                    self.vim_pending.clear();
                    self.split_window_right();
                    return true;
                }

                // <leader>ws: :split
                "SPC w s" => {
                    self.vim_pending.clear();
                    self.split_window_below();
                    return true;
                }

                "SPC w c h" | "SPC w c j" | "SPC w c k" | "SPC w c l" => {
                    self.vim_pending.clear();
                    self.move_current_window(n.chars().next().unwrap_or(' '));
                    return true;
                }

                // <leader>wh, <leader>wl, <leader>wj, <leader>wk: window navigation
                "SPC w h" | "SPC w l" | "SPC w j" | "SPC w k" => {
                    self.vim_pending.clear();
                    if self.project_tree_open
                        && ((chord == "SPC w h" && !self.project_tree_focused)
                            || (chord == "SPC w l" && self.project_tree_focused))
                    {
                        self.project_tree_focused = chord == "SPC w h";
                    } else {
                        self.other_window();
                    }
                    return true;
                }

                // <leader>rr: replace word under cursor
                "SPC r r" => {
                    self.vim_pending.clear();
                    self.vim_replace_word_under_cursor();
                    return true;
                }

                // Window resize.
                "SPC <left>" => {
                    self.vim_pending.clear();
                    self.win_tree.resize_split(
                        self.active_win_id,
                        SplitDir::Vertical,
                        0.05,
                    );
                    return true;
                }
                "SPC <right>" => {
                    self.vim_pending.clear();
                    self.win_tree.resize_split(
                        self.active_win_id,
                        SplitDir::Vertical,
                        -0.05,
                    );
                    return true;
                }
                "SPC <up>" => {
                    self.vim_pending.clear();
                    self.win_tree.resize_split(
                        self.active_win_id,
                        SplitDir::Horizontal,
                        -0.05,
                    );
                    return true;
                }
                "SPC <down>" => {
                    self.vim_pending.clear();
                    self.win_tree.resize_split(
                        self.active_win_id,
                        SplitDir::Horizontal,
                        0.05,
                    );
                    return true;
                }

                // <leader>x: Select directory
                "SPC x" => {
                    self.vim_pending.clear();
                    self.vim_select_directory();
                    return true;
                }
                "SPC z" => {
                    self.vim_pending.clear();
                    self.project_tree_cmd();
                    return true;
                }
                "SPC X" => {
                    self.vim_pending.clear();
                    self.vim_select_home_directory();
                    return true;
                }

                // Prefixes that wait for the next key.
                "SPC w" | "SPC w c" | "SPC r" | "SPC g" | "SPC p" | "SPC b" | "SPC c" | "SPC l" |
                "SPC v" | "SPC v w" | "SPC v c" | "SPC v r" => {
                    self.vim_pending = chord;
                    self.say(format!("{} -", self.vim_pending));
                    return true;
                }

                _ => {
                    self.say(format!("{chord} is undefined"));
                    self.vim_pending.clear();
                    return true;
                }
            }
        }

        // Leader trigger.
        if n == "SPC" {
            self.vim_pending = "SPC".to_string();
            self.say("SPC -");
            return true;
        }

        // First key of Vim's gg motion. The second 'g' is handled below.
        if n == "g" && self.vim_pending.is_empty() {
            self.vim_pending = "g".to_string();
            self.say("g-");
            return true;
        }

        // Vim's g-prefixed motions and operators.
        if self.vim_pending == "g" {
            self.vim_pending.clear();
            match n {
                "g" => {
                    let target = if self.vim_count > 0 { self.vim_count - 1 } else { 0 };
                    let last = self.buf().line_count().saturating_sub(1);
                    self.buf_mut().cursor = Pos::new(target.min(last), 0);
                    self.vim_count = 0;
                    return true;
                }
                "e" | "E" => {
                    let position = self.vim_word_end_backward(self.buf().cursor, self.vim_count.max(1), n == "E");
                    self.buf_mut().cursor = position;
                    self.vim_count = 0;
                    return true;
                }
                "j" | "k" => {
                    self.vim_move_wrapped_line(n == "j", self.vim_count.max(1));
                    self.vim_count = 0;
                    return true;
                }
                "d" | "D" => {
                    self.lsp_definition_or_fallback(n == "D");
                    self.vim_count = 0;
                    return true;
                }
                "K" => {
                    self.lsp_signature_help();
                    return true;
                }
                "_" => {
                    self.vim_move_to_last_nonblank();
                    self.vim_count = 0;
                    return true;
                }
                "J" => {
                    self.vim_join_line(self.vim_count.max(1));
                    self.vim_count = 0;
                    return true;
                }
                "~" | "u" | "U" => {
                    self.vim_op = Some(n.chars().next().unwrap());
                    self.vim_operator_count = self.vim_count.max(1);
                    self.vim_count = 0;
                    self.say(format!("{n}-"));
                    return true;
                }
                "w" => {
                    self.vim_pending = "gw".to_string();
                    return true;
                }
                _ => {}
            }
        }
        if self.vim_pending == "gw" {
            self.vim_pending = if n == "i" { "gwi".to_string() } else { String::new() };
            return true;
        }
        if self.vim_pending == "gwi" {
            self.vim_pending.clear();
            if n == "p" {
                self.vim_reflow_paragraph();
            } else {
                self.say("Unsupported gw motion");
            }
            return true;
        }
        if n == "z" {
            self.vim_pending = "z".to_string();
            return true;
        }

        // 4. Direct bindings.
        match n {
            "C-a" => {
                self.mark_whole();
                self.vim_mode = VimMode::VisualLine;
                return true;
            }
            "S-<right>" | "S-Right" => {
                self.next_buffer();
                return true;
            }
            "S-<left>" | "S-Left" => {
                self.prev_buffer();
                return true;
            }
            "H" | "S-h" => {
                self.back_to_indentation();
                return true;
            }
            "L" | "S-l" => {
                self.eol();
                return true;
            }
            "M" => {
                self.vim_move_to_screen_middle();
                return true;
            }
            "K" => {
                self.lsp_hover();
                return true;
            }
            _ => {}
        }

        // 5. Normal mode Vim motions and edits.
        let had_count=self.vim_count>0;
        let count=self.vim_count.max(1);
        if self.vim_count>0 { self.vim_count=0; }
        match n {
            // Enter insert mode.
            "i" => {
                self.vim_begin_insert_recording(Some('i'));
                return true;
            }
            "I" => {
                self.back_to_indentation();
                self.vim_begin_insert_recording(Some('I'));
                return true;
            }
            "a" => {
                let b = self.buf_mut();

                if b.cursor.col < b.line_len(b.cursor.line) {
                    b.cursor.col += 1;
                }

                self.vim_begin_insert_recording(Some('a'));
                return true;
            }
            "A" => {
                self.eol();
                self.vim_begin_insert_recording(Some('A'));
                return true;
            }
            "o" => {
                self.eol();
                self.vim_begin_insert_recording(Some('o'));
                self.newline_indent();
                return true;
            }
            "O" => {
                self.bol();
                self.vim_begin_insert_recording(Some('O'));
                self.open_line();
                return true;
            }

            // Enter visual mode.
            //
            // `v` is character-wise Visual mode: the selection follows the
            // cursor exactly. `V` is line-wise Visual mode.
            "v" => {
                self.vim_mode = VimMode::Visual;

                let b = self.buf_mut();
                b.mark = Some(b.cursor);
                b.mark_active = true;

                return true;
            }
            "C-v" => {
                self.vim_mode = VimMode::VisualBlock;
                let b = self.buf_mut();
                b.mark = Some(b.cursor);
                b.mark_active = true;
                self.say("-- VISUAL BLOCK --");
                return true;
            }
            "V" => {
                self.vim_mode = VimMode::VisualLine;

                let b = self.buf_mut();
                b.mark = Some(b.cursor);
                b.mark_active = true;

                return true;
            }

            // Motions.
            "h" | "<left>" => {
                for _ in 0..count { self.backward_char(); }
                return true;
            }
            "j" | "<down>" => {
                for _ in 0..count { self.vim_move_vertical(true); }
                return true;
            }
            "k" | "<up>" => {
                for _ in 0..count { self.vim_move_vertical(false); }
                return true;
            }
            "l" | "<right>" => {
                for _ in 0..count { self.forward_char(); }
                return true;
            }
            "w" => {
                let p=self.vim_word_forward_pos(self.buf().cursor,count);
                self.buf_mut().cursor=p;
                return true;
            }
            "W" => {
                let position = self.vim_word_forward_big(self.buf().cursor, count);
                self.buf_mut().cursor = position;
                return true;
            }
            "b" => {
                let p=self.vim_word_backward_pos(self.buf().cursor,count);
                if p == self.buf().cursor {
                    self.say("Beginning of buffer");
                }
                self.buf_mut().cursor=p;
                return true;
            }
            "B" => {
                let position = self.vim_word_backward_big(self.buf().cursor, count);
                self.buf_mut().cursor = position;
                return true;
            }
            "e" => {
                for _ in 0..count { self.vim_forward_end_word(); }
                return true;
            }
            "E" => {
                let position = self.vim_word_end_forward(self.buf().cursor, count, true);
                self.buf_mut().cursor = position;
                return true;
            }
            "C-f" => {
                self.vim_scroll_half_page(true);
                return true;
            }
            "0" | "<home>" => {
                self.bol();
                return true;
            }
            "^" => {
                self.back_to_indentation();
                return true;
            }
            "{" => {
                self.backward_paragraph();
                return true;
            }
            "}" => {
                self.forward_paragraph();
                return true;
            }
            "$" | "<end>" => {
                self.eol();
                return true;
            }
            "G" => {
                if had_count {
                    let line=count.saturating_sub(1).min(self.buf().line_count()-1);
                    self.buf_mut().cursor=Pos::new(line,0);
                } else { self.eob(); }
                self.vim_count=0;
                return true;
            }
            "M" => {
                self.vim_move_to_screen_middle();
                return true;
            }
            "RET" => {
                for _ in 0..count {
                    self.next_line();
                }
                return true;
            }
            "DEL" => {
                for _ in 0..count {
                    self.backward_char();
                }
                return true;
            }

            // Edits.
            "x" => {
                self.buf_mut().group += 1;
                self.delete_char();
                return true;
            }
            "~" => {
                let b = self.buf_mut();

                if let Some(c) = b.char_at(b.cursor) {
                    let toggled = if c.is_uppercase() {
                        c.to_lowercase().collect::<String>()
                    } else {
                        c.to_uppercase().collect::<String>()
                    };

                    let at = b.cursor;
                    b.group += 1;

                    if let Some(next) = b.next_pos(at) {
                        b.delete(at, next);
                        b.insert(at, &toggled);
                        b.cursor = b.next_pos(at).unwrap_or(at);
                    }
                }

                return true;
            }
            "r" => {
                self.vim_replace_next = true;
                self.say("replace: ");
                return true;
            }
            "u" => {
                self.undo_cmd();
                return true;
            }
            "U" => {
                self.vim_restore_line();
                return true;
            }
            "C-r" => {
                self.redo_cmd();
                return true;
            }
            "p" => {
                let b = self.buf_mut();

                if b.cursor.col < b.line_len(b.cursor.line) {
                    b.cursor.col += 1;
                }

                if let Some(reg) = self.vim_register.take() {
                    let text = if matches!(reg, '+' | '*') { crate::clipboard::get_clipboard() }
                        else { self.vim_registers.get(&reg).cloned() };
                    if let Some(text) = text { self.insert_yank(&text); }
                } else { self.yank(); }
                return true;
            }
            "P" => {
                if let Some(reg) = self.vim_register.take() {
                    let text = if matches!(reg, '+' | '*') { crate::clipboard::get_clipboard() }
                        else { self.vim_registers.get(&reg).cloned() };
                    if let Some(text) = text { self.insert_yank(&text); }
                } else { self.yank(); }
                return true;
            }
            "D" => {
                self.kill_line();
                return true;
            }
            "Y" => {
                self.bol();

                let at = self.buf().cursor;
                self.buf_mut().mark = Some(at);
                self.buf_mut().mark_active = true;

                self.eol();
                self.copy_region();
                let yanked = self.buf().text_in(at, self.buf().cursor);
                self.vim_registers.insert('0', yanked);

                self.buf_mut().mark_active = false;
                self.buf_mut().cursor = at;

                self.say("1 line yanked");
                return true;
            }

            // Operator triggers.
            "d" => {
                self.vim_op = Some('d');
                self.vim_operator_count=count;
                self.vim_count=0;
                self.say("d-");
                return true;
            }
            "c" => {
                self.vim_op = Some('c');
                self.vim_operator_count=count;
                self.vim_count=0;
                self.say("c-");
                return true;
            }
            "y" => {
                self.vim_op = Some('y');
                self.vim_operator_count=count;
                self.vim_count=0;
                self.say("y-");
                return true;
            }
            "=" => {
                self.vim_op = Some('=');
                self.vim_operator_count=count;
                self.vim_count=0;
                self.say("=-");
                return true;
            }

            // Search & commands.
            "/" => {
                self.isearch_start(true);
                return true;
            }
            "?" => {
                self.isearch_start(false);
                return true;
            }
            ":" => {
                self.extended_command();
                return true;
            }

            // ESC in normal mode cancels any pending state.
            "ESC" | "C-[" => {
                self.vim_pending.clear();
                self.vim_op = None;
                self.vim_replace_next = false;
                return true;
            }

            _ => {}
        }

        // Non-motion Ctrl/Alt commands may fall through to the complementary
        // Emacs command map. Movement keys are filtered by editor.rs so they
        // cannot acquire a second, conflicting meaning here.
        if n.starts_with("C-") || n.starts_with("M-") {
            return false;
        }

        // In normal mode, unknown plain characters should NOT insert text.
        if key.ch.is_some() {
            self.say(format!("Undefined key: {n}"));
            return true;
        }

        false
    }

    fn copy_current_file_path(&mut self) {
        let Some(path) = self.buf().path.clone() else {
            self.say("Current buffer has no file path");
            return;
        };
        let path = path.to_string_lossy().to_string();
        crate::clipboard::set_clipboard(&path);
        self.say(format!("Copied file path: {path}"));
    }

    fn vim_select_all_occurrences(&mut self) {
        let Some(word) = self.word_under_cursor() else { self.say("No word under cursor"); return; };
        let line_no = self.buf().cursor.line;
        let line = self.buf().line_text(line_no).unwrap_or_default();
        let chars: Vec<char> = line.chars().collect();
        let mut start_col = self.buf().cursor.col.min(chars.len());
        while start_col > 0 && crate::buffer::is_word(chars[start_col - 1]) { start_col -= 1; }
        let mut matches = Vec::new();
        for li in 0..self.buf().line_count() {
            let text = self.buf().line_text(li).unwrap_or_default();
            let chars: Vec<char> = text.chars().collect();
            let mut col = 0usize;
            while col + word.chars().count() <= chars.len() {
                let end = col + word.chars().count();
                if chars[col..end].iter().copied().collect::<String>() == word
                    && (col == 0 || !crate::buffer::is_word(chars[col - 1]))
                    && (end == chars.len() || !crate::buffer::is_word(chars[end]))
                { matches.push(Pos::new(li, col)); col = end; }
                else { col += 1; }
            }
        }
        let current = Pos::new(line_no, start_col);
        self.vim_multi_cursors = matches.into_iter().filter(|p| *p != current).collect();
        if self.vim_multi_cursors.is_empty() { self.say("No other occurrences"); return; }
        self.buf_mut().cursor = current;
        self.vim_begin_insert_recording(None);
        self.say(format!("{} cursors — type to edit all", self.vim_multi_cursors.len() + 1));
    }

    fn vim_repeat_last_insert(&mut self) {
        let prefix = self.vim_last_insert_prefix;
        let keys = self.vim_last_insert.clone();
        if keys.is_empty() && prefix.is_none() { self.say("No change to repeat"); return; }
        self.vim_recording_insert = false;
        self.buf_mut().begin_undo_group();
        match prefix {
            Some('I') => self.back_to_indentation(),
            Some('a') => { let b = self.buf_mut(); if b.cursor.col < b.line_len(b.cursor.line) { b.cursor.col += 1; } },
            Some('A') => self.eol(),
            Some('o') => { self.eol(); self.newline_indent(); },
            Some('O') => { self.bol(); self.open_line(); },
            Some('R') => { self.vim_replace_mode = true; },
            _ => {}
        }
        self.vim_mode = VimMode::Insert;
        for key in keys {
            if !self.handle_vim_insert(key.clone()) { self.normal_key(key); }
        }
        self.buf_mut().end_undo_group();
        self.vim_replace_mode = false;
        self.vim_mode = VimMode::Normal;
        if self.buf().cursor.col > 0 { self.buf_mut().cursor.col -= 1; }
    }

    fn vim_block_bounds(&self) -> Option<(usize, usize, usize, usize)> {
        let mark = self.buf().mark?;
        let cur = self.buf().cursor;
        Some((mark.line.min(cur.line), mark.line.max(cur.line), mark.col.min(cur.col), mark.col.max(cur.col)))
    }

    fn vim_block_yank(&mut self) {
        let Some((lo, hi, left, right)) = self.vim_block_bounds() else { return; };
        let b = self.buf();
        let mut rows = Vec::new();
        for line in lo..=hi {
            let chars: Vec<char> = b.line_text(line).unwrap_or_default().chars().collect();
            let start = left.min(chars.len());
            let end = (right + 1).min(chars.len());
            rows.push(chars[start..end].iter().copied().collect::<String>());
        }
        let text = rows.join("\n");
        self.vim_registers.insert('0', text.clone());
        if let Some(reg) = self.vim_register.take() {
            self.vim_registers.insert(reg, text.clone());
            if matches!(reg, '+' | '*') { crate::clipboard::set_clipboard(&text); }
        }
        crate::clipboard::set_clipboard(&text);
        self.kill(&text, false);
        self.buf_mut().mark_active = false;
        self.say("Block yanked");
    }

    fn vim_block_delete(&mut self, _change: bool) {
        let Some((lo, hi, left, right)) = self.vim_block_bounds() else { return; };
        let mut rows = Vec::new();
        for line in lo..=hi {
            let chars: Vec<char> = self.buf().line_text(line).unwrap_or_default().chars().collect();
            let start = left.min(chars.len());
            let end = (right + 1).min(chars.len());
            rows.push(chars[start..end].iter().copied().collect::<String>());
        }
        let text = rows.join("\n");
        if let Some(reg) = self.vim_register.take() {
            self.vim_registers.insert(reg, text.clone());
            if matches!(reg, '+' | '*') { crate::clipboard::set_clipboard(&text); }
        }
        for n in (2..=9).rev() {
            if let Some(prev) = self.vim_registers.get(&(char::from_digit(n - 1, 10).unwrap())).cloned() {
                self.vim_registers.insert(char::from_digit(n, 10).unwrap(), prev);
            }
        }
        self.vim_registers.insert('1', text.clone());
        let b = self.buf_mut();
        if !_change { b.begin_undo_group(); }
        for line in (lo..=hi).rev() {
            let len = b.line_len(line);
            let start = left.min(len);
            let end = (right + 1).min(len);
            if start < end { b.delete(Pos::new(line, start), Pos::new(line, end)); }
        }
        b.cursor = Pos::new(lo, left.min(b.line_len(lo)));
        b.mark_active = false;
        if !_change { b.end_undo_group(); }
        self.kill(&text, false);
        self.say("Block deleted");
    }

    fn vim_resolve_conflict(&mut self, keep_ours: bool) {
        let cur = self.buf().cursor.line;
        let line_count = self.buf().line_count();
        let mut block = None;
        for start in 0..line_count {
            if !self.buf().line_text(start).is_some_and(|line| line.starts_with("<<<<<<< ")) { continue; }
            let Some(sep) = (start + 1..line_count).find(|&i| self.buf().line_text(i).is_some_and(|line| line.starts_with("======="))) else { continue; };
            let Some(end) = (sep + 1..line_count).find(|&i| self.buf().line_text(i).is_some_and(|line| line.starts_with(">>>>>>> "))) else { continue; };
            if cur >= start && cur <= end { block = Some((start, sep, end)); break; }
        }
        let Some((start, sep, end)) = block else { self.say("No conflict at point"); return; };
        let (selected_start, selected_end) = if keep_ours { (start + 1, sep) } else { (sep + 1, end) };
        let mut selected = (selected_start..selected_end)
            .filter_map(|line| self.buf().line_text(line))
            .collect::<Vec<_>>().join("\n");
        if end + 1 < line_count { selected.push('\n'); }
        let start_pos = Pos::new(start, 0);
        let end_pos = if end + 1 < line_count { Pos::new(end + 1, 0) } else { self.buf().end() };
        let b = self.buf_mut();
        b.begin_undo_group();
        b.delete(start_pos, end_pos);
        b.insert(start_pos, &selected);
        b.cursor = start_pos;
        b.mark_active = false;
        b.modified = true;
        b.end_undo_group();
        self.say(if keep_ours { "Kept current change" } else { "Kept incoming change" });
    }

    fn vim_jump_conflict(&mut self, forward: bool) {
        let b = self.buf();
        let cur = b.cursor.line;
        let target = if forward {
            (cur + 1..b.line_count()).find(|&i| b.line_text(i).is_some_and(|line| line.starts_with("<<<<<<< ")))
        } else {
            (0..cur).rev().find(|&i| b.line_text(i).is_some_and(|line| line.starts_with("<<<<<<< ")))
        };
        if let Some(line) = target {
            self.buf_mut().cursor = Pos::new(line, 0);
            self.say("Conflict marker");
        } else { self.say("No more conflict markers"); }
    }

    fn vim_find_char(&mut self, target: char, direction: i32, till: bool) -> bool {
        let b = self.buf();
        let line: Vec<char> = b.line_text(b.cursor.line).map(|s| s.chars().collect()).unwrap_or_default();
        let col = b.cursor.col.min(line.len());
        let found = if direction > 0 {
            ((col + 1)..line.len()).find(|&i| line[i] == target)
        } else {
            (0..col).rev().find(|&i| line[i] == target)
        };
        if let Some(mut i) = found {
            if till { if direction > 0 { i = i.saturating_sub(1); } else { i = (i + 1).min(line.len().saturating_sub(1)); } }
            self.buf_mut().cursor.col = i;
            true
        } else {
            false
        }
    }

    fn vim_match_pair(&mut self) {
        let b = self.buf();
        let mut p = b.cursor;
        let pairs = [('(', ')'), ('[', ']'), ('{', '}')];
        let is_pair = |c: char| pairs.iter().any(|(o, z)| c == *o || c == *z);
        if !b.char_at(p).is_some_and(is_pair) {
            let Some(next) = b.next_pos(p) else { return; };
            p = next;
        }
        let mut found = None;
        for _ in 0..b.char_count() {
            if let Some(c) = b.char_at(p) {
                if let Some((open, close)) = pairs.iter().find(|(o, c2)| c == *o || c == *c2) {
                    let forward = c == *open;
                    let mut depth = 0usize;
                    let mut q = p;
                    loop {
                        if let Some(ch) = b.char_at(q) {
                            if (forward && ch == *open) || (!forward && ch == *close) { depth += 1; }
                            if (forward && ch == *close) || (!forward && ch == *open) {
                                depth = depth.saturating_sub(1);
                                if depth == 0 { found = Some(q); break; }
                            }
                        }
                        let next = if forward { b.next_pos(q) } else { b.prev_pos(q) };
                        let Some(next) = next else { break; };
                        q = next;
                    }
                    break;
                }
            }
            let Some(next) = b.next_pos(p) else { break; };
            p = next;
        }
        if let Some(p) = found { self.buf_mut().cursor = p; }
    }

    pub fn copy_to_system_clipboard(&mut self) {
        let b = self.buf();
        let cur = b.cursor;

        let (start, end) = if b.mark_active {
            let m = b.mark.unwrap();

            if m <= cur {
                (m, cur)
            } else {
                (cur, m)
            }
        } else {
            (cur, cur)
        };

        let text = b.text_in(start, end);

        if !text.is_empty() {
            crate::clipboard::set_clipboard(&text);
        }
    }

    pub fn move_selected_lines(&mut self, up: bool) {
        let b = self.buf_mut();
        let Some(m) = b.mark else { return };

        let cur = b.cursor;
        let (min_l, max_l) = if m.line <= cur.line {
            (m.line, cur.line)
        } else {
            (cur.line, m.line)
        };

        if up {
            if min_l == 0 {
                return;
            }

            let above = b.line_text(min_l - 1).unwrap_or_default();
            let mut selected = (min_l..=max_l)
                .filter_map(|line| b.line_text(line))
                .collect::<Vec<_>>().join("\n");
            selected.push('\n');
            selected.push_str(&above);
            b.replace(
                Pos::new(min_l - 1, 0),
                Pos::new(max_l, b.line_len(max_l)),
                &selected,
            );

            b.cursor.line -= 1;

            if let Some(mark) = &mut b.mark {
                mark.line -= 1;
            }
        } else {
            if max_l + 1 >= b.line_count() {
                return;
            }

            let below = b.line_text(max_l + 1).unwrap_or_default();
            let mut selected = below;
            selected.push('\n');
            selected.push_str(
                &(min_l..=max_l)
                    .filter_map(|line| b.line_text(line))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            b.replace(
                Pos::new(min_l, 0),
                Pos::new(max_l + 1, b.line_len(max_l + 1)),
                &selected,
            );

            b.cursor.line += 1;

            if let Some(mark) = &mut b.mark {
                mark.line += 1;
            }
        }

        b.modified = true;
    }


    fn vim_word_forward_pos(&self, mut p: Pos, count: usize) -> Pos {
        let b = self.buf();
        for _ in 0..count.max(1) {
            if let Some(c) = b.char_at(p) {
                if crate::buffer::is_word(c) {
                    while let Some(c2) = b.char_at(p) {
                        if !crate::buffer::is_word(c2) { break; }
                        if let Some(n) = b.next_pos(p) { p = n; } else { break; }
                    }
                } else if !c.is_whitespace() {
                    while let Some(c2) = b.char_at(p) {
                        if crate::buffer::is_word(c2) || c2.is_whitespace() { break; }
                        if let Some(n) = b.next_pos(p) { p = n; } else { break; }
                    }
                }
            }
            while let Some(c) = b.char_at(p) {
                if !c.is_whitespace() { break; }
                if let Some(n) = b.next_pos(p) { p = n; } else { break; }
            }
        }
        p
    }

    fn vim_word_backward_pos(&self, mut p: Pos, count: usize) -> Pos {
        let b = self.buf();
        for _ in 0..count.max(1) {
            if let Some(n) = b.prev_pos(p) { p = n; }
            while b.char_at(p).is_some_and(|c| c.is_whitespace()) {
                if let Some(n) = b.prev_pos(p) { p = n; } else { break; }
            }
            if b.char_at(p).is_some_and(crate::buffer::is_word) {
                while let Some(n) = b.prev_pos(p) {
                    if !b.char_at(n).is_some_and(crate::buffer::is_word) { break; }
                    p = n;
                }
            } else if b.char_at(p).is_some_and(|c| !c.is_whitespace()) {
                while let Some(n) = b.prev_pos(p) {
                    if b.char_at(n).is_none_or(|c| c.is_whitespace() || crate::buffer::is_word(c)) { break; }
                    p = n;
                }
            }
        }
        p
    }

    fn vim_object_range(&self, object: &str, around: bool) -> Option<(Pos, Pos)> {
        let b = self.buf();
        let p = b.cursor;
        let line: Vec<char> = b.line_text(p.line)?.chars().collect();
        if line.is_empty() && object != "p" { return None; }
        let pair = match object {
            "p" => {
                let mut first = p.line;
                let mut last = p.line;
                while first > 0 && b.line_text(first - 1).is_some_and(|line| !line.trim().is_empty()) { first -= 1; }
                while last + 1 < b.line_count() && b.line_text(last + 1).is_some_and(|line| !line.trim().is_empty()) { last += 1; }
                if around {
                    if last + 1 < b.line_count() && b.line_text(last + 1).is_some_and(|line| line.trim().is_empty()) { last += 1; }
                    else if first > 0 && b.line_text(first - 1).is_some_and(|line| line.trim().is_empty()) { first -= 1; }
                }
                Some((Pos::new(first, 0), if last + 1 < b.line_count() { Pos::new(last + 1, 0) } else { b.end() }))
            }
            "w" => {
                let mut s = p.col.min(line.len());
                if s == line.len() && s > 0 { s -= 1; }
                let mut e;
                if line.get(s).is_some_and(|&c| crate::buffer::is_word(c)) {
                    while s > 0 && crate::buffer::is_word(line[s-1]) { s -= 1; }
                    e = s;
                    while e < line.len() && crate::buffer::is_word(line[e]) { e += 1; }
                } else {
                    while s > 0 && !line[s-1].is_whitespace() && !crate::buffer::is_word(line[s-1]) { s -= 1; }
                    e = s;
                    while e < line.len() && !line[e].is_whitespace() && !crate::buffer::is_word(line[e]) { e += 1; }
                }
                if around {
                    while s > 0 && line[s-1].is_whitespace() { s -= 1; }
                    if e < line.len() && line[e].is_whitespace() {
                        while e < line.len() && line[e].is_whitespace() { e += 1; }
                    }
                }
                Some((Pos::new(p.line,s), Pos::new(p.line,e)))
            }
            "\"" | "'" | "`" | "(" | ")" | "[" | "]" | "{" | "}" | "<" | ">" => {
                let (open, close) = match object {
                    "\"" => ('\"','\"'), "'" => ('\'','\''), "`" => ('`','`'),
                    "(" | ")" => ('(',')'), "[" | "]" => ('[',']'),
                    "{" | "}" => ('{','}'), _ => ('<','>')
                };
                let mut positions = Vec::new();
                let mut q = Pos::new(0, 0);
                loop {
                    if let Some(ch) = b.char_at(q) { positions.push((q, ch)); }
                    let Some(next) = b.next_pos(q) else { break; };
                    q = next;
                }
                let at = positions.iter().position(|(pos, _)| *pos >= p).unwrap_or(positions.len().saturating_sub(1));
                if open == close {
                    let left = (0..=at).rev().find(|&i| positions[i].1 == open)?;
                    let right = ((left + 1)..positions.len()).find(|&i| positions[i].1 == close)?;
                    Some((if around { positions[left].0 } else { b.next_pos(positions[left].0)? },
                          if around { b.next_pos(positions[right].0).unwrap_or(b.end()) } else { positions[right].0 }))
                } else {
                    let mut left = None;
                    let mut depth = 0usize;
                    for i in (0..=at).rev() {
                        let ch = positions[i].1;
                        if ch == close { depth += 1; }
                        if ch == open {
                            if depth == 0 { left = Some(i); break; }
                            depth -= 1;
                        }
                    }
                    let li = left?;
                    depth = 0;
                    let mut right = None;
                    for i in li + 1..positions.len() {
                        let ch = positions[i].1;
                        if ch == open { depth += 1; }
                        if ch == close {
                            if depth == 0 { right = Some(i); break; }
                            depth -= 1;
                        }
                    }
                    let ri = right?;
                    Some((if around { positions[li].0 } else { b.next_pos(positions[li].0)? },
                          if around { b.next_pos(positions[ri].0).unwrap_or(b.end()) } else { positions[ri].0 }))
                }
            }
            _ => None,
        }?;
        Some(pair)
    }

    fn vim_apply_operator(&mut self, op: char, start: Pos, end: Pos, linewise: bool) {
        if op == '=' {
            self.vim_indent_lines(start.line.min(end.line), start.line.max(end.line));
            return;
        }

        let b = self.buf();
        let (a, z) = if linewise {
            let lo = start.line.min(end.line);
            let hi = start.line.max(end.line);
            (Pos::new(lo,0), if hi+1 < b.line_count() { Pos::new(hi+1,0) } else { b.end() })
        } else {
            if start <= end {(start,end)} else {(end,start)}
        };
        let text = b.text_in(a, z);
        if matches!(op, '~' | 'u' | 'U') {
            let replacement = transform_case(&text, op);
            let buffer = self.buf_mut();
            buffer.begin_undo_group();
            buffer.delete(a, z);
            buffer.insert(a, &replacement);
            buffer.cursor = a;
            buffer.mark_active = false;
            buffer.end_undo_group();
            return;
        }
        let (delete_start, delete_end, cursor_after_delete) = if op == 'd' && linewise {
            let lo = start.line.min(end.line);
            let hi = start.line.max(end.line);
            if hi + 1 == b.line_count() && lo > 0 {
                (Pos::new(lo - 1, b.line_len(lo - 1)), b.end(), Pos::new(lo - 1, 0))
            } else {
                (a, z, a)
            }
        } else {
            (a, z, a)
        };
        if let Some(reg) = self.vim_register.take() {
            if matches!(reg, '+' | '*') { crate::clipboard::set_clipboard(&text); }
            self.vim_registers.insert(reg, text.clone());
        }
        if op == 'y' {
            self.vim_registers.insert('0', text.clone());
            let pk=self.prev_kill; self.prev_kill=false;
            self.kill(&text,false); self.prev_kill=pk; self.this_kill=false;
            self.buf_mut().cursor=start;
            self.say("Yanked");
        } else {
            for n in (2..=9).rev() {
                if let Some(prev) = self.vim_registers.get(&(char::from_digit(n - 1, 10).unwrap())).cloned() {
                    self.vim_registers.insert(char::from_digit(n, 10).unwrap(), prev);
                }
            }
            self.vim_registers.insert('1', text.clone());
            if op == 'c' { self.buf_mut().begin_undo_group(); }
            else { self.buf_mut().group += 1; }
            self.buf_mut().delete(delete_start,delete_end);
            self.buf_mut().cursor=cursor_after_delete;
            self.buf_mut().mark_active=false;
            self.kill(&text,false);
            if op=='c' {
                self.vim_begin_insert_recording(None);
            }
        }
    }

    fn vim_indent_lines(&mut self, first: usize, last: usize) {
        let last = last.min(self.buf().line_count().saturating_sub(1));
        let first = first.min(last);
        let indent_unit = if self.buf().use_tabs {
            self.buf().tab_width.max(1)
        } else {
            self.buf().indent_unit.max(1)
        };
        let python = self.buf().hl.name == "Python";
        let tab_width = self.buf().tab_width.max(1);
        let use_tabs = self.buf().use_tabs;
        self.buf_mut().group += 1;

        for line in first..=last {
            let text = self.buf().line_text(line).unwrap_or_default();
            let content = text.trim_start_matches([' ', '\t']);
            let indent = if let Some(close) = content.chars().next().filter(|c| matches!(c, '}' | ')' | ']')) {
                let open = match close {
                    '}' => '{',
                    ')' => '(',
                    ']' => '[',
                    _ => unreachable!(),
                };
                let mut depth = 0;
                let mut matching_indent = None;
                for prior in (0..line).rev() {
                    for ch in self.buf().line_text(prior).unwrap_or_default().chars().rev() {
                        if ch == close {
                            depth += 1;
                        } else if ch == open {
                            if depth == 0 {
                                matching_indent = Some(self.vim_line_indent_columns(prior, tab_width));
                                break;
                            }
                            depth -= 1;
                        }
                    }
                    if matching_indent.is_some() {
                        break;
                    }
                }
                matching_indent.unwrap_or_else(|| self.vim_previous_indent(line, indent_unit, python, tab_width))
            } else {
                self.vim_previous_indent(line, indent_unit, python, tab_width)
            };
            let indentation = if use_tabs {
                "\t".repeat(indent / tab_width) + &" ".repeat(indent % tab_width)
            } else {
                " ".repeat(indent)
            };
            let old_indent = text.chars().take_while(|c| matches!(c, ' ' | '\t')).count();
            if old_indent != indentation.chars().count() || text.chars().take(old_indent).collect::<String>() != indentation {
                let buffer = self.buf_mut();
                buffer.delete(Pos::new(line, 0), Pos::new(line, old_indent));
                buffer.insert(Pos::new(line, 0), &indentation);
            }
        }

        let col = self.buf().indent_of(first).chars().count();
        self.buf_mut().cursor = Pos::new(first, col);
        self.buf_mut().mark_active = false;
        self.say("Lines indented");
    }

    fn toggle_line_wrap(&mut self) {
        self.wrap = !self.wrap;
        for buffer in &mut self.bufs {
            buffer.left = 0;
        }
        for window in &mut self.windows {
            window.left = 0;
        }
        self.fix_scroll();
        self.say(if self.wrap { "Line wrap on" } else { "Line wrap off" });
    }

    fn vim_previous_indent(&self, line: usize, indent_unit: usize, python: bool, tab_width: usize) -> usize {
        let Some(previous) = (0..line).rev().find(|&i| self.buf().line_text(i).is_some_and(|text| !text.trim().is_empty())) else {
            return 0;
        };
        let text = self.buf().line_text(previous).unwrap_or_default();
        let indent = self.vim_line_indent_columns(previous, tab_width);
        if text.ends_with(['{', '(', '[']) || (python && text.ends_with(':')) {
            indent + indent_unit
        } else {
            indent
        }
    }

    fn vim_line_indent_columns(&self, line: usize, tab_width: usize) -> usize {
        let mut columns = 0;
        for ch in self.buf().line_text(line).unwrap_or_default().chars() {
            match ch {
                ' ' => columns += 1,
                '\t' => columns += tab_width - columns % tab_width,
                _ => break,
            }
        }
        columns
    }

    fn vim_forward_end_word(&mut self) {
        let b = self.buf_mut();
        let mut p = b.cursor;

        if let Some(next) = b.next_pos(p) {
            p = next;
        }

        while let Some(c) = b.char_at(p) {
            if is_word(c) {
                break;
            }

            if let Some(next) = b.next_pos(p) {
                p = next;
            } else {
                b.cursor = p;
                return;
            }
        }

        while let Some(next) = b.next_pos(p) {
            if let Some(c) = b.char_at(next) {
                if is_word(c) {
                    p = next;
                    continue;
                }
            }

            break;
        }

        b.cursor = p;
    }

    pub fn word_under_cursor(&self) -> Option<String> {
        let b = self.buf();
        let line = b.line_text(b.cursor.line)?;
        let chars: Vec<char> = line.chars().collect();

        if b.cursor.col >= chars.len() || !is_word(chars[b.cursor.col]) {
            return None;
        }

        let mut start = b.cursor.col;
        while start > 0 && is_word(chars[start - 1]) {
            start -= 1;
        }

        let mut end = b.cursor.col;
        while end < chars.len() && is_word(chars[end]) {
            end += 1;
        }

        Some(chars[start..end].iter().collect())
    }

    pub fn vim_replace_word_under_cursor(&mut self) {
        if let Some(w) = self.word_under_cursor() {
            self.start_prompt(Prompt::new(
                &format!("Replace '{w}' with: "),
                PKind::QrTo(w),
                None,
            ));
        } else {
            self.say("No word under cursor");
        }
    }

    fn vim_forward_word(&mut self) {
        let b = self.buf_mut();
        let mut p = b.cursor;

        if let Some(c) = b.char_at(p) {
            if is_word(c) {
                while let Some(c2) = b.char_at(p) {
                    if is_word(c2) {
                        if let Some(next) = b.next_pos(p) {
                            p = next;
                        } else {
                            break;
                        }
                    } else {
                        break;
                    }
                }
            } else if !c.is_whitespace() {
                while let Some(c2) = b.char_at(p) {
                    if !is_word(c2) && !c2.is_whitespace() {
                        if let Some(next) = b.next_pos(p) {
                            p = next;
                        } else {
                            break;
                        }
                    } else {
                        break;
                    }
                }
            }
        }

        while let Some(c) = b.char_at(p) {
            if c.is_whitespace() {
                if let Some(next) = b.next_pos(p) {
                    p = next;
                } else {
                    break;
                }
            } else {
                break;
            }
        }

        b.cursor = p;
    }

    fn delete_visual_selection(&mut self) {
        let b = self.buf();
        let Some(m) = b.mark else { return };

        let cur = b.cursor;

        if self.vim_mode == VimMode::VisualLine {
            let min_l = m.line.min(cur.line);
            let max_l = m.line.max(cur.line);

            let start = Pos::new(min_l, 0);
            let end = if max_l + 1 < b.line_count() {
                Pos::new(max_l + 1, 0)
            } else {
                Pos::new(max_l, b.line_len(max_l))
            };

            let text = b.text_in(start, end);
            if let Some(reg) = self.vim_register.take() {
                self.vim_registers.insert(reg, text.clone());
                if matches!(reg, '+' | '*') { crate::clipboard::set_clipboard(&text); }
            }
            for n in (2..=9).rev() {
                if let Some(prev) = self.vim_registers.get(&(char::from_digit(n - 1, 10).unwrap())).cloned() {
                    self.vim_registers.insert(char::from_digit(n, 10).unwrap(), prev);
                }
            }
            self.vim_registers.insert('1', text.clone());
            self.buf_mut().delete(start, end);
            self.buf_mut().cursor = start;
            self.buf_mut().mark_active = false;
            self.kill(&text, false);
        } else {
            let (start, mut end) = if m <= cur {
                (m, cur)
            } else {
                (cur, m)
            };

            if let Some(next) = b.next_pos(end) {
                end = next;
            }

            let text = b.text_in(start, end);
            if let Some(reg) = self.vim_register.take() {
                self.vim_registers.insert(reg, text.clone());
                if matches!(reg, '+' | '*') { crate::clipboard::set_clipboard(&text); }
            }
            for n in (2..=9).rev() {
                if let Some(prev) = self.vim_registers.get(&(char::from_digit(n - 1, 10).unwrap())).cloned() {
                    self.vim_registers.insert(char::from_digit(n, 10).unwrap(), prev);
                }
            }
            self.vim_registers.insert('1', text.clone());
            self.buf_mut().delete(start, end);
            self.buf_mut().cursor = start;
            self.buf_mut().mark_active = false;
            self.kill(&text, false);
        }
    }

    fn yank_visual_selection(&mut self) {
        let b = self.buf();
        let Some(m) = b.mark else { return };

        let cur = b.cursor;

        let (start, end) = if self.vim_mode == VimMode::VisualLine {
            let min_l = m.line.min(cur.line);
            let max_l = m.line.max(cur.line);

            let s = Pos::new(min_l, 0);
            let e = if max_l + 1 < b.line_count() {
                Pos::new(max_l + 1, 0)
            } else {
                Pos::new(max_l, b.line_len(max_l))
            };

            (s, e)
        } else {
            let (s, mut e) = if m <= cur {
                (m, cur)
            } else {
                (cur, m)
            };

            if let Some(next) = b.next_pos(e) {
                e = next;
            }

            (s, e)
        };

        let text = b.text_in(start, end);

        self.vim_registers.insert('0', text.clone());
        if let Some(reg) = self.vim_register.take() {
            self.vim_registers.insert(reg, text.clone());
            if matches!(reg, '+' | '*') { crate::clipboard::set_clipboard(&text); }
        }
        crate::clipboard::set_clipboard(&text);
        self.kill(&text, false);
        self.buf_mut().mark_active = false;
        self.say("Yanked selection");
    }

    pub fn vim_select_directory(&mut self) {
        let root = self.workspace_root();
        self.select_directory_from(&root, PKind::SelectDirectory, "Select directory: ");
    }

    pub fn vim_select_home_directory(&mut self) {
        let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
            self.say("Home directory is not available");
            return;
        };
        self.select_directory_from(&home, PKind::WorkspaceDirectory, "Select home directory: ");
    }

    fn project_tree_cmd(&mut self) {
        if self.project_tree_open {
            self.project_tree_open = false;
            self.project_tree_focused = false;
            return;
        }

        let root = self
            .active_workspace_root()
            .map(std::path::Path::to_path_buf)
            .or_else(|| self.proj_root.clone())
            .or_else(|| self.repo_here().and_then(|repo| crate::git::workdir(&repo)))
            .unwrap_or_else(|| self.workspace_root());
        self.open_project_tree(&root);
    }

    fn select_directory_from(&mut self, root: &std::path::Path, kind: PKind, label: &str) {
        let ignored = [
            ".git",
            "node_modules",
            "dist",
            "build",
            ".cache",
            ".npm",
            ".cargo",
            ".rustup",
            "venv",
            ".venv",
            "__pycache__",
            "target",
            "vendor",
            "staticfiles",
            "coverage",
            ".local",
            ".ssh",
            ".gnupg",
            ".mozilla",
            ".var",
            ".docker",
            ".vscode-server",
            ".thunderbird",
            ".tox",
        ];

        let (sender, receiver) = std::sync::mpsc::sync_channel(4);
        self.directory_search = Some(PendingDirectorySearch { receiver });
        self.start_prompt(Prompt::new(
            &format!("{label} (searching...)"),
            kind,
            Some(Vec::new()),
        ));

        let root = root.to_path_buf();
        std::thread::spawn(move || {
            let mut command = std::process::Command::new("find");
            command
                .arg(&root)
                .args(["-mindepth", "1", "-maxdepth", "6"]);
            if !ignored.is_empty() {
                command.arg("(");
                for (index, name) in ignored.iter().enumerate() {
                    if index > 0 {
                        command.arg("-o");
                    }
                    command.arg("-name").arg(name);
                }
                command.args([
                    "-o", "(", "-name", ".*", "!", "-name", ".config", ")", ")", "-prune", "-o",
                    "-type", "d", "-print0",
                ]);
            } else {
                command.args(["-type", "d", "-print0"]);
            }
            command.stdout(std::process::Stdio::piped());
            command.stderr(std::process::Stdio::null());

            let mut child = match command.spawn() {
                Ok(child) => child,
                Err(error) => {
                    let _ = sender.send(DirectorySearchEvent::Finished(Err(error.to_string())));
                    return;
                }
            };
            let Some(stdout) = child.stdout.take() else {
                let _ = child.kill();
                let _ = child.wait();
                let _ = sender.send(DirectorySearchEvent::Finished(Err(
                    "find did not provide an output stream".to_string(),
                )));
                return;
            };

            let mut reader = std::io::BufReader::new(stdout);
            let mut batch = Vec::with_capacity(64);
            let read_result = loop {
                let mut path = Vec::new();
                match std::io::BufRead::read_until(&mut reader, 0, &mut path) {
                    Ok(0) => break Ok(()),
                    Ok(_) => {
                        if path.last() == Some(&0) {
                            path.pop();
                        }
                        if !path.is_empty() {
                            batch.push(String::from_utf8_lossy(&path).into_owned());
                        }
                        if batch.len() >= 64 {
                            if sender
                                .send(DirectorySearchEvent::Batch(std::mem::take(&mut batch)))
                                .is_err()
                            {
                                let _ = child.kill();
                                let _ = child.wait();
                                return;
                            }
                            batch = Vec::with_capacity(64);
                        }
                    }
                    Err(error) => break Err(error.to_string()),
                }
            };

            if let Err(error) = read_result {
                let _ = child.kill();
                let _ = child.wait();
                let _ = sender.send(DirectorySearchEvent::Finished(Err(format!(
                    "cannot read find output: {error}"
                ))));
                return;
            }
            if !batch.is_empty() && sender.send(DirectorySearchEvent::Batch(batch)).is_err() {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }

            let result = match child.wait() {
                Ok(status) if status.success() => Ok(()),
                Ok(status) => Err(format!("find exited with {status}")),
                Err(error) => Err(format!("cannot wait for find: {error}")),
            };
            let _ = sender.send(DirectorySearchEvent::Finished(result));
        });
    }
}

fn transform_case(text: &str, operation: char) -> String {
    text.chars()
        .flat_map(|character| match operation {
            'u' => character.to_lowercase().collect::<Vec<_>>(),
            'U' => character.to_uppercase().collect::<Vec<_>>(),
            _ if character.is_uppercase() => character.to_lowercase().collect(),
            _ => character.to_uppercase().collect(),
        })
        .collect()
}

fn find_identifier(line: &[char], identifier: &[char]) -> Option<usize> {
    if identifier.is_empty() || identifier.len() > line.len() {
        return None;
    }
    line.windows(identifier.len()).enumerate().find_map(|(column, slice)| {
        let before_is_word = column > 0 && crate::buffer::is_word(line[column - 1]);
        let after = column + identifier.len();
        let after_is_word = after < line.len() && crate::buffer::is_word(line[after]);
        (slice == identifier && !before_is_word && !after_is_word).then_some(column)
    })
}

fn is_declaration_line(line: &[char], column: usize, length: usize) -> bool {
    let prefix = line[..column].iter().collect::<String>();
    let suffix = line[column + length..].iter().collect::<String>();
    let declaration_keywords = [
        "let", "var", "const", "fn", "func", "function", "def", "class", "struct",
        "enum", "type", "trait", "interface", "static", "val", "export",
    ];
    if prefix
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .any(|token| declaration_keywords.contains(&token))
    {
        return true;
    }

    let previous = prefix
        .trim_end_matches(['*', '&'])
        .split_whitespace()
        .last()
        .unwrap_or("");
    let control_keywords = [
        "if", "else", "return", "while", "for", "switch", "case", "throw", "new",
        "yield", "await", "match", "in",
    ];
    !previous.is_empty()
        && !control_keywords.contains(&previous)
        && (suffix.trim_start().starts_with('(')
            || suffix.trim_start().starts_with('=')
            || suffix.trim_start().starts_with(';')
            || suffix.trim_start().starts_with(':'))
}
