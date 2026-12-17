//! Rendering with ratatui: text area, git gutter, mode line, echo area.
use crate::buffer::*;
use crate::editor::*;
use crate::image_widget::ImageWidget;
use crate::syntax::palette::*;
use crate::syntax::{
    Highlighter, is_basic_theme, is_github_dark_theme, is_reverse_theme, is_solar_theme,
    is_vim_vim_theme, terminal_theme_style,
};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget, Wrap};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use unicode_width::UnicodeWidthChar;

fn bold() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}

fn fg(color: Color) -> Style {
    Style::default().fg(color)
}

fn special_styles(kind: BufKind, line: &str, meta: Option<&LineMeta>) -> Option<Vec<Style>> {
    let length = line.chars().count();
    let mut styles = vec![Style::default(); length];

    let mut paint = |a: usize, b: usize, style: Style| {
        for style_cell in styles.iter_mut().take(b.min(length)).skip(a) {
            *style_cell = style;
        }
    };

    match kind {
        BufKind::GitStatus => {
            if line.starts_with("Repository:") || line.starts_with("Branch:") {
                paint(0, 11, fg(c(TYPE)).add_modifier(Modifier::BOLD));
            } else if line == "Nothing to commit, working tree clean" {
                paint(
                    0,
                    length,
                    fg(git_staged_color()).add_modifier(Modifier::BOLD),
                );
            } else if line.starts_with("Staged") {
                paint(
                    0,
                    length,
                    fg(git_staged_color()).add_modifier(Modifier::BOLD),
                );
            } else if line.starts_with("Unstaged") {
                paint(
                    0,
                    length,
                    fg(git_unstaged_color()).add_modifier(Modifier::BOLD),
                );
            } else if line.starts_with("Untracked") {
                paint(
                    0,
                    length,
                    fg(git_untracked_color()).add_modifier(Modifier::BOLD),
                );
            } else if line.starts_with(" s stage") {
                paint(0, length, fg(c(DIM)));
            } else if let Some(LineMeta::File { staged, .. }) = meta {
                let color = if *staged {
                    git_staged_color()
                } else if line.trim_start().starts_with('?') {
                    git_untracked_color()
                } else {
                    git_unstaged_color()
                };

                if is_basic_theme() {
                    paint(0, length, fg(c(FG)));
                    paint(2, 3, fg(color).add_modifier(Modifier::BOLD));
                } else {
                    paint(0, length, fg(color));
                    paint(2, 3, fg(color).add_modifier(Modifier::BOLD));
                }
            }
        }
        BufKind::GitLog => {
            if matches!(meta, Some(LineMeta::Commit(_))) {
                paint(0, 7, fg(git_commit_id_color()).add_modifier(Modifier::BOLD));
                paint(9, 19, fg(c(DIM)));
                paint(21, 30, fg(c(DIM)));
                paint(32, 46, fg(c(INFO)));
                if is_basic_theme() {
                    paint(48, length, fg(c(FG)).add_modifier(Modifier::BOLD));
                }
            } else if line == "Git stashes" {
                paint(0, length, fg(c(TYPE)).add_modifier(Modifier::BOLD));
            } else if line.starts_with("stash@{") {
                if let Some(end) = line.find('}') {
                    paint(
                        0,
                        end + 1,
                        fg(git_commit_id_color()).add_modifier(Modifier::BOLD),
                    );
                    paint(end + 3, end + 43, fg(c(DIM)));
                }
            }
        }
        BufKind::Grep => match meta {
            Some(LineMeta::Grep {
                path,
                line: line_number,
                match_start,
                match_end,
            }) => {
                let path_length = path.chars().count();

                paint(0, path_length, fg(c(TYPE)));
                let snippet_start = path_length + 1 + line_number.to_string().len() + 2;
                paint(path_length, snippet_start, fg(c(INFO)));
                paint(
                    snippet_start + match_start,
                    snippet_start + match_end,
                    Style::default().bg(search_bg()).fg(search_fg()),
                );
            }
            _ => paint(0, length, bold()),
        },
        BufKind::Run => match meta {
            Some(LineMeta::Grep {
                path,
                line: line_number,
                match_start,
                match_end,
            }) => {
                let path_length = path.chars().count();

                paint(0, path_length, fg(c(TYPE)));
                let snippet_start = path_length + 1 + line_number.to_string().len() + 2;
                paint(path_length, snippet_start, fg(c(INFO)));
                paint(
                    snippet_start + match_start,
                    snippet_start + match_end,
                    Style::default().bg(search_bg()).fg(search_fg()),
                );
            }
            _ if line.starts_with("$ ") => {
                paint(0, 2, fg(c(DIM)));
                paint(2, length, fg(c(TYPE)).add_modifier(Modifier::BOLD));
            }
            _ if line.starts_with("Directory:") => {
                paint(
                    0,
                    "Directory:".len(),
                    fg(c(TYPE)).add_modifier(Modifier::BOLD),
                );
                paint("Directory:".len(), length, fg(c(DIM)));
            }
            _ if line.starts_with("Command running...") => {
                paint(0, length, fg(c(INFO)).add_modifier(Modifier::BOLD));
            }
            _ if line.starts_with("Process exited with code ") => {
                let successful = line
                    .strip_prefix("Process exited with code ")
                    .and_then(|code| code.parse::<i32>().ok())
                    == Some(0);
                let color = if successful { c(INFO) } else { c(ERROR) };
                paint(0, length, fg(color).add_modifier(Modifier::BOLD));
            }
            _ if line.starts_with("Process terminated")
                || line.starts_with("Could not start command:") =>
            {
                paint(0, length, fg(c(ERROR)).add_modifier(Modifier::BOLD));
            }
            _ if line.starts_with("Process stopped by user") => {
                paint(0, length, fg(warn_color()).add_modifier(Modifier::BOLD));
            }
            _ if line.starts_with("Command finished in ") => {
                paint(0, length, fg(c(DIM)));
            }
            _ => {
                let lower = line.to_lowercase();
                if lower.contains("error") || lower.contains("fatal") {
                    paint(0, length, fg(c(ERROR)));
                } else if lower.contains("warning") {
                    paint(0, length, fg(warn_color()));
                }
            }
        },
        BufKind::GitBlame => {
            paint(0, 7, fg(git_commit_id_color()));
            paint(8, 22, fg(c(INFO)));
            paint(23, 36, fg(c(DIM)));
        }
        BufKind::Dired => {
            if meta.is_none() {
                paint(0, length, bold());
            } else if line.ends_with('/') {
                let style = if is_vim_vim_theme() {
                    fg(Color::Rgb(13, 205, 205)).add_modifier(Modifier::BOLD)
                } else {
                    fg(c(FUNC)).add_modifier(Modifier::BOLD)
                };
                paint(0, length, style);
            }
        }
        BufKind::List | BufKind::Help => {
            if !line.starts_with(' ') && !line.is_empty() || line.starts_with(" MR") {
                paint(0, length, bold());
            }
        }
        _ => return None,
    }

    Some(styles)
}

fn apply_grep_syntax(
    line: &str,
    meta: Option<&LineMeta>,
    styles: &mut [Style],
    highlighters: &mut HashMap<String, Highlighter>,
) {
    let Some(LineMeta::Grep {
        path,
        line: line_number,
        match_start,
        match_end,
    }) = meta
    else {
        return;
    };
    let snippet_start = path.chars().count() + 1 + line_number.to_string().len() + 2;
    let snippet: String = line.chars().skip(snippet_start).collect();
    let highlighter = highlighters
        .entry(path.clone())
        .or_insert_with(|| Highlighter::detect(Some(Path::new(path)), ""));
    highlighter.invalidate(0);
    let Some(syntax_styles) = highlighter.line_styles(&[snippet], 0) else {
        return;
    };

    for (offset, syntax_style) in syntax_styles.iter().enumerate() {
        let index = snippet_start + offset;
        if let Some(style) = styles.get_mut(index) {
            *style = style.patch(*syntax_style);
            if offset >= *match_start && offset < *match_end {
                *style = style.patch(Style::default().fg(search_fg()).bg(search_bg()));
            }
        }
    }
}

fn apply_hover_code_syntax(
    buffer: &Buffer,
    line_index: usize,
    styles: &mut [Style],
    cached_blocks: &mut HashMap<usize, Vec<Arc<[Style]>>>,
) {
    let Some(LineMeta::LspCode { language, start }) = buffer.meta.get(line_index) else {
        return;
    };
    let start = *start;
    let language = language.clone();
    let block_styles = cached_blocks.entry(start).or_insert_with(|| {
        let mut lines = Vec::new();
        let mut index = start;
        while let Some(LineMeta::LspCode {
            language: block_language,
            start: block_start,
        }) = buffer.meta.get(index)
        {
            if *block_start != start || block_language != &language {
                break;
            }
            lines.push(buffer.line_text(index).unwrap_or_default());
            index += 1;
        }

        let lowercase = language.to_ascii_lowercase();
        let extension = match lowercase.as_str() {
            "typescript" => "ts",
            "typescriptreact" => "tsx",
            "javascript" => "js",
            "javascriptreact" => "jsx",
            "python" => "py",
            "rust" => "rs",
            "bash" | "shellscript" => "sh",
            other => other,
        };
        let path = format!("hover.{extension}");
        let mut highlighter = Highlighter::detect(Some(Path::new(&path)), "");
        (0..lines.len())
            .filter_map(|line| highlighter.line_styles(&lines, line))
            .collect()
    });

    if let Some(code_styles) = line_index
        .checked_sub(start)
        .and_then(|offset| block_styles.get(offset))
    {
        for (style, syntax_style) in styles.iter_mut().zip(code_styles.iter()) {
            *style = style.patch(*syntax_style);
        }
    }
}

fn apply_sql_result_styles(
    line: &str,
    line_index: usize,
    header_line: Option<usize>,
    styles: &mut [Style],
) {
    let mut paint = |start: usize, end: usize, style: Style| {
        for cell in styles.iter_mut().take(end).skip(start) {
            *cell = style;
        }
    };

    for label in ["Database:", "Tables (from SQL):"] {
        if let Some(value) = line.strip_prefix(label) {
            let label_length = label.chars().count();
            paint(0, label_length, fg(c(TYPE)).add_modifier(Modifier::BOLD));
            paint(label_length, line.chars().count(), fg(c(INFO)));
            if value.is_empty() {
                paint(label_length, line.chars().count(), fg(c(DIM)));
            }
            return;
        }
    }

    if line.starts_with('+') && line.chars().all(|character| matches!(character, '+' | '-')) {
        paint(0, line.chars().count(), fg(c(DIM)));
    } else if line.starts_with('|') && line.ends_with('|') {
        if Some(line_index) == header_line {
            paint(
                0,
                line.chars().count(),
                fg(c(TYPE)).add_modifier(Modifier::BOLD),
            );
        } else {
            let mut offset = 0;
            for cell in line.split('|') {
                let value = cell.trim();
                let leading = cell
                    .chars()
                    .take_while(|character| character.is_whitespace())
                    .count();
                let start = offset + leading;
                let end = start + value.chars().count();
                let style = if value.eq_ignore_ascii_case("null") {
                    fg(c(DIM))
                } else if value.eq_ignore_ascii_case("true") {
                    fg(c(INFO))
                } else if value.eq_ignore_ascii_case("false") {
                    fg(c(ERROR))
                } else if value.parse::<f64>().is_ok() {
                    fg(c(CONST))
                } else {
                    fg(c(FG))
                };
                paint(start, end, style);
                offset += cell.chars().count() + 1;
            }
            for (index, character) in line.chars().enumerate() {
                if character == '|' {
                    paint(index, index + 1, fg(c(DIM)));
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_line(
    buffer: &mut ratatui::buffer::Buffer,
    x0: u16,
    y: u16,
    width: usize,
    left: usize,
    tab: usize,
    line: &str,
    styles: Option<&[Style]>,
    overlays: &[(usize, usize, Style)],
) {
    let mut display_column = 0usize;

    for (index, character) in line.chars().enumerate() {
        let cell_width = if character == '\t' {
            tab - display_column % tab
        } else if character.is_control() {
            1
        } else {
            character.width().unwrap_or(0)
        };

        let mut style = styles
            .and_then(|styles| styles.get(index))
            .copied()
            .unwrap_or_default();

        for (start, end, overlay) in overlays {
            if index >= *start && index < *end {
                style = style.patch(*overlay);
            }
        }

        if display_column >= left && display_column + cell_width <= left + width && cell_width > 0 {
            let x = x0 + (display_column - left) as u16;

            if character == '\t' {
                for offset in 0..cell_width {
                    buffer.set_string(x + offset as u16, y, " ", style);
                }
            } else if character.is_control() {
                buffer.set_string(x, y, "·", style);
            } else {
                buffer.set_string(x, y, character.to_string(), style);
            }
        }

        display_column += cell_width;

        if display_column >= left + width {
            break;
        }
    }
}

fn terminal_color(color: vt100::Color) -> Color {
    match color {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(index) => Color::Indexed(index),
        vt100::Color::Rgb(red, green, blue) => Color::Rgb(red, green, blue),
    }
}

fn render_terminal_window(
    frame_buffer: &mut ratatui::buffer::Buffer,
    editor: &Editor,
    rect: Rect,
    is_active: bool,
    cursor_position: &mut Option<(u16, u16)>,
) {
    let Some(terminal) = &editor.terminal else {
        return;
    };
    let screen = terminal.screen();
    let text_height = rect.height.saturating_sub(1);

    for row in 0..text_height {
        for col in 0..rect.width {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let mut style = Style::default()
                .fg(terminal_color(cell.fgcolor()))
                .bg(terminal_color(cell.bgcolor()));
            if cell.bold() {
                style = style.add_modifier(Modifier::BOLD);
            }
            if cell.dim() {
                style = style.add_modifier(Modifier::DIM);
            }
            if cell.italic() {
                style = style.add_modifier(Modifier::ITALIC);
            }
            if cell.underline() {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
            if cell.inverse() {
                style = style.add_modifier(Modifier::REVERSED);
            }
            let contents = if cell.has_contents() {
                cell.contents()
            } else {
                " "
            };
            frame_buffer.set_string(rect.x + col, rect.y + row, contents, style);
        }
    }

    let mode_line_y = rect.y + rect.height - 1;
    let mode_style = status_line_style(is_active);
    frame_buffer.set_string(
        rect.x,
        mode_line_y,
        " ".repeat(rect.width as usize),
        mode_style,
    );
    frame_buffer.set_string(
        rect.x,
        mode_line_y,
        " *terminal*  C-x o: switch pane | C-x 0: close",
        mode_style,
    );

    if is_active && !screen.hide_cursor() {
        let (row, col) = screen.cursor_position();
        if row < text_height && col < rect.width {
            *cursor_position = Some((rect.x + col, rect.y + row));
        }
    }
}

fn render_window(
    frame_buffer: &mut ratatui::buffer::Buffer,
    editor: &mut Editor,
    window: &Window,
    rect: Rect,
    is_active: bool,
    highlight_range: Option<(Pos, Pos)>,
    cursor_position: &mut Option<(u16, u16)>,
) {
    if window.buf_idx >= editor.bufs.len() {
        return;
    }
    if editor.bufs[window.buf_idx].kind == BufKind::Image {
        let text_height = rect.height.saturating_sub(1);
        let img_rect = Rect {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: text_height,
        };
        let image_widget = ImageWidget::new(&mut editor.bufs[window.buf_idx]);
        image_widget.render(img_rect, frame_buffer);

        let buffer = &editor.bufs[window.buf_idx];
        let mode_line_y = rect.y + rect.height.saturating_sub(1);
        let mode_style = status_line_style(is_active);
        frame_buffer.set_string(
            rect.x,
            mode_line_y,
            " ".repeat(rect.width as usize),
            mode_style,
        );
        let mode_str = match buffer.image_render_mode {
            crate::buffer::ImageRenderMode::Graphic => "Graphic",
            crate::buffer::ImageRenderMode::Quadrants => "Quadrants",
        };
        let info = if let Some(img) = &buffer.image_data {
            format!(
                " {} ({}x{}) | Mode: {} (t: toggle) | Zoom: {:.0}% | [+/-: zoom, hjkl: pan, f: fit]",
                buffer.name,
                img.width(),
                img.height(),
                mode_str,
                buffer.image_zoom * 100.0,
            )
        } else {
            format!(" {} [Image]", buffer.name)
        };
        frame_buffer.set_string(rect.x, mode_line_y, info, mode_style);
        return;
    }
    if editor.bufs[window.buf_idx].kind == BufKind::Terminal {
        let resize_error = editor.terminal.as_mut().and_then(|terminal| {
            terminal
                .resize(rect.width, rect.height.saturating_sub(1))
                .err()
        });
        if let Some(error) = resize_error {
            editor.say(format!("Could not resize terminal: {error}"));
        }
        render_terminal_window(frame_buffer, editor, rect, is_active, cursor_position);
        return;
    }

    let git_info = if is_active { editor.git.clone() } else { None };
    let search_highlight = editor.search_highlight;
    let ai_suggestion = if is_active && editor.vim_mode == VimMode::Insert {
        editor.current_ai_suggestion().map(str::to_string)
    } else {
        None
    };

    let lsp_enabled = editor.lsp_enabled;
    let diagnostic_path = editor.bufs[window.buf_idx].path.clone();
    let diagnostic_gutter_width = usize::from(
        lsp_enabled
            && editor.bufs[window.buf_idx].kind == BufKind::File
            && diagnostic_path.is_some(),
    );
    let mut diagnostic_lines = HashMap::<usize, u64>::new();
    if let Some(path) = diagnostic_path.as_ref() {
        if let Some(diagnostics) = editor.lsp_diagnostics.get(path) {
            for diagnostic in diagnostics {
                let Some(line) = diagnostic
                    .pointer("/range/start/line")
                    .and_then(serde_json::Value::as_u64)
                    .map(|line| line as usize)
                else {
                    continue;
                };
                let severity = diagnostic
                    .get("severity")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(4);
                diagnostic_lines
                    .entry(line)
                    .and_modify(|current| *current = (*current).min(severity))
                    .or_insert(severity);
            }
        }
    }

    let buffer = &mut editor.bufs[window.buf_idx];
    let line_numbers =
        (editor.line_numbers || editor.relative_line_numbers) && buffer.kind.shows_line_numbers();

    let git_gutter_width = if buffer.kind == BufKind::File && buffer.git_tracked {
        1
    } else {
        0
    };

    let line_count = buffer.line_count();
    let line_number_width = if line_numbers {
        line_count.to_string().len() + 1
    } else {
        0
    };

    let gutter_width = git_gutter_width + diagnostic_gutter_width;
    let prefix_width = gutter_width + line_number_width;
    let text_width = (rect.width as usize).saturating_sub(prefix_width);
    let text_height = (rect.height as usize).saturating_sub(1);

    let top = if is_active {
        buffer.top
    } else {
        window.top.min(line_count.saturating_sub(1))
    };

    let left = if is_active { buffer.left } else { window.left };

    let cursor = if is_active {
        buffer.cursor
    } else {
        window.cursor
    };

    let selection = if buffer.mark_active && is_active {
        buffer.mark.map(|mark| {
            if mark <= cursor {
                (mark, cursor)
            } else {
                (cursor, mark)
            }
        })
    } else {
        None
    };
    let (tab_width, kind) = (buffer.tab_width, buffer.kind);

    let mut grep_highlighters = HashMap::new();
    let mut hover_code_blocks = HashMap::new();
    let mut visual_row = 0;
    for line_index in top..line_count {
        if visual_row >= text_height {
            break;
        }

        let line = buffer.line_text(line_index).unwrap_or_default();
        let styles = match kind {
            BufKind::File | BufKind::GitDiff => buffer.line_styles_with_text(line_index, &line),
            BufKind::Help if buffer.hl.name == "Markdown" => {
                let mut styles = buffer
                    .line_styles_with_text(line_index, &line)
                    .map(|styles| styles.to_vec());
                if let Some(styles) = styles.as_mut() {
                    apply_hover_code_syntax(buffer, line_index, styles, &mut hover_code_blocks);
                }
                styles.map(Arc::from)
            }
            BufKind::List
                if buffer
                    .syntax_start_line
                    .is_some_and(|start_line| line_index >= start_line) =>
            {
                buffer.line_styles_from_with_text(
                    buffer.syntax_start_line.unwrap(),
                    line_index,
                    &line,
                )
            }
            kind => {
                let mut styles = special_styles(kind, &line, buffer.meta.get(line_index));
                if kind == BufKind::Grep {
                    if let Some(styles) = styles.as_mut() {
                        apply_grep_syntax(
                            &line,
                            buffer.meta.get(line_index),
                            styles,
                            &mut grep_highlighters,
                        );
                    }
                }
                if kind == BufKind::List && buffer.sql_result {
                    if let Some(styles) = styles.as_mut() {
                        apply_sql_result_styles(
                            &line,
                            line_index,
                            buffer.sql_table_header_line,
                            styles,
                        );
                    }
                }
                styles.map(Arc::from)
            }
        };

        let mut overlays: Vec<(usize, usize, Style)> = Vec::new();
        let line_length = line.chars().count();

        if kind == BufKind::GitDiff {
            if let Some(paths) = line.strip_prefix("diff --git ") {
                let path_start = line_length - paths.chars().count();
                if let Some(color) = git_diff_meta_color() {
                    overlays.push((0, path_start, fg(color)));
                }
                overlays.push((
                    path_start,
                    line_length,
                    fg(git_diff_hunk_color().unwrap_or(c(TYPE))).add_modifier(Modifier::BOLD),
                ));
            } else if line.starts_with("@@") {
                overlays.push((
                    0,
                    line_length,
                    git_diff_hunk_color()
                        .map(fg)
                        .unwrap_or_default()
                        .add_modifier(Modifier::BOLD),
                ));
            } else if (line.starts_with('+') && !line.starts_with("+++"))
                || (line.starts_with('-') && !line.starts_with("---"))
            {
                let color = if line.starts_with('+') {
                    git_diff_added_color()
                } else {
                    git_diff_removed_color()
                };
                if let Some(color) = color {
                    overlays.push((0, line_length, fg(color)));
                }
                overlays.push((0, 1, bold()));
            } else if line.starts_with("+++ ")
                || line.starts_with("--- ")
                || line.starts_with("index ")
                || line.starts_with("new file mode ")
                || line.starts_with("deleted file mode ")
                || line.starts_with("similarity index ")
                || line.starts_with("rename from ")
                || line.starts_with("rename to ")
                || line.starts_with("old mode ")
                || line.starts_with("new mode ")
            {
                if let Some(color) = git_diff_meta_color() {
                    overlays.push((0, line_length, fg(color).add_modifier(Modifier::BOLD)));
                }
            }
        }

        if let Some((start, end)) = selection {
            if line_index >= start.line && line_index <= end.line {
                if editor.vim_mode == VimMode::VisualLine {
                    // Line-wise Visual mode: highlight the entire line.
                    overlays.push((0, line_length, Style::default().bg(c(SEL))));
                } else if editor.vim_mode == VimMode::VisualBlock {
                    let left = buffer
                        .mark
                        .map(|m| m.col)
                        .unwrap_or(start.col)
                        .min(buffer.cursor.col);
                    let right = buffer
                        .mark
                        .map(|m| m.col)
                        .unwrap_or(start.col)
                        .max(buffer.cursor.col)
                        .saturating_add(1);
                    overlays.push((
                        left.min(line_length),
                        right.min(line_length),
                        Style::default().bg(c(SEL)),
                    ));
                } else if editor.vim_mode == VimMode::Visual {
                    // Character-wise Visual mode: highlight only from the
                    // selection start column to the cursor column.
                    let start_column = if line_index == start.line {
                        start.col
                    } else {
                        0
                    };

                    let end_column = if line_index == end.line {
                        end.col
                    } else {
                        line_length
                    };

                    if start_column < end_column {
                        overlays.push((start_column, end_column, Style::default().bg(c(SEL))));
                    }
                }
            }
        }

        if is_active && editor.vim_mode == VimMode::Insert {
            for pos in &editor.vim_multi_cursors {
                if pos.line == line_index && pos.col < line_length {
                    overlays.push((
                        pos.col,
                        pos.col + 1,
                        Style::default().bg(warn_color()).fg(Color::Black),
                    ));
                }
            }
        }

        if is_active {
            if let Some((start, end)) = highlight_range {
                if line_index >= start.line && line_index <= end.line {
                    let start_column = if line_index == start.line {
                        start.col
                    } else {
                        0
                    };

                    let end_column = if line_index == end.line {
                        end.col
                    } else {
                        line_length
                    };

                    overlays.push((
                        start_column,
                        end_column,
                        Style::default().bg(search_bg()).fg(search_fg()),
                    ));
                }
            }
            if let Some((buffer_index, start, end)) = search_highlight {
                if buffer_index == window.buf_idx && line_index == start.line {
                    overlays.push((
                        start.col,
                        end.col,
                        Style::default().bg(search_bg()).fg(search_fg()),
                    ));
                }
            }
        }

        let wrapped_segments = editor
            .wrap
            .then(|| crate::editor::wrap_segments(&line, tab_width, text_width));
        let single_segment = [(left, left.saturating_add(text_width))];
        let segments = wrapped_segments.as_deref().unwrap_or(&single_segment);
        let first_segment = if editor.wrap && line_index == top {
            segments
                .iter()
                .position(|(segment_left, _)| *segment_left == left)
                .unwrap_or(0)
        } else {
            0
        };
        for (segment_index, &(segment_left, _)) in segments.iter().enumerate().skip(first_segment) {
            if visual_row >= text_height {
                break;
            }
            let y = rect.y + visual_row as u16;
            let continuation = editor.wrap && segment_index > 0;

            if continuation {
                frame_buffer.set_string(rect.x, y, " ".repeat(prefix_width), Style::default());
            } else {
                if git_gutter_width == 1 {
                    let mark = buffer.git_marks.get(line_index).copied().unwrap_or(0);

                    let (character, style) = match mark {
                        MARK_ADDED => ("▎", fg(git_staged_color())),
                        MARK_MODIFIED => ("▎", fg(git_unstaged_color())),
                        MARK_DELETED => ("▁", fg(c(ERROR))),
                        _ => (" ", Style::default()),
                    };
                    frame_buffer.set_string(rect.x, y, character, style);
                }

                if diagnostic_gutter_width == 1 {
                    let diagnostic = diagnostic_lines.get(&line_index).copied();
                    let (character, style) = match diagnostic {
                        Some(1) => ("E", fg(Color::Red).add_modifier(Modifier::BOLD)),
                        Some(2) => ("W", fg(Color::Yellow).add_modifier(Modifier::BOLD)),
                        Some(3) => ("I", Style::default()),
                        Some(_) => ("H", Style::default()),
                        None => (" ", Style::default()),
                    };
                    frame_buffer.set_string(rect.x + git_gutter_width as u16, y, character, style);
                }

                if line_number_width > 0 {
                    let display_line_number = if editor.relative_line_numbers {
                        if line_index == cursor.line {
                            line_index + 1
                        } else {
                            line_index.abs_diff(cursor.line)
                        }
                    } else {
                        line_index + 1
                    };
                    let number = format!(
                        "{:>width$} ",
                        display_line_number,
                        width = line_number_width - 1
                    );
                    let number_style = if (is_reverse_theme() || is_vim_vim_theme())
                        && is_active
                        && line_index == cursor.line
                    {
                        cursor_line_number_style()
                    } else if (is_github_dark_theme() || is_solar_theme() || is_basic_theme())
                        && is_active
                        && line_index == cursor.line
                    {
                        fg(c(FG))
                    } else {
                        fg(c(DIM))
                    };
                    frame_buffer.set_string(rect.x + gutter_width as u16, y, number, number_style);
                }
            }

            let text_x = rect.x + prefix_width as u16;
            paint_line(
                frame_buffer,
                text_x,
                y,
                text_width,
                if editor.wrap { segment_left } else { left },
                tab_width,
                &line,
                styles.as_deref(),
                &overlays,
            );

            if let Some(suggestion) = ai_suggestion.as_deref() {
                if line_index == cursor.line {
                    let completion = suggestion.split('\n').next().unwrap_or("");
                    let cursor_column = display_col(&line, cursor.col, tab_width);
                    let segment_start = if editor.wrap { segment_left } else { left };
                    if cursor_column >= segment_start
                        && cursor_column <= segments[segment_index].1
                        && !completion.is_empty()
                    {
                        let x = text_x + cursor_column.saturating_sub(segment_start) as u16;
                        if x < rect.x + rect.width {
                            let width = (rect.x + rect.width).saturating_sub(x) as usize;
                            let overlays = [(0, completion.chars().count(), fg(c(DIM)))];
                            paint_line(
                                frame_buffer,
                                x,
                                y,
                                width,
                                0,
                                tab_width,
                                completion,
                                None,
                                &overlays,
                            );
                        }
                    }
                }
            }

            if is_active
                && (is_github_dark_theme()
                    || is_solar_theme()
                    || is_basic_theme()
                    || is_reverse_theme()
                    || is_vim_vim_theme())
                && cursor.line == line_index
                && cursor.col == line_length
            {
                let cursor_column = display_col(&line, cursor.col, tab_width);
                let segment_start = if editor.wrap { segment_left } else { left };
                if cursor_column >= segment_start && cursor_column <= segments[segment_index].1 {
                    let x = rect.x
                        + prefix_width as u16
                        + cursor_column.saturating_sub(segment_start) as u16;
                    if x < rect.x + rect.width {
                        frame_buffer.set_string(x, y, " ", cursor_style());
                    }
                }
            }

            if editor.wrap && is_active && cursor.line == line_index {
                let display_column = display_col(&line, cursor.col, tab_width);
                let segment_end = segments[segment_index].1;
                let is_last_segment = segment_index + 1 == segments.len();
                if display_column >= segment_left
                    && (display_column < segment_end
                        || (is_last_segment && display_column <= segment_end))
                {
                    let x = rect.x
                        + prefix_width as u16
                        + display_column.saturating_sub(segment_left) as u16;
                    if x < rect.x + rect.width {
                        *cursor_position = Some((x, y));
                    }
                }
            }

            visual_row += 1;
        }

        if is_active && line_index == cursor.line {
            if let Some(suggestion) = ai_suggestion.as_deref() {
                for completion_line in suggestion.split('\n').skip(1) {
                    let ghost_segments = if editor.wrap {
                        crate::editor::wrap_segments(completion_line, tab_width, text_width)
                    } else {
                        vec![(left, left.saturating_add(text_width))]
                    };
                    for &(segment_left, _) in &ghost_segments {
                        if visual_row < text_height {
                            let y = rect.y + visual_row as u16;
                            frame_buffer.set_string(
                                rect.x,
                                y,
                                " ".repeat(prefix_width),
                                Style::default(),
                            );
                            let overlays = [(0, completion_line.chars().count(), fg(c(DIM)))];
                            paint_line(
                                frame_buffer,
                                rect.x + prefix_width as u16,
                                y,
                                text_width,
                                segment_left,
                                tab_width,
                                completion_line,
                                None,
                                &overlays,
                            );
                        }
                        visual_row += 1;
                    }
                }
            }
        }
    }

    // ---- mode line
    let flag = if buffer.read_only {
        "%%"
    } else if buffer.modified {
        "**"
    } else {
        "--"
    };

    let percentage = if line_count <= text_height {
        "All".to_string()
    } else if top == 0 {
        "Top".to_string()
    } else if top + text_height >= line_count {
        "Bot".to_string()
    } else {
        format!("{}%", top * 100 / (line_count - text_height).max(1))
    };

    let language = if buffer.kind == BufKind::File {
        format!("({})  ", buffer.hl.name)
    } else {
        String::new()
    };

    let mode_badge = if is_active {
        match editor.vim_mode {
            VimMode::Normal => "[NORMAL] ",
            VimMode::Insert => "[INSERT] ",
            VimMode::Visual => "[VISUAL] ",
            VimMode::VisualLine => "[V-LINE] ",
            VimMode::VisualBlock => "[V-BLOCK] ",
        }
    } else {
        ""
    };

    let left_text = format!(
        " {mode_badge}{flag}  {}  {language}L{}/{} C{}  {percentage}",
        buffer.name,
        cursor.line + 1,
        line_count,
        cursor.col + 1,
    );

    let mut right_text = String::new();

    if is_active {
        if let Some(git) = &git_info {
            right_text = format!("git:{}", git.branch);

            if git.ahead > 0 {
                right_text.push_str(&format!(" ↑{}", git.ahead));
            }

            if git.behind > 0 {
                right_text.push_str(&format!(" ↓{}", git.behind));
            }

            if git.staged > 0 {
                right_text.push_str(&format!(" +{}", git.staged));
            }

            if git.modified > 0 {
                right_text.push_str(&format!(" ~{}", git.modified));
            }

            if git.untracked > 0 {
                right_text.push_str(&format!(" ?{}", git.untracked));
            }

            right_text.push(' ');
        }
    }

    let mode_line_style = status_line_style(is_active);

    let mode_line_y = rect.y + rect.height - 1;
    let width = rect.width as usize;

    frame_buffer.set_string(rect.x, mode_line_y, " ".repeat(width), mode_line_style);

    let left_length = left_text.chars().count();
    let right_length = right_text.chars().count();

    frame_buffer.set_string(
        rect.x,
        mode_line_y,
        left_text.chars().take(width).collect::<String>(),
        mode_line_style,
    );

    if left_length + right_length + 2 <= width {
        frame_buffer.set_string(
            rect.x + (width - right_length) as u16,
            mode_line_y,
            &right_text,
            mode_line_style.add_modifier(Modifier::BOLD),
        );
    }

    if is_active && !editor.wrap && cursor_position.is_none() {
        let display_column = display_col(
            &buffer.line_text(cursor.line).unwrap_or_default(),
            cursor.col,
            buffer.tab_width,
        );

        if cursor.line >= top && cursor.line < top + text_height && display_column >= left {
            let x = rect.x + prefix_width as u16 + (display_column - left) as u16;
            let y = rect.y + (cursor.line - top) as u16;

            if x < rect.x + rect.width && y < mode_line_y {
                *cursor_position = Some((x, y));
            }
        }
    }
}

fn render_project_tree(buffer: &mut ratatui::buffer::Buffer, editor: &Editor, rect: Rect) {
    let Some(tree) = &editor.project_tree else {
        return;
    };
    let title: String = tree
        .root
        .to_string_lossy()
        .chars()
        .take(rect.width as usize)
        .collect();
    buffer.set_string(0, 0, title, bold().fg(c(TYPE)));

    let visible_height = rect.height.saturating_sub(1) as usize;
    for (offset, entry) in tree
        .entries
        .iter()
        .skip(tree.top)
        .take(visible_height)
        .enumerate()
    {
        let marker = if entry.is_dir {
            if entry.expanded { "v " } else { "> " }
        } else {
            "  "
        };
        let suffix = if entry.is_dir { "/" } else { "" };
        let line = format!(
            "{}{}{}{}",
            "  ".repeat(entry.depth),
            marker,
            entry.name,
            suffix
        );
        let style = if entry.is_dir {
            fg(c(FUNC)).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let line: String = line.chars().take(rect.width as usize).collect();
        buffer.set_string(0, (offset + 1) as u16, line, style);
    }
}

fn truncate_display_width(text: &str, max_width: usize) -> String {
    let mut result = String::new();
    let mut width = 0;
    for character in text.chars() {
        let character_width = character.width().unwrap_or(0);
        if width + character_width > max_width {
            break;
        }
        result.push(character);
        width += character_width;
    }
    result
}

fn render_completion_popup(
    buffer: &mut ratatui::buffer::Buffer,
    area: Rect,
    echo_y: u16,
    cursor: (u16, u16),
    completion: &Completion,
) {
    let count = completion.items.len().min(5);
    if count == 0 {
        return;
    }
    let available_rows = echo_y.saturating_sub(area.y).saturating_sub(2) as usize;
    let rows = count.min(available_rows);
    if rows == 0 {
        return;
    }

    let max_item_width = completion
        .items
        .iter()
        .take(rows)
        .map(|item| unicode_width::UnicodeWidthStr::width(item.as_str()))
        .max()
        .unwrap_or(0);
    let panel_width = max_item_width.saturating_add(5).min(area.width as usize);
    if panel_width < 4 {
        return;
    }
    let panel_width = panel_width as u16;
    let panel_height = rows as u16 + 2;
    let right = area.x.saturating_add(area.width);
    let preferred_x = cursor.0.saturating_add(1);
    let x = if preferred_x.saturating_add(panel_width) <= right {
        preferred_x
    } else {
        right.saturating_sub(panel_width).max(area.x)
    };

    let below = cursor.1.saturating_add(1);
    let y = if below.saturating_add(panel_height) <= echo_y {
        below
    } else {
        cursor.1.saturating_sub(panel_height)
    };
    if y < area.y || y.saturating_add(panel_height) > echo_y {
        return;
    }

    let border_style = Style::default().fg(border_color()).bg(c(LINE));
    let body_style = Style::default().fg(c(FG)).bg(c(LINE));
    let selected_style = menu_selected_style();
    let inner_width = panel_width.saturating_sub(2) as usize;
    let top = format!("┌{}┐", "─".repeat(inner_width));
    let bottom = format!("└{}┘", "─".repeat(inner_width));
    buffer.set_string(x, y, top, border_style);

    for index in 0..rows {
        let row_y = y + index as u16 + 1;
        buffer.set_string(x, row_y, "│", border_style);
        buffer.set_string(x + 1, row_y, " ".repeat(inner_width), body_style);
        let style = if index == completion.selected {
            selected_style
        } else {
            body_style
        };
        let item_width = inner_width.saturating_sub(3);
        let item = truncate_display_width(&completion.items[index], item_width);
        let marker = if index == completion.selected {
            "> "
        } else {
            "  "
        };
        buffer.set_string(x + 1, row_y, format!("{marker}{item}"), style);
        buffer.set_string(x + panel_width - 1, row_y, "│", border_style);
    }
    buffer.set_string(x, y + panel_height - 1, bottom, border_style);
}

fn render_prompt_results_popup(
    buffer: &mut ratatui::buffer::Buffer,
    area: Rect,
    echo_y: u16,
    prompt: &Prompt,
) -> Option<(u16, u16)> {
    let count = prompt.matches.len();
    let available_height = echo_y.saturating_sub(area.y) as usize;
    if available_height < 4 || area.width < 8 {
        return None;
    }
    let is_grep = matches!(&prompt.kind, PKind::ProjGrepResults { .. });
    let panel_width = ((area.width as usize * if is_grep { 8 } else { 7 } / 10)
        .max(24)
        .min(area.width as usize)) as u16;
    let panel_height = if is_grep {
        ((available_height * 7 / 10).max(6).min(available_height)) as u16
    } else {
        ((available_height * 6 / 10).max(6).min(available_height)) as u16
    };
    if panel_height < 4 {
        return None;
    }
    let rows = panel_height.saturating_sub(4) as usize;
    let x = area
        .x
        .saturating_add(area.width.saturating_sub(panel_width) / 2);
    let y = area
        .y
        .saturating_add((available_height as u16).saturating_sub(panel_height) / 2);

    let border_style = Style::default().fg(border_color()).bg(c(LINE));
    let body_style = Style::default().fg(c(FG)).bg(c(LINE));
    let input_style = body_style.add_modifier(Modifier::BOLD);
    let selected_style = menu_selected_style();
    let inner_width = panel_width.saturating_sub(2) as usize;
    let grep_preview = is_grep && inner_width >= 42;
    let list_width = if grep_preview {
        inner_width * 40 / 100
    } else {
        inner_width
    };
    let preview_width = inner_width.saturating_sub(list_width + 1);
    let preview_entry = match (&prompt.kind, prompt.matches.get(prompt.sel)) {
        (PKind::ProjGrepResults { entries, .. }, Some(selected)) => entries
            .iter()
            .find(|(label, _, _)| label == selected)
            .and_then(|(_, meta, lines)| match meta {
                LineMeta::Grep { path, line, .. } => Some((path.as_str(), *line, lines.as_slice())),
                _ => None,
            }),
        _ => None,
    };
    let preview_texts = preview_entry
        .map(|(_, _, lines)| {
            lines
                .iter()
                .map(|(_, text)| text.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut preview_highlighter =
        preview_entry.map(|(path, _, _)| Highlighter::detect(Some(Path::new(path)), ""));
    let preview_start = preview_entry
        .map(|(_, match_line, preview_lines)| {
            let visible_lines = rows.saturating_sub(1);
            let match_index = preview_lines
                .iter()
                .position(|(line_number, _)| *line_number == match_line)
                .unwrap_or(0);
            match_index
                .saturating_sub(visible_lines / 2)
                .min(preview_lines.len().saturating_sub(visible_lines))
        })
        .unwrap_or(0);
    let top = format!("┌{}┐", "─".repeat(inner_width));
    let bottom = format!("└{}┘", "─".repeat(inner_width));
    let separator = format!("├{}┤", "─".repeat(inner_width));

    for row in 0..panel_height {
        for col in 0..panel_width {
            if let Some(cell) = buffer.cell_mut((x + col, y + row)) {
                cell.set_style(body_style);
            }
        }
    }

    let field_width = inner_width.saturating_sub(2);
    let display_input = prompt.display_input();
    let field = format!("{}{}", prompt.label, display_input);
    let field = truncate_display_width(&field, field_width);
    buffer.set_string(x, y, top, border_style);
    buffer.set_string(x, y + 1, "│", border_style);
    buffer.set_string(x + 1, y + 1, " ".repeat(inner_width), body_style);
    buffer.set_string(x + 2, y + 1, field, input_style);
    buffer.set_string(x + panel_width - 1, y + 1, "│", border_style);
    buffer.set_string(x, y + 2, separator, border_style);

    let before_cursor: String = display_input.chars().take(prompt.cur).collect();
    let cursor_offset = unicode_width::UnicodeWidthStr::width(prompt.label.as_str())
        .saturating_add(unicode_width::UnicodeWidthStr::width(
            before_cursor.as_str(),
        ))
        .min(field_width.saturating_sub(1)) as u16;
    let input_cursor = Some((x + 2 + cursor_offset, y + 1));
    let start = prompt
        .sel
        .saturating_sub(rows.saturating_sub(1))
        .min(count.saturating_sub(rows));

    for row in 0..rows {
        let row_y = y + row as u16 + 3;
        buffer.set_string(x, row_y, "│", border_style);
        buffer.set_string(x + 1, row_y, " ".repeat(list_width), body_style);
        let preview_divider_x = x + 1 + list_width as u16;
        if grep_preview {
            buffer.set_string(preview_divider_x, row_y, "│", border_style);
            buffer.set_string(
                preview_divider_x + 1,
                row_y,
                " ".repeat(preview_width),
                body_style,
            );
        }
        let index = start + row;
        if index < count {
            let style = if index == prompt.sel {
                selected_style
            } else {
                body_style
            };
            let text_width = list_width.saturating_sub(2);
            let item = truncate_display_width(&prompt.matches[index], text_width);
            let marker = if index == prompt.sel { "> " } else { "  " };
            if let PKind::ProjGrepResults { entries, .. } = &prompt.kind {
                if let Some((_, LineMeta::Grep { path, line, .. }, _)) = entries
                    .iter()
                    .find(|(label, _, _)| label == &prompt.matches[index])
                {
                    let file_line = truncate_display_width(&format!("{path}:{line}"), text_width);
                    buffer.set_string(x + 1, row_y, format!("{marker}{file_line}"), style);
                } else {
                    buffer.set_string(x + 1, row_y, format!("{marker}{item}"), style);
                }
            } else {
                buffer.set_string(x + 1, row_y, format!("{marker}{item}"), style);
            }
        } else if count == 0 && row == 0 {
            buffer.set_string(x + 3, row_y, "No matching results", body_style);
        }

        if grep_preview {
            let preview_x = preview_divider_x + 1;
            if let Some((path, match_line, preview_lines)) = preview_entry {
                if row == 0 {
                    let path = truncate_display_width(path, preview_width);
                    buffer.set_string(preview_x, row_y, path, input_style);
                } else {
                    let preview_index = preview_start + row - 1;
                    if let Some((line_number, text)) = preview_lines.get(preview_index) {
                        let source_text =
                            truncate_display_width(text, preview_width.saturating_sub(6));
                        let preview_text = format!("{line_number:>5} {source_text}");
                        let syntax_styles = preview_highlighter.as_mut().and_then(|highlighter| {
                            highlighter.line_styles(&preview_texts, preview_index)
                        });
                        let mut styles = vec![fg(c(DIM)).bg(c(LINE)); 6];
                        styles.extend(source_text.chars().enumerate().map(|(index, _)| {
                            syntax_styles
                                .as_ref()
                                .and_then(|line_styles| line_styles.get(index))
                                .copied()
                                .map(|style| body_style.patch(style))
                                .unwrap_or(body_style)
                        }));
                        let overlays = if *line_number == match_line {
                            vec![(
                                0,
                                preview_text.chars().count(),
                                Style::default().bg(menu_selected_style().bg.unwrap_or(c(LINE))),
                            )]
                        } else {
                            Vec::new()
                        };
                        paint_line(
                            buffer,
                            preview_x,
                            row_y,
                            preview_width,
                            0,
                            4,
                            &preview_text,
                            Some(&styles),
                            &overlays,
                        );
                    }
                }
            }
        }
        buffer.set_string(x + panel_width - 1, row_y, "│", border_style);
    }
    buffer.set_string(x, y + panel_height - 1, bottom, border_style);
    input_cursor
}

fn render_commit_editor_popup(
    buffer: &mut ratatui::buffer::Buffer,
    area: Rect,
    commit: &CommitEditor,
) -> Option<(u16, u16)> {
    if area.width < 24 || area.height < 7 {
        return None;
    }

    let width = (area.width as usize * 85 / 100)
        .clamp(24, 110)
        .min(area.width as usize) as u16;
    let height = (area.height as usize * 3 / 4)
        .clamp(7, 20)
        .min(area.height as usize) as u16;
    let x = area.x + (area.width.saturating_sub(width)) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    let rect = Rect::new(x, y, width, height);
    Clear.render(rect, buffer);

    let border_style = Style::default().fg(border_color()).bg(c(LINE));
    let body_style = Style::default().fg(c(FG)).bg(c(LINE));
    let inner_width = width.saturating_sub(2) as usize;

    buffer.set_string(x, y, format!("┌{}┐", "─".repeat(inner_width)), border_style);
    let title = if commit.amend {
        " Amend commit "
    } else {
        " Commit message "
    };
    let title_x = x + 2;
    buffer.set_string(title_x, y, title, border_style.add_modifier(Modifier::BOLD));

    let text_lines: Vec<&str> = commit.text.split('\n').collect();
    let cursor_line = commit.text[..commit.cursor.min(commit.text.len())]
        .matches('\n')
        .count();
    let row_count = height.saturating_sub(3) as usize;
    let top = if cursor_line >= row_count {
        cursor_line - row_count + 1
    } else {
        0
    };

    for row in 0..row_count {
        let screen_y = y + 1 + row as u16;
        buffer.set_string(x, screen_y, "│", border_style);
        if let Some(line) = text_lines.get(top + row) {
            let shown: String = line.chars().take(inner_width).collect();
            buffer.set_string(x + 1, screen_y, shown, body_style);
        }
        buffer.set_string(x + width - 1, screen_y, "│", border_style);
    }

    let footer = " C-c C-c / M-RET commit   C-g cancel ";
    buffer.set_string(
        x,
        y + height - 2,
        format!("├{}┤", "─".repeat(inner_width)),
        border_style,
    );
    buffer.set_string(x + 1, y + height - 1, " ".repeat(inner_width), body_style);
    buffer.set_string(
        x + 1,
        y + height - 1,
        footer.chars().take(inner_width).collect::<String>(),
        body_style.add_modifier(Modifier::BOLD),
    );

    let cursor_line_text = text_lines.get(cursor_line).copied().unwrap_or("");
    let cursor_byte_in_line = commit.cursor.saturating_sub(
        commit.text[..commit.cursor]
            .rfind('\n')
            .map(|index| index + 1)
            .unwrap_or(0),
    );
    let cursor_col = cursor_line_text
        .get(..cursor_byte_in_line.min(cursor_line_text.len()))
        .map(|prefix| unicode_width::UnicodeWidthStr::width(prefix))
        .unwrap_or(0);
    let cursor_y = y + 1 + cursor_line.saturating_sub(top) as u16;
    let cursor_x = x + 1 + cursor_col.min(inner_width) as u16;
    (cursor_y < y + height - 1).then_some((cursor_x, cursor_y))
}

fn render_lsp_float(buffer: &mut ratatui::buffer::Buffer, area: Rect, lines: &[String]) {
    if area.width < 12 || area.height < 5 {
        return;
    }
    let max_width = area.width.saturating_sub(4).min(76) as usize;
    let content_width = lines
        .iter()
        .map(|line| unicode_width::UnicodeWidthStr::width(line.as_str()))
        .max()
        .unwrap_or(1)
        .min(max_width.saturating_sub(4))
        .max(1);
    let width = (content_width + 4).min(area.width as usize) as u16;
    let max_height = area.height.saturating_sub(2);
    let content_rows = lines
        .iter()
        .flat_map(|line| line.lines())
        .map(|line| {
            unicode_width::UnicodeWidthStr::width(line)
                .max(1)
                .div_ceil(content_width)
        })
        .sum::<usize>()
        .max(1);
    let height = (content_rows.min(max_height.saturating_sub(2) as usize) + 2) as u16;
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    Clear.render(rect, buffer);
    Paragraph::new(lines.join("\n"))
        .wrap(Wrap { trim: false })
        .style(Style::default().fg(c(FG)).bg(Color::DarkGray))
        .block(
            Block::default()
                .title(" LSP Diagnostics ")
                .borders(Borders::ALL)
                .border_style(fg(c(INFO))),
        )
        .render(rect, buffer);
}

pub fn render(frame: &mut Frame, editor: &mut Editor) {
    let area = frame.area();
    let (width, height) = (area.width as usize, area.height as usize);

    let any_graphic_visible = editor.windows.iter().any(|w| {
        w.buf_idx < editor.bufs.len()
            && editor.bufs[w.buf_idx].kind == BufKind::Image
            && editor.bufs[w.buf_idx].image_render_mode == crate::buffer::ImageRenderMode::Graphic
    });
    if !any_graphic_visible {
        crate::image_widget::clear_terminal_graphics();
    }

    editor.screen_w = area.width;
    editor.screen_h = area.height;

    if height < 3 || width < 12 {
        return;
    }

    let highlight_range: Option<(Pos, Pos)> = match &editor.mode {
        Mode::ISearch(search) => search.matched,
        Mode::QReplace(replace) => replace.cur,
        _ => None,
    };

    let tree_width = editor.project_tree_width();
    let window_x = if tree_width > 0 { tree_width + 1 } else { 0 };
    let window_area = Rect::new(
        window_x,
        0,
        (width as u16).saturating_sub(window_x),
        (height - 1) as u16,
    );
    let mut window_rects = Vec::new();
    let mut separators = Vec::new();

    editor
        .win_tree
        .compute_rects(window_area, &mut window_rects, &mut separators);

    let active_id = editor.active_win_id;

    for &(window_id, rect) in &window_rects {
        if window_id == active_id {
            editor.text_h = (rect.height as usize).saturating_sub(1);
            editor.text_w = rect.width as usize;
            editor.fix_scroll();

            if let Some(window) = editor
                .windows
                .iter_mut()
                .find(|window| window.id == window_id)
            {
                if window.buf_idx < editor.bufs.len() {
                    let buffer = &editor.bufs[window.buf_idx];
                    window.cursor = buffer.cursor;
                    window.top = buffer.top;
                    window.left = buffer.left;
                }
            }

            break;
        }
    }

    let frame_buffer = frame.buffer_mut();
    if let Some(style) = terminal_theme_style() {
        frame_buffer.set_style(area, style);
    }
    let mut cursor: Option<(u16, u16)> = None;

    if tree_width > 0 {
        render_project_tree(
            frame_buffer,
            editor,
            Rect::new(0, 0, tree_width, (height - 1) as u16),
        );
        for row in 0..height.saturating_sub(1) as u16 {
            frame_buffer.set_string(tree_width, row, "│", fg(border_color()));
        }
    }

    // Draw vertical separators.
    for &(separator_x, separator_y, separator_height) in &separators {
        for row in 0..separator_height {
            frame_buffer.set_string(separator_x, separator_y + row, "│", fg(c(DIM)));
        }
    }

    // Render each window.
    for &(window_id, rect) in &window_rects {
        if rect.height < 2 || rect.width < 4 {
            continue;
        }

        let is_active = window_id == active_id;

        let window = editor
            .windows
            .iter()
            .find(|window| window.id == window_id)
            .cloned();

        if let Some(window) = window {
            render_window(
                frame_buffer,
                editor,
                &window,
                rect,
                is_active,
                highlight_range,
                &mut cursor,
            );
        }
    }

    if tree_width > 0 && editor.project_tree_focused {
        if let Some(tree) = &editor.project_tree {
            let y = tree.cursor.saturating_sub(tree.top) + 1;
            if y < height.saturating_sub(1) {
                cursor = Some((1.min(tree_width.saturating_sub(1)), y as u16));
            }
        }
    }

    if let Some(lines) = &editor.lsp_float {
        render_lsp_float(frame_buffer, area, lines);
    }

    // ---- echo area
    let echo_y = (height - 1) as u16;
    if matches!(editor.mode, Mode::Normal)
        && editor.vim_mode == VimMode::Insert
        && !editor.project_tree_focused
        && !editor.completion.items.is_empty()
    {
        if let Some(position) = cursor {
            render_completion_popup(frame_buffer, area, echo_y, position, &editor.completion);
        }
    }

    // Limpa a linha inferior inteira (echo area / minibuffer) para não deixar resíduos na tela
    frame_buffer.set_string(0, echo_y, " ".repeat(width), Style::default());

    match &editor.mode {
        Mode::CommitEditor(commit) => {
            cursor = render_commit_editor_popup(frame_buffer, area, commit);
        }
        Mode::Prompt(prompt) => {
            let popup_prompt = prompt.choices.is_some() && !matches!(&prompt.kind, PKind::Command);
            let display_input = prompt.display_input();
            let head = format!("{}{}", prompt.label, display_input);
            let popup_cursor = if popup_prompt {
                render_prompt_results_popup(frame_buffer, area, echo_y, prompt)
            } else {
                None
            };
            if let Some(position) = popup_cursor {
                cursor = Some(position);
            } else {
                frame_buffer.set_string(
                    0,
                    echo_y,
                    head.chars().take(width).collect::<String>(),
                    Style::default(),
                );

                let label_width = unicode_width::UnicodeWidthStr::width(prompt.label.as_str());
                let input_width: usize = display_input
                    .chars()
                    .take(prompt.cur)
                    .map(|c| c.width().unwrap_or(1))
                    .sum();
                cursor = Some(((label_width + input_width).min(width - 1) as u16, echo_y));
            }

            let mut x = unicode_width::UnicodeWidthStr::width(head.as_str()) + 2;

            let items: &Vec<String> = if !prompt.hint.is_empty() {
                &prompt.hint
            } else {
                &prompt.matches
            };

            if x < width && !popup_prompt {
                for (index, item) in items.iter().enumerate() {
                    let item_width = unicode_width::UnicodeWidthStr::width(item.as_str());

                    if x + item_width + 3 > width {
                        frame_buffer.set_string(x as u16, echo_y, "…", fg(c(DIM)));
                        break;
                    }

                    let style = if prompt.hint.is_empty() && index == prompt.sel {
                        menu_selected_style()
                    } else {
                        fg(c(DIM))
                    };

                    frame_buffer.set_string(x as u16, echo_y, item, style);
                    x += item_width + 3;
                }
            }
        }
        Mode::ISearch(search) => {
            let label = format!(
                "{}I-search{}: {}",
                if search.failing { "Failing " } else { "" },
                if search.forward { "" } else { " backward" },
                search.query
            );

            let style = if search.failing {
                fg(c(ERROR))
            } else {
                Style::default()
            };

            frame_buffer.set_string(
                0,
                echo_y,
                label.chars().take(width).collect::<String>(),
                style,
            );
        }
        Mode::QReplace(replace) => {
            let text = format!(
                "Query replacing {} with {}: (y/n/!/./q) ",
                replace.from, replace.to
            );

            frame_buffer.set_string(
                0,
                echo_y,
                text.chars().take(width).collect::<String>(),
                bold(),
            );
        }
        Mode::YesNo(yes_no) => {
            frame_buffer.set_string(
                0,
                echo_y,
                yes_no.q.chars().take(width).collect::<String>(),
                bold(),
            );
        }
        Mode::Normal => {
            let message = if editor.msg.is_empty() && !editor.pending.is_empty() {
                format!("{} -", editor.pending.join(" "))
            } else {
                editor.msg.clone()
            };

            frame_buffer.set_string(
                0,
                echo_y,
                message.chars().take(width).collect::<String>(),
                Style::default(),
            );
        }
    }

    if let Some((x, y)) = cursor {
        frame.set_cursor_position(Position::new(x, y));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_line_numbers_show_distance_from_cursor_line() {
        let mut editor = Editor::new();
        editor.buf_mut().kind = BufKind::File;
        editor.buf_mut().set_text("first\ncurrent\nlast");
        editor.buf_mut().cursor = Pos::new(1, 0);
        editor.line_numbers = false;
        editor.relative_line_numbers = true;

        let rect = Rect::new(0, 0, 20, 5);
        let mut frame = ratatui::buffer::Buffer::empty(rect);
        let mut cursor_position = None;
        render_window(
            &mut frame,
            &mut editor,
            &Window::new(0, 0),
            rect,
            true,
            None,
            &mut cursor_position,
        );

        assert_eq!(frame[(0, 0)].symbol(), "1");
        assert_eq!(frame[(1, 0)].symbol(), " ");
        assert_eq!(frame[(2, 0)].symbol(), "f");
        assert_eq!(frame[(0, 1)].symbol(), "2");
        assert_eq!(frame[(2, 1)].symbol(), "c");
        assert_eq!(frame[(0, 2)].symbol(), "1");
        assert_eq!(frame[(2, 2)].symbol(), "l");
    }

    #[test]
    fn dired_and_git_buffers_hide_line_numbers() {
        for kind in [
            BufKind::Dired,
            BufKind::GitStatus,
            BufKind::GitLog,
            BufKind::GitDiff,
            BufKind::GitBlame,
        ] {
            let mut editor = Editor::new();
            editor.buf_mut().kind = kind;
            editor.buf_mut().set_text("alpha\nbeta");
            editor.line_numbers = true;
            editor.relative_line_numbers = true;
            assert_eq!(editor.gutter(), (0, 0));

            let rect = Rect::new(0, 0, 20, 5);
            let mut frame = ratatui::buffer::Buffer::empty(rect);
            let mut cursor_position = None;
            render_window(
                &mut frame,
                &mut editor,
                &Window::new(0, 0),
                rect,
                true,
                None,
                &mut cursor_position,
            );

            assert_eq!(frame[(0, 0)].symbol(), "a");
            assert_eq!(frame[(0, 1)].symbol(), "b");
        }
    }

    #[test]
    fn lsp_diagnostics_render_severity_markers_in_the_gutter() {
        let mut editor = Editor::new();
        let path = Path::new("/tmp/ow-diagnostics.rs").to_path_buf();
        editor.buf_mut().kind = BufKind::File;
        editor.buf_mut().path = Some(path.clone());
        editor
            .buf_mut()
            .set_text("error line\nwarning line\ninfo line\nhint line");
        editor.lsp_enabled = true;
        editor.lsp_diagnostics.insert(
            path,
            vec![
                serde_json::json!({
                    "range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}},
                    "severity":1
                }),
                serde_json::json!({
                    "range":{"start":{"line":1,"character":0},"end":{"line":1,"character":1}},
                    "severity":2
                }),
                serde_json::json!({
                    "range":{"start":{"line":2,"character":0},"end":{"line":2,"character":1}},
                    "severity":3
                }),
                serde_json::json!({
                    "range":{"start":{"line":3,"character":0},"end":{"line":3,"character":1}},
                    "severity":4
                }),
            ],
        );

        let rect = Rect::new(0, 0, 40, 6);
        let mut frame = ratatui::buffer::Buffer::empty(rect);
        let mut cursor_position = None;
        render_window(
            &mut frame,
            &mut editor,
            &Window::new(0, 0),
            rect,
            true,
            None,
            &mut cursor_position,
        );

        assert_eq!(frame[(0, 0)].symbol(), "E");
        assert_eq!(frame[(0, 0)].style().fg, Some(Color::Red));
        assert_eq!(frame[(0, 1)].symbol(), "W");
        assert_eq!(frame[(0, 1)].style().fg, Some(Color::Yellow));
        assert_eq!(frame[(0, 2)].symbol(), "I");
        assert_eq!(frame[(0, 3)].symbol(), "H");
        assert_eq!(frame[(1, 0)].symbol(), "e");
    }

    #[test]
    fn multiline_ai_suggestion_is_previewed_before_following_buffer_lines() {
        let mut editor = Editor::new();
        editor.buf_mut().kind = BufKind::File;
        editor.buf_mut().set_text("let x =\nold line");
        editor.buf_mut().cursor = Pos::new(0, 7);
        editor.vim_mode = VimMode::Insert;
        editor.line_numbers = false;
        editor.wrap = false;
        editor.ai_suggestion = Some(" 1;\nreturn x;\nnext();".into());
        editor.ai_suggestion_context =
            Some((editor.cur, editor.buf().cursor, editor.buf().version));

        let rect = Rect::new(0, 0, 20, 6);
        let mut frame = ratatui::buffer::Buffer::empty(rect);
        let mut cursor_position = None;
        render_window(
            &mut frame,
            &mut editor,
            &Window::new(0, 0),
            rect,
            true,
            None,
            &mut cursor_position,
        );

        assert_eq!(frame[(0, 1)].symbol(), "r");
        assert_eq!(frame[(0, 2)].symbol(), "n");
        assert_eq!(frame[(0, 3)].symbol(), "o");
    }

    #[test]
    fn wrapped_render_places_cursor_on_continuation_row() {
        let mut editor = Editor::new();
        editor.buf_mut().set_text("abcdefghij");
        editor.buf_mut().cursor = Pos::new(0, 8);
        editor.wrap = true;
        editor.text_w = 6;
        editor.text_h = 2;
        editor.fix_scroll();

        let rect = Rect::new(0, 0, 6, 3);
        let mut frame = ratatui::buffer::Buffer::empty(rect);
        let mut cursor_position = None;
        render_window(
            &mut frame,
            &mut editor,
            &Window::new(0, 0),
            rect,
            true,
            None,
            &mut cursor_position,
        );

        assert_eq!(cursor_position, Some((2, 1)));
    }

    #[test]
    fn persistent_search_match_is_highlighted() {
        let mut editor = Editor::new();
        editor.buf_mut().set_text("one target");
        editor.search_highlight = Some((0, Pos::new(0, 4), Pos::new(0, 10)));

        let rect = Rect::new(0, 0, 12, 2);
        let mut frame = ratatui::buffer::Buffer::empty(rect);
        let mut cursor_position = None;
        render_window(
            &mut frame,
            &mut editor,
            &Window::new(0, 0),
            rect,
            true,
            None,
            &mut cursor_position,
        );

        assert_eq!(frame[(4, 0)].style().bg, Some(search_bg()));
        assert_ne!(frame[(3, 0)].style().bg, Some(search_bg()));
    }

    #[test]
    fn project_tree_does_not_highlight_the_selected_row() {
        let mut editor = Editor::new();
        editor.project_tree = Some(crate::editor::ProjectTree {
            root: ".".into(),
            entries: vec![crate::editor::ProjectTreeEntry {
                path: "file.rs".into(),
                name: "file.rs".into(),
                depth: 0,
                is_dir: false,
                expanded: false,
            }],
            cursor: 0,
            top: 0,
            pending: String::new(),
        });
        editor.project_tree_focused = true;

        let rect = Rect::new(0, 0, 20, 3);
        let mut frame = ratatui::buffer::Buffer::empty(rect);
        render_project_tree(&mut frame, &editor, rect);

        assert_ne!(frame[(0, 1)].style().bg, Some(c(SEL)));
    }

    #[test]
    fn completion_popup_is_anchored_below_cursor_and_shows_at_most_five_items() {
        let mut editor = Editor::new();
        editor.completion.items = (0..7).map(|index| format!("item{index}")).collect();
        let area = Rect::new(0, 0, 20, 12);
        let mut frame = ratatui::buffer::Buffer::empty(area);

        render_completion_popup(&mut frame, area, 11, (2, 2), &editor.completion);

        assert_eq!(frame[(3, 3)].symbol(), "┌");
        assert_eq!(frame[(6, 8)].symbol(), "i");
        assert_eq!(frame[(3, 9)].symbol(), "└");
    }

    #[test]
    fn project_file_prompt_renders_results_in_popup() {
        let prompt = Prompt::new(
            "Find file: ",
            PKind::ProjFile,
            Some(vec!["src/main.rs".into(), "src/lib.rs".into()]),
        )
        .with_input("main");
        let area = Rect::new(0, 0, 40, 12);
        let mut frame = ratatui::buffer::Buffer::empty(area);

        let _ = render_prompt_results_popup(&mut frame, area, 11, &prompt);

        assert_eq!(frame[(6, 2)].symbol(), "┌");
        assert_eq!(frame[(6, 7)].symbol(), "└");
        assert!(frame.content().iter().any(|cell| cell.symbol() == "┌"));
        let rendered = frame
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(rendered.contains("Find file: main"));
        assert!(rendered.contains("src/main.rs"));

        let many_results = Prompt::new(
            "Find file: ",
            PKind::ProjFile,
            Some((0..40).map(|index| format!("src/file{index}.rs")).collect()),
        );
        let mut many_frame = ratatui::buffer::Buffer::empty(area);
        let _ = render_prompt_results_popup(&mut many_frame, area, 11, &many_results);
        assert_eq!(many_frame[(6, 2)].symbol(), "┌");
        assert_eq!(many_frame[(6, 7)].symbol(), "└");
    }

    #[test]
    fn grep_results_popup_shows_file_list_and_selected_preview() {
        let label = "src/main.rs:12: one needle here".to_string();
        let meta = LineMeta::Grep {
            path: "src/main.rs".into(),
            line: 12,
            match_start: 4,
            match_end: 10,
        };
        let prompt = Prompt::new(
            "Grep results: ",
            PKind::ProjGrepResults {
                root: ".".into(),
                entries: vec![(
                    label.clone(),
                    meta,
                    (4..=28)
                        .map(|line| {
                            let text = if line == 12 {
                                "fn main() {}"
                            } else if line < 16 {
                                "before"
                            } else {
                                "after"
                            };
                            (line, text.to_string())
                        })
                        .collect(),
                )],
            },
            Some(vec![label]),
        );
        let area = Rect::new(0, 0, 80, 24);
        let mut frame = ratatui::buffer::Buffer::empty(area);

        let _ = render_prompt_results_popup(&mut frame, area, 23, &prompt);

        assert_eq!(frame[(8, 3)].symbol(), "┌");
        assert_eq!(frame[(8, 18)].symbol(), "└");
        assert_eq!(frame[(11, 6)].symbol(), "s");
        assert_eq!(frame[(34, 6)].symbol(), "s");
        assert_eq!(frame[(34, 12)].style().bg, menu_selected_style().bg);
        assert_ne!(frame[(40, 12)].style().fg, frame[(34, 12)].style().fg);
    }

    #[test]
    fn grep_match_is_highlighted_in_results_list() {
        let line = "src/a.rs:12: one needle here";
        let meta = LineMeta::Grep {
            path: "src/a.rs".into(),
            line: 12,
            match_start: 4,
            match_end: 10,
        };
        let styles = special_styles(BufKind::Grep, line, Some(&meta)).unwrap();
        let snippet_start = "src/a.rs:12: ".chars().count();

        assert_eq!(styles[snippet_start + 4].bg, Some(search_bg()));
        assert_ne!(styles[snippet_start + 3].bg, Some(search_bg()));
    }

    #[test]
    fn sql_result_tables_highlight_headers_and_value_types() {
        let header = "| id | name |";
        let mut header_styles = vec![Style::default(); header.chars().count()];
        apply_sql_result_styles(header, 4, Some(4), &mut header_styles);
        assert_eq!(header_styles[2].fg, Some(c(TYPE)));
        assert!(header_styles[2].add_modifier.contains(Modifier::BOLD));

        let row = "| 42 | true |";
        let mut row_styles = vec![Style::default(); row.chars().count()];
        apply_sql_result_styles(row, 5, Some(4), &mut row_styles);
        assert_eq!(row_styles[2].fg, Some(c(CONST)));
        assert_eq!(row_styles[7].fg, Some(c(INFO)));
    }

    #[test]
    fn grep_results_use_the_matched_file_syntax() {
        let line = "src/main.rs:1: fn main() {}";
        let meta = LineMeta::Grep {
            path: "src/main.rs".into(),
            line: 1,
            match_start: 3,
            match_end: 7,
        };
        let mut styles = special_styles(BufKind::Grep, line, Some(&meta)).unwrap();
        apply_grep_syntax(line, Some(&meta), &mut styles, &mut HashMap::new());
        let snippet_start = "src/main.rs:1: ".chars().count();

        assert_ne!(styles[snippet_start].fg, Some(c(INFO)));
        assert_eq!(styles[snippet_start + 3].bg, Some(search_bg()));
    }

    #[test]
    fn lsp_hover_code_blocks_use_their_language_syntax() {
        let line = "const message: string = \"hello\";";
        let mut buffer = crate::buffer::Buffer::new("*LSP Hover*");
        buffer.kind = BufKind::Help;
        buffer.set_special(
            &format!("```typescript\n{line}\n```"),
            vec![
                LineMeta::None,
                LineMeta::LspCode {
                    language: "typescript".into(),
                    start: 1,
                },
                LineMeta::None,
            ],
        );
        buffer.hl = Highlighter::by_name("Markdown").unwrap();

        let mut styles = vec![Style::default(); line.chars().count()];
        apply_hover_code_syntax(&buffer, 1, &mut styles, &mut HashMap::new());

        assert!(styles.iter().any(|style| style.fg.is_some()));
    }

    #[test]
    fn git_diff_emphasizes_change_markers_and_hunk_headers() {
        let mut editor = Editor::new();
        editor.buf_mut().kind = BufKind::GitDiff;
        editor
            .buf_mut()
            .set_text("+++ b/file\n@@ -1 +1 @@\n+added\n-removed\n context");
        let area = Rect::new(0, 0, 40, 6);
        let mut frame = ratatui::buffer::Buffer::empty(area);
        let mut cursor_position = None;

        render_window(
            &mut frame,
            &mut editor,
            &Window::new(0, 0),
            area,
            true,
            None,
            &mut cursor_position,
        );

        assert!(frame[(0, 1)].style().add_modifier.contains(Modifier::BOLD));
        assert!(frame[(0, 2)].style().add_modifier.contains(Modifier::BOLD));
        assert!(!frame[(1, 2)].style().add_modifier.contains(Modifier::BOLD));
        assert!(frame[(0, 3)].style().add_modifier.contains(Modifier::BOLD));
        if let Some(color) = git_diff_hunk_color() {
            assert_eq!(frame[(0, 1)].style().fg, Some(color));
        }
        if let Some(color) = git_diff_added_color() {
            assert_eq!(frame[(1, 2)].style().fg, Some(color));
        }
        if let Some(color) = git_diff_removed_color() {
            assert_eq!(frame[(1, 3)].style().fg, Some(color));
        }
        if is_basic_theme() {
            assert_eq!(git_diff_added_color(), Some(git_staged_color()));
            assert_ne!(git_staged_color(), Color::Green);
            assert_eq!(git_diff_removed_color(), Some(Color::Red));
            assert_eq!(git_diff_hunk_color(), Some(Color::DarkGray));
        }
    }

    #[test]
    fn git_status_emphasizes_staged_and_worktree_states() {
        let staged_meta = LineMeta::File {
            path: "src/main.rs".into(),
            staged: true,
        };
        let staged =
            special_styles(BufKind::GitStatus, "  A  src/main.rs", Some(&staged_meta)).unwrap();
        assert_eq!(staged[2].fg, Some(git_staged_color()));
        assert!(staged[2].add_modifier.contains(Modifier::BOLD));

        let unstaged_meta = LineMeta::File {
            path: "src/main.rs".into(),
            staged: false,
        };
        let unstaged =
            special_styles(BufKind::GitStatus, "  M  src/main.rs", Some(&unstaged_meta)).unwrap();
        assert_eq!(unstaged[2].fg, Some(git_unstaged_color()));
        assert!(unstaged[2].add_modifier.contains(Modifier::BOLD));

        let untracked =
            special_styles(BufKind::GitStatus, "  ?  new-file.rs", Some(&unstaged_meta)).unwrap();
        assert_eq!(untracked[2].fg, Some(git_untracked_color()));
        assert!(untracked[2].add_modifier.contains(Modifier::BOLD));

        if is_basic_theme() {
            assert_eq!(staged[5].fg, Some(Color::Black));
            assert_eq!(unstaged[5].fg, Some(Color::Black));
            assert_ne!(git_staged_color(), Color::Green);
            assert_eq!(git_unstaged_color(), Color::Red);
            assert_eq!(git_untracked_color(), Color::Red);
        }
    }

    #[test]
    fn git_diff_emphasizes_changed_file_names() {
        let mut editor = Editor::new();
        editor.buf_mut().kind = BufKind::GitDiff;
        editor
            .buf_mut()
            .set_text("diff --git a/src/file.rs b/src/file.rs\n");
        let area = Rect::new(0, 0, 50, 4);
        let mut frame = ratatui::buffer::Buffer::empty(area);
        let mut cursor_position = None;

        render_window(
            &mut frame,
            &mut editor,
            &Window::new(0, 0),
            area,
            true,
            None,
            &mut cursor_position,
        );

        for column in [11, 25] {
            let style = frame[(column, 0)].style();
            assert_eq!(style.fg, Some(git_diff_hunk_color().unwrap_or(c(TYPE))));
            assert!(style.add_modifier.contains(Modifier::BOLD));
        }
    }

    #[test]
    fn git_log_colors_commit_fields_and_stash_entries() {
        let line = "1234567  2026-11-29  2 days     Author          Fix rendering";
        let commit_styles = special_styles(
            BufKind::GitLog,
            line,
            Some(&LineMeta::Commit("1234567890".into())),
        )
        .unwrap();
        assert_eq!(commit_styles[0].fg, Some(git_commit_id_color()));
        assert_eq!(commit_styles[9].fg, Some(c(DIM)));
        assert_eq!(commit_styles[32].fg, Some(c(INFO)));

        let stash = "stash@{0}  1234567890123456789012345678901234567890  WIP";
        let stash_styles = special_styles(BufKind::GitLog, stash, None).unwrap();
        assert_eq!(stash_styles[0].fg, Some(git_commit_id_color()));
        assert_eq!(stash_styles[11].fg, Some(c(DIM)));
        if is_basic_theme() {
            assert_eq!(git_commit_id_color(), Color::Red);
            assert_eq!(git_unstaged_color(), Color::Red);
            assert_eq!(git_untracked_color(), Color::Red);
            let summary_start = line.find("Fix rendering").unwrap();
            assert!(
                commit_styles[summary_start]
                    .add_modifier
                    .contains(Modifier::BOLD)
            );
        }
    }

    #[test]
    fn run_output_colors_command_errors_and_exit_status() {
        let command = "$ cargo test";
        let command_styles = special_styles(BufKind::Run, command, None).unwrap();
        assert_eq!(command_styles[2].fg, Some(c(TYPE)));

        let error = "error: build failed";
        let error_styles = special_styles(BufKind::Run, error, None).unwrap();
        assert_eq!(error_styles[0].fg, Some(c(ERROR)));

        let warning = "warning: unused variable";
        let warning_styles = special_styles(BufKind::Run, warning, None).unwrap();
        assert_eq!(warning_styles[0].fg, Some(c(WARN)));

        let success = "Process exited with code 0";
        let success_styles = special_styles(BufKind::Run, success, None).unwrap();
        assert_eq!(success_styles[0].fg, Some(c(INFO)));

        let failure = "Process exited with code 1";
        let failure_styles = special_styles(BufKind::Run, failure, None).unwrap();
        assert_eq!(failure_styles[0].fg, Some(c(ERROR)));
    }
}
