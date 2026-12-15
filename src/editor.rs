//! Editor state, key dispatch, prompts and the Emacs-style command set.
use crate::buffer::*;
use crate::git;
use crate::keys::{self, Key};
use crate::syntax::Highlighter;
use crate::terminal::EmbeddedTerminal;
use ratatui::crossterm::event::KeyEvent;
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthChar;

// ------------------------------------------------------------------ modes
#[derive(Clone, Debug)]
pub enum PKind {
    FindFile,
    QuickFiles,
    SetTheme,
    AiProvider,
    AiModel,
    AiApiKey,
    SqlDatabase,
    HttpToken,
    WriteFile,
    Switch,
    Kill,
    Command,
    Commit {
        amend: bool,
    },
    Checkout,
    Run,
    ProjFile,
    ProjGrep,
    ProjGrepResults {
        root: PathBuf,
        entries: Vec<(String, LineMeta, Vec<(usize, String)>)>,
    },
    SelectDirectory,
    QrFrom,
    QrTo(String),
    SearchHistory,
    TabWidth,
    SetLang,
    DiredCreate(PathBuf),
    DiredRename {
        dir: PathBuf,
        source: PathBuf,
    },
    WorkspaceDirectory,
    LspServer,
    LspServerAction {
        server_id: String,
    },
    LspRename {
        path: PathBuf,
        line: usize,
        character: usize,
    },
    LspCodeAction {
        actions: Vec<serde_json::Value>,
    },
    LspWorkspaceSymbols,
}

enum RunEvent {
    Output(String),
    Finished(Result<ExitStatus, String>, bool),
}

struct PendingAiCompletion {
    generation: u64,
    buffer_index: usize,
    cursor: Pos,
    version: u64,
    receiver: Receiver<Result<String, String>>,
}

struct PendingSqlQuery {
    query_buffer_name: String,
    server_id: String,
    query: String,
    vim_mode: VimMode,
    cancel: mpsc::Sender<()>,
    receiver: Receiver<Result<String, String>>,
}

struct PendingHttpRequest {
    request_buffer_name: String,
    vim_mode: VimMode,
    cancel: Arc<AtomicBool>,
    receiver: Receiver<Result<String, String>>,
}

struct HttpRequestSpec {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: String,
}

struct PendingSqlSchema {
    server_id: String,
    receiver: Receiver<Result<Vec<String>, String>>,
}

struct PendingLspInstall {
    server_id: String,
    receiver: Receiver<Result<String, String>>,
}

#[derive(Clone, Copy)]
enum LspRequestKind {
    Definition,
    Hover,
    Signature,
    Completion,
    Rename,
    References,
    CodeActions,
    ExecuteCommand,
    WorkspaceSymbols,
}

const ASYNC_FILE_LOAD_THRESHOLD: u64 = 8 * 1024 * 1024;

struct PendingLoad {
    buffer_index: usize,
    path: PathBuf,
    receiver: Receiver<Result<Buffer, String>>,
}

pub(crate) enum DirectorySearchEvent {
    Batch(Vec<String>),
    Finished(Result<(), String>),
}

pub(crate) struct PendingDirectorySearch {
    receiver: Receiver<DirectorySearchEvent>,
}

struct MergeResolution {
    saved_tree: WindowTree,
    saved_windows: Vec<Window>,
    saved_active_win_id: usize,
    saved_cur: usize,
    original_buffer_idx: usize,
    replace_start: Pos,
    replace_end: Pos,
    append_newline: bool,
    ours: String,
    theirs: String,
    result_buffer_idx: usize,
    ours_buffer_idx: usize,
    theirs_buffer_idx: usize,
    result_window_id: usize,
}

#[derive(Clone, Copy)]
enum GitOperation {
    Pull,
    Push,
}

pub struct Prompt {
    pub label: String,
    pub input: String,
    pub cur: usize,
    pub kind: PKind,
    pub choices: Option<Vec<String>>,
    lower: Vec<String>,
    pub matches: Vec<String>,
    pub sel: usize,
    pub hint: Vec<String>,
}

impl Prompt {
    pub fn new(label: &str, kind: PKind, choices: Option<Vec<String>>) -> Self {
        let lower = choices
            .as_ref()
            .map(|c| c.iter().map(|s| s.to_lowercase()).collect())
            .unwrap_or_default();
        let mut p = Prompt {
            label: label.to_string(),
            input: String::new(),
            cur: 0,
            kind,
            choices,
            lower,
            matches: Vec::new(),
            sel: 0,
            hint: Vec::new(),
        };
        p.update();
        p
    }

    pub fn with_input(mut self, s: &str) -> Self {
        self.input = s.to_string();
        self.cur = s.chars().count();
        self.update();
        self
    }

    pub fn display_input(&self) -> String {
        if matches!(self.kind, PKind::AiApiKey | PKind::HttpToken) {
            "*".repeat(self.input.chars().count())
        } else {
            self.input.clone()
        }
    }

    pub fn update(&mut self) {
        self.sel = 0;
        self.hint.clear();
        let Some(ch) = &self.choices else { return };
        let limit = if matches!(&self.kind, PKind::ProjGrepResults { .. }) {
            3000
        } else {
            200
        };
        let q = self.input.to_lowercase();
        if q.trim().is_empty() {
            self.matches = ch.iter().take(limit).cloned().collect();
            return;
        }
        let tokens: Vec<&str> = q.split_whitespace().collect();
        let mut scored: Vec<(i32, usize)> = Vec::new();
        for (i, l) in self.lower.iter().enumerate() {
            // every whitespace-separated token must fuzzy-match ("git log" finds "git-log")
            let mut total = 0;
            let mut ok = true;
            for t in &tokens {
                match fuzzy_score(l, t) {
                    Some(s) => total += s,
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                scored.push((total, i));
            }
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(ch[a.1].len().cmp(&ch[b.1].len())));
        self.matches = scored
            .into_iter()
            .take(limit)
            .map(|(_, i)| ch[i].clone())
            .collect();
    }

    fn byte(&self) -> usize {
        byte_of(&self.input, self.cur)
    }
}

pub fn fuzzy_score(item: &str, q: &str) -> Option<i32> {
    let mut qi = q.chars().peekable();
    let base = item.rfind('/').map(|i| i + 1).unwrap_or(0);
    let (mut score, mut consec, mut prev) = (0i32, false, ' ');
    for (i, c) in item.char_indices() {
        match qi.peek() {
            Some(&qc) if qc == c => {
                score += 1;
                if consec {
                    score += 5;
                }
                if i == 0 || "/_-. ".contains(prev) {
                    score += 8;
                }
                if i >= base {
                    score += 2;
                }
                qi.next();
                consec = true;
            }
            _ => consec = false,
        }
        prev = c;
    }
    if qi.peek().is_some() {
        return None;
    }
    if item.contains(q) {
        score += 20;
    }
    Some(score - (item.len() as i32) / 4)
}

pub struct ISearch {
    pub query: String,
    pub forward: bool,
    pub origin: Pos,
    pub matched: Option<(Pos, Pos)>,
    pub failing: bool,
}

pub struct QReplace {
    pub from: String,
    pub to: String,
    pub count: usize,
    pub cur: Option<(Pos, Pos)>,
}

pub enum YAct {
    Quit,
    KillBuf(usize),
    Restore(String),
}

pub struct YesNo {
    pub q: String,
    pub act: YAct,
}

pub struct CommitEditor {
    pub text: String,
    pub cursor: usize,
    pub amend: bool,
    pub submit_pending: bool,
}

pub enum Mode {
    Normal,
    Prompt(Prompt),
    ISearch(ISearch),
    QReplace(QReplace),
    YesNo(YesNo),
    CommitEditor(CommitEditor),
}

// ----------------------------------------------------------------- windows
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SplitDir {
    Horizontal,
    Vertical,
}

#[derive(Clone, Debug)]
pub struct Window {
    pub id: usize,
    pub buf_idx: usize,
    pub cursor: Pos,
    pub top: usize,
    pub left: usize,
    pub workspace_root: Option<PathBuf>,
    pub search_root: Option<PathBuf>,
}

impl Window {
    pub fn new(id: usize, buf_idx: usize) -> Self {
        Window {
            id,
            buf_idx,
            cursor: Pos::default(),
            top: 0,
            left: 0,
            workspace_root: None,
            search_root: None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum WindowTree {
    Leaf(usize),
    Split {
        dir: SplitDir,
        ratio: f32,
        first: Box<WindowTree>,
        second: Box<WindowTree>,
    },
}

#[derive(Clone, Debug)]
pub struct MouseResize {
    path: Vec<bool>,
    dir: SplitDir,
    area: ratatui::layout::Rect,
}

#[derive(Clone, Debug)]
pub struct ProjectTreeEntry {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
}

#[derive(Clone, Debug)]
pub struct ProjectTree {
    pub root: PathBuf,
    pub entries: Vec<ProjectTreeEntry>,
    pub cursor: usize,
    pub top: usize,
    pub pending: String,
}

impl WindowTree {
    pub fn leaves(&self) -> Vec<usize> {
        let mut out = Vec::new();
        self.collect_leaves(&mut out);
        out
    }

    fn collect_leaves(&self, out: &mut Vec<usize>) {
        match self {
            WindowTree::Leaf(id) => out.push(*id),
            WindowTree::Split { first, second, .. } => {
                first.collect_leaves(out);
                second.collect_leaves(out);
            }
        }
    }

    pub fn split(&mut self, target_id: usize, new_id: usize, dir: SplitDir) -> bool {
        match self {
            WindowTree::Leaf(id) if *id == target_id => {
                *self = WindowTree::Split {
                    dir,
                    ratio: 0.5,
                    first: Box::new(WindowTree::Leaf(target_id)),
                    second: Box::new(WindowTree::Leaf(new_id)),
                };
                true
            }
            WindowTree::Leaf(_) => false,
            WindowTree::Split { first, second, .. } => {
                first.split(target_id, new_id, dir) || second.split(target_id, new_id, dir)
            }
        }
    }

    pub fn remove_leaf(&mut self, target_id: usize) -> bool {
        match self {
            WindowTree::Leaf(_) => false,
            WindowTree::Split { first, second, .. } => {
                if let WindowTree::Leaf(id) = **first {
                    if id == target_id {
                        *self = *second.clone();
                        return true;
                    }
                }
                if let WindowTree::Leaf(id) = **second {
                    if id == target_id {
                        *self = *first.clone();
                        return true;
                    }
                }
                first.remove_leaf(target_id) || second.remove_leaf(target_id)
            }
        }
    }

    pub fn balance(&mut self) {
        if let WindowTree::Split {
            ratio,
            first,
            second,
            ..
        } = self
        {
            *ratio = 0.5;
            first.balance();
            second.balance();
        }
    }

    pub fn contains(&self, target_id: usize) -> bool {
        match self {
            WindowTree::Leaf(id) => *id == target_id,
            WindowTree::Split { first, second, .. } => {
                first.contains(target_id) || second.contains(target_id)
            }
        }
    }

    fn find_leaf_path(&self, target_id: usize, path: &mut Vec<bool>) -> bool {
        match self {
            WindowTree::Leaf(id) => *id == target_id,
            WindowTree::Split { first, second, .. } => {
                path.push(false);
                if first.find_leaf_path(target_id, path) {
                    return true;
                }
                path.pop();
                path.push(true);
                if second.find_leaf_path(target_id, path) {
                    return true;
                }
                path.pop();
                false
            }
        }
    }

    fn set_leaf_at_path(&mut self, path: &[bool], id: usize) -> bool {
        match self {
            WindowTree::Leaf(current) if path.is_empty() => {
                *current = id;
                true
            }
            WindowTree::Split { first, second, .. } => match path.split_first() {
                Some((true, rest)) => second.set_leaf_at_path(rest, id),
                Some((false, rest)) => first.set_leaf_at_path(rest, id),
                None => false,
            },
            WindowTree::Leaf(_) => false,
        }
    }

    pub fn swap_leaf_positions(&mut self, first_id: usize, second_id: usize) -> bool {
        if first_id == second_id {
            return false;
        }
        let mut first_path = Vec::new();
        let mut second_path = Vec::new();
        if !self.find_leaf_path(first_id, &mut first_path)
            || !self.find_leaf_path(second_id, &mut second_path)
        {
            return false;
        }
        self.set_leaf_at_path(&first_path, second_id)
            && self.set_leaf_at_path(&second_path, first_id)
    }

    pub fn resize_split(&mut self, target_id: usize, dir: SplitDir, delta: f32) -> bool {
        match self {
            WindowTree::Leaf(_) => false,
            WindowTree::Split {
                dir: s_dir,
                ratio,
                first,
                second,
            } => {
                if *s_dir == dir && (first.contains(target_id) || second.contains(target_id)) {
                    if first.contains(target_id) {
                        *ratio = (*ratio + delta).clamp(0.1, 0.9);
                    } else {
                        *ratio = (*ratio - delta).clamp(0.1, 0.9);
                    }
                    return true;
                }
                first.resize_split(target_id, dir, delta)
                    || second.resize_split(target_id, dir, delta)
            }
        }
    }

    fn split_at(
        &self,
        area: ratatui::layout::Rect,
        column: u16,
        row: u16,
        path: &mut Vec<bool>,
    ) -> Option<(Vec<bool>, SplitDir, ratatui::layout::Rect)> {
        use ratatui::layout::Rect;
        let WindowTree::Split {
            dir,
            ratio,
            first,
            second,
        } = self
        else {
            return None;
        };

        let (first_area, second_area, boundary) = match dir {
            SplitDir::Horizontal if area.height > 3 => {
                let mut h1 = (area.height as f32 * ratio).round() as u16;
                h1 = h1.clamp(2, area.height.saturating_sub(2));
                let boundary = area.y + h1;
                (
                    Rect::new(area.x, area.y, area.width, h1),
                    Rect::new(area.x, boundary, area.width, area.height - h1),
                    boundary,
                )
            }
            SplitDir::Vertical if area.width > 10 => {
                let rem_w = area.width.saturating_sub(1);
                let mut w1 = (rem_w as f32 * ratio).round() as u16;
                w1 = w1.clamp(4, rem_w.saturating_sub(4));
                let boundary = area.x + w1;
                (
                    Rect::new(area.x, area.y, w1, area.height),
                    Rect::new(boundary + 1, area.y, rem_w - w1, area.height),
                    boundary,
                )
            }
            _ => return None,
        };

        let on_boundary = match dir {
            SplitDir::Horizontal => {
                row.abs_diff(boundary) <= 1 && column >= area.x && column < area.x + area.width
            }
            SplitDir::Vertical => column == boundary && row >= area.y && row < area.y + area.height,
        };
        if on_boundary {
            return Some((path.clone(), *dir, area));
        }

        path.push(false);
        if let Some(found) = first.split_at(first_area, column, row, path) {
            return Some(found);
        }
        path.pop();
        path.push(true);
        if let Some(found) = second.split_at(second_area, column, row, path) {
            return Some(found);
        }
        path.pop();
        None
    }

    fn set_ratio_at_path(&mut self, path: &[bool], ratio: f32) -> bool {
        match self {
            WindowTree::Split {
                ratio: current,
                first,
                second,
                ..
            } => {
                if let Some((next, rest)) = path.split_first() {
                    if *next {
                        second.set_ratio_at_path(rest, ratio)
                    } else {
                        first.set_ratio_at_path(rest, ratio)
                    }
                } else {
                    *current = ratio.clamp(0.1, 0.9);
                    true
                }
            }
            WindowTree::Leaf(_) => false,
        }
    }

    pub fn compute_rects(
        &self,
        area: ratatui::layout::Rect,
        out: &mut Vec<(usize, ratatui::layout::Rect)>,
        seps: &mut Vec<(u16, u16, u16)>,
    ) {
        use ratatui::layout::Rect;
        match self {
            WindowTree::Leaf(id) => {
                out.push((*id, area));
            }
            WindowTree::Split {
                dir,
                ratio,
                first,
                second,
            } => match dir {
                SplitDir::Horizontal => {
                    let total_h = area.height;
                    if total_h <= 3 {
                        first.compute_rects(area, out, seps);
                    } else {
                        let mut h1 = (total_h as f32 * ratio).round() as u16;
                        h1 = h1.clamp(2, total_h.saturating_sub(2));
                        let h2 = total_h.saturating_sub(h1);
                        let r1 = Rect::new(area.x, area.y, area.width, h1);
                        let r2 = Rect::new(area.x, area.y + h1, area.width, h2);
                        first.compute_rects(r1, out, seps);
                        second.compute_rects(r2, out, seps);
                    }
                }
                SplitDir::Vertical => {
                    let total_w = area.width;
                    if total_w <= 10 {
                        first.compute_rects(area, out, seps);
                    } else {
                        let rem_w = total_w.saturating_sub(1);
                        let mut w1 = (rem_w as f32 * ratio).round() as u16;
                        w1 = w1.clamp(4, rem_w.saturating_sub(4));
                        let w2 = rem_w.saturating_sub(w1);
                        let sep_x = area.x + w1;
                        seps.push((sep_x, area.y, area.height));
                        let r1 = Rect::new(area.x, area.y, w1, area.height);
                        let r2 = Rect::new(sep_x + 1, area.y, w2, area.height);
                        first.compute_rects(r1, out, seps);
                        second.compute_rects(r2, out, seps);
                    }
                }
            },
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VimMode {
    Normal,
    Insert,
    Visual,
    VisualLine,
    VisualBlock,
}

pub struct Completion {
    pub items: Vec<String>,
    pub selected: usize,
    pub range: Option<(Pos, Pos)>,
    lsp_items: HashMap<String, serde_json::Value>,
    prefix: String,
    original: Option<String>,
    original_range: Option<(Pos, Pos)>,
    original_cursor: Option<Pos>,
    preview: Option<String>,
}

impl Completion {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            selected: 0,
            range: None,
            lsp_items: HashMap::new(),
            prefix: String::new(),
            original: None,
            original_range: None,
            original_cursor: None,
            preview: None,
        }
    }

    fn clear(&mut self) {
        self.items.clear();
        self.selected = 0;
        self.range = None;
        self.lsp_items.clear();
        self.prefix.clear();
        self.original = None;
        self.original_range = None;
        self.original_cursor = None;
        self.preview = None;
    }
}

fn directional_window_neighbor(
    rects: &[(usize, ratatui::layout::Rect)],
    current_id: usize,
    direction: char,
) -> Option<usize> {
    let current = rects.iter().find(|(id, _)| *id == current_id)?.1;
    let current_left = u32::from(current.x);
    let current_top = u32::from(current.y);
    let current_right = current_left + u32::from(current.width);
    let current_bottom = current_top + u32::from(current.height);
    let current_center_x = current_left + u32::from(current.width) / 2;
    let current_center_y = current_top + u32::from(current.height) / 2;

    rects
        .iter()
        .filter_map(|(id, candidate)| {
            if *id == current_id {
                return None;
            }
            let left = u32::from(candidate.x);
            let top = u32::from(candidate.y);
            let right = left + u32::from(candidate.width);
            let bottom = top + u32::from(candidate.height);
            let center_x = left + u32::from(candidate.width) / 2;
            let center_y = top + u32::from(candidate.height) / 2;
            let overlaps_horizontally = left < current_right && current_left < right;
            let overlaps_vertically = top < current_bottom && current_top < bottom;

            let (distance, alignment) = match direction {
                'h' if overlaps_vertically && right <= current_left + 1 => (
                    current_left.saturating_sub(right),
                    center_y.abs_diff(current_center_y),
                ),
                'l' if overlaps_vertically && current_right <= left + 1 => (
                    left.saturating_sub(current_right),
                    center_y.abs_diff(current_center_y),
                ),
                'k' if overlaps_horizontally && bottom <= current_top + 1 => (
                    current_top.saturating_sub(bottom),
                    center_x.abs_diff(current_center_x),
                ),
                'j' if overlaps_horizontally && current_bottom <= top + 1 => (
                    top.saturating_sub(current_bottom),
                    center_x.abs_diff(current_center_x),
                ),
                _ => return None,
            };
            Some(((distance, alignment), *id))
        })
        .min_by_key(|(score, _)| *score)
        .map(|(_, id)| id)
}

// ----------------------------------------------------------------- editor
pub struct Editor {
    pub bufs: Vec<Buffer>,
    buffers_list_snapshot: Option<Vec<(String, bool, bool, usize, Option<PathBuf>)>>,
    pub cur: usize,
    pub prev_cur: Option<usize>,
    pub windows: Vec<Window>,
    pub active_win_id: usize,
    pub next_win_id: usize,
    pub win_tree: WindowTree,
    pub mouse_resize: Option<MouseResize>,
    pub tree_expanded: HashSet<PathBuf>,
    pub project_tree: Option<ProjectTree>,
    pub project_tree_open: bool,
    pub project_tree_focused: bool,
    pub vim_mode: VimMode,
    vim_goal_col: Option<usize>,
    vim_display_goal_col: Option<usize>,
    pub last_click: Option<(Instant, usize, usize)>,
    pub vim_pending: String,
    pub vim_op: Option<char>,
    pub vim_replace_next: bool,
    pub vim_count: usize,
    pub vim_operator_count: usize,
    pub vim_marks: HashMap<char, Pos>,
    pub vim_registers: HashMap<char, String>,
    pub vim_register: Option<char>,
    pub vim_last_find: Option<(char, char)>,
    pub vim_replace_mode: bool,
    pub vim_recording_insert: bool,
    pub vim_insert_record: Vec<Key>,
    pub vim_last_insert: Vec<Key>,
    pub vim_insert_prefix: Option<char>,
    pub vim_last_insert_prefix: Option<char>,
    pub vim_multi_cursors: Vec<Pos>,
    pub completion: Completion,
    completion_project_root: Option<PathBuf>,
    completion_project_stamp: Option<Instant>,
    completion_project_language: String,
    completion_project_words: HashMap<String, usize>,
    pub ai_suggestion: Option<String>,
    pub(crate) ai_suggestion_context: Option<(usize, Pos, u64)>,
    ai_config: Result<crate::ai::AiConfig, String>,
    ai_config_error_shown: bool,
    ai_generation: u64,
    ai_pending_since: Option<Instant>,
    ai_request: Option<PendingAiCompletion>,
    sql_request: Option<PendingSqlQuery>,
    http_request: Option<PendingHttpRequest>,
    http_bearer_token: Option<String>,
    sql_schema_tables: HashMap<String, Vec<String>>,
    pending_sql_schemas: Vec<PendingSqlSchema>,
    lsp_session: Option<crate::lsp::Session>,
    lsp_ready: bool,
    pub(crate) lsp_enabled: bool,
    lsp_open_documents: HashMap<PathBuf, (usize, u64)>,
    lsp_requests: HashMap<u64, (LspRequestKind, PathBuf)>,
    lsp_completion_requests: HashMap<u64, (PathBuf, usize, Pos, u64)>,
    lsp_completion_requested: Option<(PathBuf, u64, Pos)>,
    pub(crate) lsp_diagnostics: HashMap<PathBuf, Vec<serde_json::Value>>,
    lsp_install: Option<PendingLspInstall>,
    pub(crate) lsp_float: Option<Vec<String>>,
    pub auto_pair: bool,
    pub kill_ring: Vec<String>,
    pub mode: Mode,
    pub msg: String,
    pub pending: Vec<String>,
    pub quit: bool,
    pub terminal: Option<EmbeddedTerminal>,
    terminal_ctrl_x_pending: bool,
    pub text_h: usize,
    pub text_w: usize,
    pub git: Option<git::Info>,
    pub git_stamp: Instant,
    git_marks_stamp: Instant,
    merge_resolution: Option<MergeResolution>,
    pub keymap: HashMap<String, &'static str>,
    pub prefixes: HashSet<String>,
    pub line_numbers: bool,
    pub relative_line_numbers: bool,
    pub wrap: bool,
    pub auto_indent: bool,
    pub cwd: PathBuf,
    pub proj_root: Option<PathBuf>,
    search_root: Option<PathBuf>,
    pub last_search: String,
    pub last_search_forward: bool,
    pub recent_files: Vec<PathBuf>,
    pub bookmarks: Vec<PathBuf>,
    pub quick_files: Vec<PathBuf>,
    pub search_history: Vec<String>,
    pub command_history: Vec<String>,
    pub run_command: String,
    run_rx: Option<Receiver<RunEvent>>,
    pending_loads: Vec<PendingLoad>,
    pub(crate) directory_search: Option<PendingDirectorySearch>,
    git_op_rx: Option<Receiver<Result<String, String>>>,
    git_op_kind: Option<GitOperation>,
    git_op_started: Option<Instant>,
    git_op_frame: usize,
    git_info_rx: Option<Receiver<Option<git::Info>>>,
    git_marks_rx: Option<Receiver<(usize, u64, Option<Vec<u8>>)>>,
    run_stop_tx: Option<Sender<()>>,
    run_stopping: bool,
    run_dir: Option<PathBuf>,
    run_started: Option<Instant>,
    run_elapsed_tenths: u64,
    run_output: Vec<String>,
    last_cmd: String,
    prev_kill: bool,
    pub this_kill: bool,
    pub last_char: Option<char>,
    pub meta_pending: bool,
    pub arg: Option<usize>,
    pub arg_typing: bool,
    pub quote_next: bool,
    pub yank_n: usize,
    pub yank_span: Option<(Pos, Pos)>,
    pub clip: Option<String>,
    pub last_clip: Option<String>,
    pub file_clipboard: Option<PathBuf>,
    pub file_clipboard_cut: bool,
    pub arg_digits: bool,
    pub grep_fresh: bool,
    pub search_highlight: Option<(usize, Pos, Pos)>,
    pub screen_w: u16,
    pub screen_h: u16,
    pub disk_stamp: Instant,
}

impl Editor {
    pub fn new() -> Self {
        #[cfg(not(test))]
        let ai_config = crate::ai::load_config();
        #[cfg(test)]
        let ai_config = Ok(crate::ai::AiConfig::default());
        #[cfg(not(test))]
        let line_numbers = line_numbers_enabled().unwrap_or(false);
        #[cfg(test)]
        let line_numbers = false;
        #[cfg(not(test))]
        let relative_line_numbers = relative_line_numbers_enabled().unwrap_or(false);
        #[cfg(test)]
        let relative_line_numbers = false;
        #[cfg(not(test))]
        let (lsp_enabled, lsp_preference_error) = match crate::lsp::enabled_preference() {
            Ok(enabled) => (enabled, None),
            Err(error) => (false, Some(error)),
        };
        #[cfg(test)]
        let (lsp_enabled, lsp_preference_error): (bool, Option<String>) = (false, None);
        let mut keymap = HashMap::new();
        let mut prefixes = HashSet::new();
        for (k, c) in BINDINGS {
            keymap.insert(k.to_string(), *c);
            let parts: Vec<&str> = k.split(' ').collect();
            for i in 1..parts.len() {
                prefixes.insert(parts[..i].join(" "));
            }
        }
        let mut scratch = Buffer::new("*scratch*");
        scratch.hl = Highlighter::plain();
        let init_win = Window::new(1, 0);
        let mut editor = Editor {
            bufs: vec![scratch],
            buffers_list_snapshot: None,
            cur: 0,
            prev_cur: None,
            windows: vec![init_win],
            active_win_id: 1,
            next_win_id: 2,
            win_tree: WindowTree::Leaf(1),
            mouse_resize: None,
            tree_expanded: HashSet::new(),
            project_tree: None,
            project_tree_open: false,
            project_tree_focused: false,
            vim_mode: VimMode::Normal,
            vim_goal_col: None,
            vim_display_goal_col: None,
            last_click: None,
            vim_pending: String::new(),
            vim_op: None,
            vim_replace_next: false,
            vim_count: 0,
            vim_operator_count: 0,
            vim_marks: HashMap::new(),
            vim_registers: HashMap::new(),
            vim_register: None,
            vim_last_find: None,
            vim_replace_mode: false,
            vim_recording_insert: false,
            vim_insert_record: Vec::new(),
            vim_last_insert: Vec::new(),
            vim_insert_prefix: None,
            vim_last_insert_prefix: None,
            vim_multi_cursors: Vec::new(),
            completion: Completion::new(),
            completion_project_root: None,
            completion_project_stamp: None,
            completion_project_language: String::new(),
            completion_project_words: HashMap::new(),
            ai_suggestion: None,
            ai_suggestion_context: None,
            ai_config,
            ai_config_error_shown: false,
            ai_generation: 0,
            ai_pending_since: None,
            ai_request: None,
            sql_request: None,
            http_request: None,
            http_bearer_token: None,
            sql_schema_tables: HashMap::new(),
            pending_sql_schemas: Vec::new(),
            lsp_session: None,
            lsp_ready: false,
            lsp_enabled,
            lsp_open_documents: HashMap::new(),
            lsp_requests: HashMap::new(),
            lsp_completion_requests: HashMap::new(),
            lsp_completion_requested: None,
            lsp_diagnostics: HashMap::new(),
            lsp_install: None,
            lsp_float: None,
            auto_pair: true,
            kill_ring: Vec::new(),
            mode: Mode::Normal,
            msg: String::new(),
            pending: Vec::new(),
            quit: false,
            terminal: None,
            terminal_ctrl_x_pending: false,
            text_h: 24,
            text_w: 80,
            git: None,
            git_stamp: Instant::now(),
            git_marks_stamp: Instant::now(),
            merge_resolution: None,
            disk_stamp: Instant::now(),
            keymap,
            prefixes,
            line_numbers,
            relative_line_numbers,
            wrap: false,
            auto_indent: true,
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            proj_root: None,
            search_root: None,
            last_search: String::new(),
            last_search_forward: true,
            recent_files: Vec::new(),
            bookmarks: Vec::new(),
            quick_files: Vec::new(),
            search_history: Vec::new(),
            command_history: Vec::new(),
            run_command: String::new(),
            run_rx: None,
            pending_loads: Vec::new(),
            directory_search: None,
            git_op_rx: None,
            git_op_kind: None,
            git_op_started: None,
            git_op_frame: 0,
            git_info_rx: None,
            git_marks_rx: None,
            run_stop_tx: None,
            run_stopping: false,
            run_dir: None,
            run_started: None,
            run_elapsed_tenths: 0,
            run_output: Vec::new(),
            last_cmd: String::new(),
            prev_kill: false,
            this_kill: false,
            last_char: None,
            meta_pending: false,
            arg: None,
            arg_typing: false,
            quote_next: false,
            yank_n: 0,
            yank_span: None,
            clip: None,
            last_clip: None,
            file_clipboard: None,
            file_clipboard_cut: false,
            arg_digits: false,
            grep_fresh: false,
            search_highlight: None,
            screen_w: 80,
            screen_h: 24,
        };
        if let Some(error) = lsp_preference_error {
            editor.say(format!("Could not read LSP preference: {error}"));
        }
        editor
    }

    pub fn buf(&self) -> &Buffer {
        &self.bufs[self.cur]
    }
    pub fn buf_mut(&mut self) -> &mut Buffer {
        &mut self.bufs[self.cur]
    }
    pub fn say(&mut self, s: impl Into<String>) {
        self.msg = s.into();
    }

    pub(crate) fn toggle_line_numbers_cmd(&mut self) {
        let new_value = !self.line_numbers;
        match set_line_numbers_enabled(new_value) {
            Ok(()) => {
                self.line_numbers = new_value;
                let s = if new_value { "on" } else { "off" };
                self.say(format!("Line numbers {s}"));
            }
            Err(error) => self.say(format!("Could not update line numbers: {error}")),
        }
    }

    pub(crate) fn toggle_relative_line_numbers_cmd(&mut self) {
        let new_value = !self.relative_line_numbers;
        match set_relative_line_numbers_enabled(new_value) {
            Ok(()) => {
                self.relative_line_numbers = new_value;
                let state = if new_value { "on" } else { "off" };
                self.say(format!("Relative line numbers {state}"));
            }
            Err(error) => self.say(format!("Could not update relative line numbers: {error}")),
        }
    }

    pub(crate) fn ai_select_provider_cmd(&mut self) {
        self.ai_config = crate::ai::load_config();
        let config = match &self.ai_config {
            Ok(config) => config,
            Err(error) => {
                self.say(error.clone());
                return;
            }
        };
        let providers: Vec<String> = config.providers.keys().cloned().collect();
        if providers.is_empty() {
            self.say(format!(
                "No AI providers configured; edit {}",
                crate::ai::config_path().display()
            ));
            return;
        }
        self.start_prompt(Prompt::new(
            "AI provider: ",
            PKind::AiProvider,
            Some(providers),
        ));
    }

    pub(crate) fn ai_select_model_cmd(&mut self) {
        self.ai_config = crate::ai::load_config();
        let config = match &self.ai_config {
            Ok(config) => config,
            Err(error) => {
                self.say(error.clone());
                return;
            }
        };
        let Some(provider_id) = config.active_provider.as_deref() else {
            self.say("Select an AI provider first");
            return;
        };
        let Some(provider) = config.providers.get(provider_id) else {
            self.say(format!("Unknown AI provider: {provider_id}"));
            return;
        };
        let models: Vec<String> = provider.models.keys().cloned().collect();
        if models.is_empty() {
            self.say(format!("Provider {provider_id} has no models"));
            return;
        }
        self.start_prompt(Prompt::new("AI model: ", PKind::AiModel, Some(models)));
    }

    pub(crate) fn ai_set_api_key_cmd(&mut self) {
        self.ai_config = crate::ai::load_config();
        let provider_id = match &self.ai_config {
            Ok(config) => match config.active_provider.as_deref() {
                Some(provider_id) => provider_id.to_string(),
                None => {
                    self.say("Select an AI provider first");
                    return;
                }
            },
            Err(error) => {
                self.say(error.clone());
                return;
            }
        };
        self.start_prompt(Prompt::new(
            &format!("API key for {provider_id}: "),
            PKind::AiApiKey,
            None,
        ));
    }

    pub(crate) fn toggle_ai_completion_cmd(&mut self) {
        self.ai_config = crate::ai::load_config();
        let config = match &self.ai_config {
            Ok(config) => config,
            Err(error) => {
                self.say(error.clone());
                return;
            }
        };
        let mut config = config.clone();
        if config.completion_enabled {
            config.completion_enabled = false;
        } else {
            let Some((provider_id, _, _, _)) = crate::ai::active_provider(&config) else {
                self.say("Select an AI provider and model first");
                return;
            };
            if let Err(error) = crate::ai::load_api_key(provider_id) {
                self.say(format!("{error}; run M-x ai-set-api-key first"));
                return;
            }
            config.completion_enabled = true;
        }
        match crate::ai::save_config(&config) {
            Ok(()) => {
                let enabled = config.completion_enabled;
                self.ai_config = Ok(config);
                self.ai_config_error_shown = false;
                self.ai_generation = self.ai_generation.wrapping_add(1);
                self.ai_pending_since = None;
                self.ai_suggestion = None;
                self.ai_suggestion_context = None;
                self.say(format!(
                    "AI completion {}",
                    if enabled { "enabled" } else { "disabled" }
                ));
            }
            Err(error) => self.say(error),
        }
    }

    pub(crate) fn sql_command(&mut self) {
        let servers = match crate::mcp::load_servers() {
            Ok(servers) => servers,
            Err(error) => {
                self.say(error);
                return;
            }
        };
        let choices = crate::mcp::enabled_local_servers(&servers);
        if choices.is_empty() {
            self.say(format!(
                "No enabled local MCP databases configured in {}",
                crate::ai::config_path().display()
            ));
            return;
        }
        self.start_prompt(Prompt::new(
            "SQL database: ",
            PKind::SqlDatabase,
            Some(choices),
        ));
    }

    fn sql_database_selected(&mut self, server_id: &str) {
        let servers = match crate::mcp::load_servers() {
            Ok(servers) => servers,
            Err(error) => {
                self.say(error);
                return;
            }
        };
        let Some(server) = servers.get(server_id) else {
            self.say(format!("Unknown MCP database: {server_id}"));
            return;
        };
        if !server.enabled || server.transport_type != "local" || server.command.is_empty() {
            self.say(format!(
                "MCP database {server_id} is not configured as an enabled local server"
            ));
            return;
        }

        let base_name = format!("*SQL: {server_id}*");
        let mut name = base_name.clone();
        let mut suffix = 2;
        while self.bufs.iter().any(|buffer| buffer.name == name) {
            name = format!("{base_name} <{suffix}>");
            suffix += 1;
        }
        let mut buffer = Buffer::new(&name);
        buffer.sql_server = Some(server_id.to_string());
        buffer.hl = Highlighter::by_name("SQL").unwrap_or_else(Highlighter::plain);
        self.bufs.push(buffer);
        self.switch_to(self.bufs.len() - 1);
        self.vim_mode = VimMode::Insert;
        self.say(format!(
            "SQL buffer connected to {server_id}; M-RET or C-c C-r runs statement/selection"
        ));
        self.start_sql_schema_load(server_id.to_string(), server.clone());
    }

    pub(crate) fn sql_refresh_schema_cmd(&mut self) {
        let Some(server_id) = self.buf().sql_server.clone() else {
            self.say("Not in a SQL query buffer");
            return;
        };
        let servers = match crate::mcp::load_servers() {
            Ok(servers) => servers,
            Err(error) => {
                self.say(error);
                return;
            }
        };
        let Some(server) = servers.get(&server_id).cloned() else {
            self.say(format!("Unknown MCP database: {server_id}"));
            return;
        };
        self.start_sql_schema_load(server_id, server);
    }

    pub(crate) fn sql_stop_cmd(&mut self) {
        self.poll_sql_query();
        let Some(pending) = self.sql_request.take() else {
            self.say("No SQL query is running");
            return;
        };
        let _ = pending.cancel.send(());
        self.say(format!(
            "Cancellation requested for SQL query on {}",
            pending.server_id
        ));
    }

    pub(crate) fn http_command(&mut self) {
        let base_name = "*HTTP Request*";
        let mut name = base_name.to_string();
        let mut suffix = 2;
        while self.bufs.iter().any(|buffer| buffer.name == name) {
            name = format!("{base_name} <{suffix}>");
            suffix += 1;
        }
        let mut buffer = Buffer::new(&name);
        buffer.http_request = true;
        buffer.set_text("GET https://example.com/\nAccept: application/json\n\n");
        self.bufs.push(buffer);
        self.switch_to(self.bufs.len() - 1);
        self.vim_mode = VimMode::Insert;
        self.say(
            "HTTP request buffer; M-RET sends, M-x http-set-token sets an in-memory Bearer token",
        );
    }

    pub(crate) fn http_set_token_cmd(&mut self) {
        self.start_prompt(Prompt::new(
            "Bearer token (empty clears): ",
            PKind::HttpToken,
            None,
        ));
    }

    fn http_token_entered(&mut self, value: &str) {
        let token = value.trim();
        if token.is_empty() {
            self.http_bearer_token = None;
            self.say("HTTP Bearer token cleared");
        } else {
            self.http_bearer_token = Some(token.to_string());
            self.say("HTTP Bearer token stored in memory for this session");
        }
    }

    pub(crate) fn http_send_cmd(&mut self) {
        self.execute_http_request();
    }

    pub(crate) fn http_stop_cmd(&mut self) {
        let Some(pending) = self.http_request.as_ref() else {
            self.say("No HTTP request is running");
            return;
        };
        pending.cancel.store(true, Ordering::Relaxed);
        self.say("HTTP request cancellation requested");
    }

    fn execute_http_request(&mut self) {
        if self.http_request.is_some() {
            self.say("An HTTP request is already running");
            return;
        }
        if !self.buf().http_request {
            self.say("Not in an HTTP request buffer");
            return;
        }
        let request = match Self::parse_http_request(&self.buf().text()) {
            Ok(request) => request,
            Err(error) => {
                self.say(format!("Invalid HTTP request: {error}"));
                return;
            }
        };
        let request_buffer_name = self.buf().name.clone();
        let vim_mode = self.vim_mode;
        let token = self.http_bearer_token.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("ow-http-request".into())
            .spawn(move || {
                let _ = sender.send(Self::perform_http_request(request, token, worker_cancel));
            });
        if let Err(error) = worker {
            self.say(format!("Could not start HTTP request: {error}"));
            return;
        }
        self.http_request = Some(PendingHttpRequest {
            request_buffer_name,
            vim_mode,
            cancel,
            receiver,
        });
        self.say("Sending HTTP request...");
    }

    fn parse_http_request(text: &str) -> Result<HttpRequestSpec, String> {
        let normalized = text.replace("\r\n", "\n");
        let (head, body) = normalized.split_once("\n\n").unwrap_or((&normalized, ""));
        let mut lines = head.lines();
        let request_line = lines
            .next()
            .ok_or_else(|| "expected METHOD URL on the first line".to_string())?;
        let mut parts = request_line.split_whitespace();
        let method = parts
            .next()
            .ok_or_else(|| "expected an HTTP method".to_string())?
            .to_ascii_uppercase();
        let url = parts
            .next()
            .ok_or_else(|| "expected a URL after the method".to_string())?
            .to_string();
        if parts.next().is_some() {
            return Err("use only METHOD URL on the first line".into());
        }
        if !matches!(
            method.as_str(),
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
        ) {
            return Err(format!("unsupported HTTP method {method}"));
        }
        if !(url.starts_with("http://") || url.starts_with("https://"))
            || url.chars().any(char::is_whitespace)
        {
            return Err("URL must start with http:// or https:// and contain no spaces".into());
        }
        let parsed_url =
            url::Url::parse(&url).map_err(|error| format!("Invalid request URL: {error}"))?;
        if parsed_url.host_str().is_none()
            || !parsed_url.username().is_empty()
            || parsed_url.password().is_some()
        {
            return Err("URL must have a host and cannot contain embedded credentials".into());
        }

        let mut headers = Vec::new();
        for line in lines {
            let (name, value) = line
                .split_once(':')
                .ok_or_else(|| format!("invalid header line: {line}"))?;
            let name = name.trim();
            let value = value.trim();
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
                || value.contains(['\r', '\n'])
            {
                return Err(format!("invalid HTTP header: {line}"));
            }
            headers.push((name.to_string(), value.to_string()));
        }

        Ok(HttpRequestSpec {
            method,
            url,
            headers,
            body: body.to_string(),
        })
    }

    fn perform_http_request(
        request: HttpRequestSpec,
        bearer_token: Option<String>,
        cancel: Arc<AtomicBool>,
    ) -> Result<String, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("HTTP request cancelled".into());
        }
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(30))
            .redirects(0)
            .build();
        const MAX_REDIRECTS: usize = 8;
        const MAX_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;

        let mut current_url = url::Url::parse(&request.url)
            .map_err(|error| format!("Invalid request URL: {error}"))?;
        let mut method = request.method;
        let mut headers = request.headers;
        let mut body = request.body;
        let mut may_send_bearer_token = true;

        for redirect_count in 0..=MAX_REDIRECTS {
            if cancel.load(Ordering::Relaxed) {
                return Err("HTTP request cancelled".into());
            }
            let mut http_request = agent.request(&method, current_url.as_str());
            let has_authorization = headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("authorization"));
            for (name, value) in &headers {
                http_request = http_request.set(name, value);
            }
            if may_send_bearer_token && !has_authorization {
                if let Some(token) = bearer_token.as_deref().filter(|token| !token.is_empty()) {
                    http_request = http_request.set("Authorization", &format!("Bearer {token}"));
                }
            }
            let response = match if body.is_empty() {
                http_request.call()
            } else {
                http_request.send_string(&body)
            } {
                Ok(response) => response,
                Err(ureq::Error::Status(_, response)) => response,
                Err(ureq::Error::Transport(error)) => {
                    return Err(format!("HTTP transport failed: {error}"));
                }
            };

            if cancel.load(Ordering::Relaxed) {
                return Err("HTTP request cancelled".into());
            }
            let status = response.status();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if let Some(location) = response.header("Location") {
                    if redirect_count == MAX_REDIRECTS {
                        return Err(format!("Too many HTTP redirects (limit {MAX_REDIRECTS})"));
                    }
                    let next_url = current_url
                        .join(location)
                        .map_err(|error| format!("Invalid redirect URL: {error}"))?;
                    if !matches!(next_url.scheme(), "http" | "https")
                        || next_url.host_str().is_none()
                        || !next_url.username().is_empty()
                        || next_url.password().is_some()
                    {
                        return Err(
                            "Redirect must target an HTTP(S) URL without embedded credentials"
                                .into(),
                        );
                    }
                    let same_origin = current_url.scheme() == next_url.scheme()
                        && current_url.host_str() == next_url.host_str()
                        && current_url.port_or_known_default() == next_url.port_or_known_default();
                    if !same_origin {
                        may_send_bearer_token = false;
                        headers.retain(|(name, _)| {
                            !matches!(
                                name.to_ascii_lowercase().as_str(),
                                "authorization" | "cookie" | "proxy-authorization"
                            )
                        });
                    }
                    if status == 303
                        || (matches!(status, 301 | 302) && method != "GET" && method != "HEAD")
                    {
                        method = "GET".into();
                        body.clear();
                        headers.retain(|(name, _)| {
                            !matches!(
                                name.to_ascii_lowercase().as_str(),
                                "content-type" | "content-length" | "transfer-encoding"
                            )
                        });
                    }
                    current_url = next_url;
                    continue;
                }
            }

            let mut output = format!("HTTP {} {}\n", status, response.status_text());
            for name in response.headers_names() {
                if let Some(value) = response.header(&name) {
                    output.push_str(&format!("{name}: {value}\n"));
                }
            }
            output.push_str("\n");
            let mut reader = response.into_reader().take(MAX_RESPONSE_BYTES + 1);
            let mut bytes = Vec::new();
            let mut chunk = [0; 8192];
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err("HTTP request cancelled".into());
                }
                let read = reader
                    .read(&mut chunk)
                    .map_err(|error| format!("Could not read HTTP response: {error}"))?;
                if read == 0 {
                    break;
                }
                bytes.extend_from_slice(&chunk[..read]);
            }
            let truncated = bytes.len() as u64 > MAX_RESPONSE_BYTES;
            bytes.truncate(MAX_RESPONSE_BYTES as usize);
            let body = String::from_utf8_lossy(&bytes);
            output.push_str(&format_http_response_body(&body));
            if truncated {
                output.push_str("\n\n[Response body truncated at 2 MiB]");
            }
            return Ok(output);
        }
        Err("Too many HTTP redirects".into())
    }

    fn poll_http_request(&mut self) -> bool {
        let result = match self.http_request.as_ref() {
            Some(pending) => match pending.receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    Some(Err("HTTP request worker stopped unexpectedly".into()))
                }
            },
            None => return false,
        };
        let Some(result) = result else {
            return false;
        };
        let Some(pending) = self.http_request.take() else {
            return false;
        };
        match result {
            Ok(output) => {
                self.show_http_response(&pending.request_buffer_name, &output, pending.vim_mode)
            }
            Err(error) if error == "HTTP request cancelled" => self.say(error),
            Err(error) => self.say(format!("HTTP request failed: {error}")),
        }
        true
    }

    fn show_http_response(&mut self, request_buffer_name: &str, output: &str, vim_mode: VimMode) {
        let result_name = "*HTTP Response*";
        let request_window = self
            .bufs
            .iter()
            .position(|buffer| buffer.name == request_buffer_name)
            .and_then(|index| {
                self.windows
                    .iter()
                    .find(|window| window.buf_idx == index)
                    .map(|window| window.id)
            });
        let result_window = self
            .bufs
            .iter()
            .position(|buffer| buffer.name == result_name && buffer.kind == BufKind::List)
            .and_then(|index| {
                self.windows
                    .iter()
                    .find(|window| window.buf_idx == index)
                    .map(|window| window.id)
            });
        if let Some(window) = result_window {
            self.set_active_window(window);
        } else {
            if let Some(window) = request_window {
                self.set_active_window(window);
            }
            self.split_window_below();
            self.set_active_window(self.next_win_id - 1);
        }
        self.open_special(result_name, BufKind::List, output, Vec::new(), false);
        self.buf_mut().read_only = true;
        if let Some((header, body)) = output.split_once("\n\n") {
            if serde_json::from_str::<serde_json::Value>(body).is_ok() {
                let buffer = self.buf_mut();
                buffer.hl = Highlighter::by_name("JSON").unwrap_or_else(Highlighter::plain);
                buffer.syntax_start_line = Some(header.lines().count() + 1);
            }
        }
        if let Some(window) = request_window {
            self.set_active_window(window);
            self.vim_mode = vim_mode;
        } else {
            self.vim_mode = VimMode::Normal;
        }
        self.say("HTTP response received");
    }

    fn start_sql_schema_load(&mut self, server_id: String, server: crate::mcp::McpServerConfig) {
        if self
            .pending_sql_schemas
            .iter()
            .any(|pending| pending.server_id == server_id)
        {
            self.say(format!("Already loading table names for {server_id}"));
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("ow-sql-schema".into())
            .spawn(move || {
                let _ = sender.send(crate::mcp::load_table_names(&server));
            });
        if let Err(error) = worker {
            self.say(format!("Could not start schema lookup: {error}"));
            return;
        }
        self.pending_sql_schemas.push(PendingSqlSchema {
            server_id: server_id.clone(),
            receiver,
        });
        self.say(format!("Loading table names from {server_id}..."));
    }

    fn execute_sql_query(&mut self) {
        if self.buf().http_request {
            self.execute_http_request();
            return;
        }
        if self.sql_request.is_some() {
            self.say("A SQL query is already running");
            return;
        }
        let Some(server_id) = self.buf().sql_server.clone() else {
            self.say("This is not a SQL query buffer");
            return;
        };
        let query = self.sql_query_at_cursor();
        if query.trim().is_empty() {
            self.say("No SQL statement at cursor or selection");
            return;
        }
        let servers = match crate::mcp::load_servers() {
            Ok(servers) => servers,
            Err(error) => {
                self.say(error);
                return;
            }
        };
        let Some(server) = servers.get(&server_id).cloned() else {
            self.say(format!("Unknown MCP database: {server_id}"));
            return;
        };
        let query_buffer_name = self.buf().name.clone();
        let worker_query = query.clone();
        let vim_mode = self.vim_mode;
        let (sender, receiver) = mpsc::channel();
        let (cancel, cancel_receiver) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("ow-sql-query".into())
            .spawn(move || {
                let _ = sender.send(crate::mcp::execute_sql_cancellable(
                    &server,
                    &worker_query,
                    &cancel_receiver,
                ));
            });
        if let Err(error) = worker {
            self.say(format!("Could not start SQL query worker: {error}"));
            return;
        }
        self.sql_request = Some(PendingSqlQuery {
            query_buffer_name,
            server_id: server_id.clone(),
            query,
            vim_mode,
            cancel,
            receiver,
        });
        self.say(format!("Running SQL query on {server_id}..."));
    }

    fn sql_query_at_cursor(&self) -> String {
        let buffer = self.buf();
        if buffer.mark_active {
            if let Some(mark) = buffer.mark {
                let selection = buffer.text_in(mark, buffer.cursor);
                if !selection.trim().is_empty() {
                    return selection;
                }
            }
        }
        let text = buffer.text();
        let cursor_char = (0..buffer.cursor.line)
            .map(|line| buffer.line_len(line) + 1)
            .sum::<usize>()
            + buffer.cursor.col;
        let cursor_byte = text
            .char_indices()
            .nth(cursor_char)
            .map_or(text.len(), |(byte, _)| byte);
        crate::mcp::statement_at_cursor(&text, cursor_byte)
    }

    fn poll_sql_query(&mut self) -> bool {
        let received =
            self.sql_request
                .as_ref()
                .and_then(|pending| match pending.receiver.try_recv() {
                    Ok(result) => Some(result),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => {
                        Some(Err("SQL query worker stopped unexpectedly".into()))
                    }
                });
        let Some(result) = received else {
            return false;
        };
        let Some(pending) = self.sql_request.take() else {
            return false;
        };
        match result {
            Ok(output) => {
                self.show_sql_results(
                    &pending.query_buffer_name,
                    &pending.server_id,
                    &pending.query,
                    &output,
                    pending.vim_mode,
                );
            }
            Err(error) => self.say(format!("SQL query failed: {error}")),
        }
        true
    }

    fn poll_sql_schemas(&mut self) -> bool {
        let mut pending = Vec::new();
        let mut completed = Vec::new();
        for request in self.pending_sql_schemas.drain(..) {
            match request.receiver.try_recv() {
                Ok(result) => completed.push((request.server_id, result)),
                Err(TryRecvError::Empty) => pending.push(request),
                Err(TryRecvError::Disconnected) => completed.push((
                    request.server_id,
                    Err("schema lookup worker stopped unexpectedly".into()),
                )),
            }
        }
        self.pending_sql_schemas = pending;

        let mut redraw = false;
        for (server_id, result) in completed {
            match result {
                Ok(tables) => {
                    let count = tables.len();
                    self.sql_schema_tables.insert(server_id.clone(), tables);
                    if self.buf().sql_server.as_deref() == Some(server_id.as_str()) {
                        self.say(format!("Loaded {count} table names from {server_id}"));
                        if matches!(self.mode, Mode::Normal) && self.vim_mode == VimMode::Insert {
                            self.update_completion();
                        }
                    }
                }
                Err(error) => {
                    self.say(format!(
                        "Could not load table names for {server_id}: {error}"
                    ));
                }
            }
            redraw = true;
        }
        redraw
    }

    fn show_sql_results(
        &mut self,
        query_buffer_name: &str,
        server_id: &str,
        query: &str,
        output: &str,
        vim_mode: VimMode,
    ) {
        let result_name = format!("*SQL results: {server_id}*");
        let tables = crate::mcp::referenced_tables(query);
        let table_header = if tables.is_empty() {
            "Tables (from SQL): (not detected)".to_string()
        } else {
            format!("Tables (from SQL): {}", tables.join(", "))
        };
        let output = format!("Database: {server_id}\n{table_header}\n\n{output}");
        let query_window = self
            .bufs
            .iter()
            .position(|buffer| buffer.name == query_buffer_name)
            .and_then(|index| {
                self.windows
                    .iter()
                    .find(|window| window.buf_idx == index)
                    .map(|window| window.id)
            });
        let result_window = self
            .bufs
            .iter()
            .position(|buffer| buffer.name == result_name && buffer.kind == BufKind::List)
            .and_then(|index| {
                self.windows
                    .iter()
                    .find(|window| window.buf_idx == index)
                    .map(|window| window.id)
            });
        if let Some(window) = result_window {
            self.set_active_window(window);
        } else {
            if let Some(window) = query_window {
                self.set_active_window(window);
            }
            self.split_window_below();
            self.set_active_window(self.next_win_id - 1);
        }
        self.open_special(&result_name, BufKind::List, &output, Vec::new(), false);
        {
            let buffer = self.buf_mut();
            buffer.read_only = true;
            buffer.sql_result = true;
            buffer.sql_table_header_line = output
                .lines()
                .position(|line| line.starts_with('+'))
                .map(|line| line + 1);
        }
        if let Some(window) = query_window {
            self.set_active_window(window);
            self.vim_mode = vim_mode;
        } else {
            self.vim_mode = VimMode::Normal;
        }
        self.say(format!("SQL results from {server_id}"));
    }

    fn ai_provider_selected(&mut self, provider_id: &str) {
        let Ok(mut config) = self.ai_config.clone() else {
            self.say("Could not load AI provider configuration");
            return;
        };
        if let Err(error) = crate::ai::select_provider(&mut config, provider_id) {
            self.say(error);
            return;
        }
        match crate::ai::save_config(&config) {
            Ok(()) => {
                self.ai_config = Ok(config);
                self.ai_config_error_shown = false;
                self.say(format!("AI provider selected: {provider_id}"));
            }
            Err(error) => self.say(error),
        }
    }

    fn ai_model_selected(&mut self, model_id: &str) {
        let Ok(mut config) = self.ai_config.clone() else {
            self.say("Could not load AI provider configuration");
            return;
        };
        if let Err(error) = crate::ai::select_model(&mut config, model_id) {
            self.say(error);
            return;
        }
        match crate::ai::save_config(&config) {
            Ok(()) => {
                self.ai_config = Ok(config);
                self.ai_config_error_shown = false;
                self.say(format!("AI model selected: {model_id}"));
            }
            Err(error) => self.say(error),
        }
    }

    fn ai_api_key_entered(&mut self, key: &str) {
        let provider_id = match &self.ai_config {
            Ok(config) => config.active_provider.as_deref(),
            Err(error) => {
                self.say(error.clone());
                return;
            }
        };
        let Some(provider_id) = provider_id else {
            self.say("Select an AI provider first");
            return;
        };
        if key.trim().is_empty() {
            self.say("API key cannot be empty");
            return;
        }
        match crate::ai::save_api_key(provider_id, key) {
            Ok(()) => {
                self.ai_config_error_shown = false;
                self.say(format!("API key saved for provider {provider_id}"));
            }
            Err(error) => self.say(error),
        }
    }

    fn ai_request_context(&self) -> Option<(usize, Pos, u64, String)> {
        if self.buf().kind != BufKind::File || !self.vim_multi_cursors.is_empty() {
            return None;
        }
        let buffer = self.buf();
        let cursor = buffer.cursor;
        let current_line = buffer.line_text(cursor.line)?;
        let chars: Vec<char> = current_line.chars().collect();
        if cursor.col != chars.len() {
            return None;
        }

        let first_line = cursor.line.saturating_sub(30);
        let before = (first_line..cursor.line)
            .filter_map(|line| buffer.line_text(line))
            .chain(std::iter::once(current_line.to_string()))
            .collect::<Vec<_>>()
            .join("\n");
        let after = ((cursor.line + 1)..(cursor.line + 9).min(buffer.line_count()))
            .filter_map(|line| buffer.line_text(line))
            .collect::<Vec<_>>()
            .join("\n");
        let before: String = before
            .chars()
            .rev()
            .take(6_000)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let after: String = after.chars().take(2_000).collect();
        let context = format!(
            "Language: {}\nCode before cursor:\n{}\n\nCode after cursor:\n{}",
            buffer.hl.name, before, after
        );
        Some((self.cur, cursor, buffer.version, context))
    }

    fn schedule_ai_completion(&mut self) {
        self.ai_generation = self.ai_generation.wrapping_add(1);
        self.ai_suggestion = None;
        self.ai_suggestion_context = None;
        self.ai_pending_since = None;

        if !matches!(self.mode, Mode::Normal) || self.vim_mode != VimMode::Insert {
            return;
        }
        let config = match &self.ai_config {
            Ok(config) => config,
            Err(_) => return,
        };
        if !config.completion_enabled {
            return;
        }
        if crate::ai::active_provider(config).is_none() {
            return;
        }
        if self.ai_request_context().is_some() {
            self.ai_pending_since = Some(Instant::now());
        }
    }

    fn poll_ai_completion(&mut self) -> bool {
        let received =
            self.ai_request
                .as_ref()
                .and_then(|pending| match pending.receiver.try_recv() {
                    Ok(result) => Some(result),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => {
                        Some(Err("AI completion worker stopped unexpectedly".into()))
                    }
                });
        let mut redraw = false;
        if let Some(result) = received {
            if let Some(pending) = self.ai_request.take() {
                let current = pending.generation == self.ai_generation
                    && self.cur == pending.buffer_index
                    && self.vim_mode == VimMode::Insert
                    && self.bufs.get(pending.buffer_index).is_some_and(|buffer| {
                        buffer.cursor == pending.cursor && buffer.version == pending.version
                    });
                if current {
                    match result {
                        Ok(suggestion) => {
                            self.ai_suggestion = Some(suggestion);
                            self.ai_suggestion_context =
                                Some((pending.buffer_index, pending.cursor, pending.version));
                        }
                        Err(error) => self.say(error),
                    }
                    redraw = true;
                }
            }
        }

        if self.ai_request.is_none()
            && self
                .ai_pending_since
                .is_some_and(|since| since.elapsed() >= Duration::from_millis(650))
        {
            self.ai_pending_since = None;
            let config = match &self.ai_config {
                Ok(config) => config,
                Err(error) => {
                    if !self.ai_config_error_shown {
                        self.say(error.clone());
                        self.ai_config_error_shown = true;
                    }
                    return true;
                }
            };
            let Some((provider_id, model_id, provider, _)) = crate::ai::active_provider(config)
            else {
                if config.active_provider.is_some() && !self.ai_config_error_shown {
                    self.say(
                        "Selected AI provider/model is invalid; run M-x ai-select-provider and M-x ai-select-model",
                    );
                    self.ai_config_error_shown = true;
                    return true;
                }
                return redraw;
            };
            let Some((buffer_index, cursor, version, context)) = self.ai_request_context() else {
                return redraw;
            };
            let api_key = match crate::ai::load_api_key(provider_id) {
                Ok(api_key) => api_key,
                Err(error) => {
                    if !self.ai_config_error_shown {
                        self.say(format!("{error}; run M-x ai-set-api-key"));
                        self.ai_config_error_shown = true;
                        return true;
                    }
                    return redraw;
                }
            };
            let provider_id = provider_id.to_string();
            let model_id = model_id.to_string();
            let base_url = provider.options.base_url.clone();
            let ca_cert = provider
                .options
                .ca_cert
                .as_deref()
                .map(crate::ai::resolve_ca_cert_path);
            let generation = self.ai_generation;
            let (sender, receiver) = mpsc::channel();
            std::thread::spawn(move || {
                let result = crate::ai::load_custom_prompt().and_then(|custom_prompt| {
                    crate::ai::request_completion(
                        &provider_id,
                        &model_id,
                        &base_url,
                        ca_cert.as_deref(),
                        &api_key,
                        &context,
                        custom_prompt.as_deref(),
                    )
                });
                let _ = sender.send(result);
            });
            self.ai_request = Some(PendingAiCompletion {
                generation,
                buffer_index,
                cursor,
                version,
                receiver,
            });
            redraw = true;
        }
        redraw
    }

    pub(crate) fn accept_ai_suggestion(&mut self) -> bool {
        let Some((buffer_index, cursor, version)) = self.ai_suggestion_context else {
            return false;
        };
        if buffer_index != self.cur
            || self.vim_mode != VimMode::Insert
            || !self
                .bufs
                .get(buffer_index)
                .is_some_and(|buffer| buffer.cursor == cursor && buffer.version == version)
        {
            self.ai_suggestion = None;
            self.ai_suggestion_context = None;
            return false;
        }
        let Some(suggestion) = self.ai_suggestion.take() else {
            return false;
        };
        let end = self.buf_mut().insert(cursor, &suggestion);
        self.buf_mut().cursor = end;
        self.ai_suggestion_context = None;
        self.ai_pending_since = None;
        self.ai_generation = self.ai_generation.wrapping_add(1);
        true
    }

    pub fn current_ai_suggestion(&self) -> Option<&str> {
        let (buffer_index, cursor, version) = self.ai_suggestion_context?;
        if buffer_index == self.cur
            && self.vim_mode == VimMode::Insert
            && self
                .bufs
                .get(buffer_index)
                .is_some_and(|buffer| buffer.cursor == cursor && buffer.version == version)
        {
            self.ai_suggestion.as_deref()
        } else {
            None
        }
    }

    // ------------------------------------------------------ files/buffers
    pub fn norm_path(&self, s: &str) -> PathBuf {
        let s = if let Some(rest) = s.strip_prefix("~/") {
            match std::env::var_os("HOME") {
                Some(h) => PathBuf::from(h).join(rest).to_string_lossy().to_string(),
                None => s.to_string(),
            }
        } else {
            s.to_string()
        };
        let p = PathBuf::from(&s);
        let p = if p.is_absolute() {
            p
        } else {
            self.workspace_root().join(p)
        };
        if let Ok(c) = std::fs::canonicalize(&p) {
            return c;
        }
        match (
            p.parent().and_then(|d| std::fs::canonicalize(d).ok()),
            p.file_name(),
        ) {
            (Some(d), Some(f)) => d.join(f),
            _ => p,
        }
    }

    pub fn switch_to(&mut self, idx: usize) {
        if idx != self.cur {
            crate::image_widget::clear_terminal_graphics();
            self.vim_goal_col = None;
            self.prev_cur = Some(self.cur);
            self.search_highlight = None;
        }
        self.cur = idx;
        if let Some(w) = self.windows.iter_mut().find(|w| w.id == self.active_win_id) {
            w.buf_idx = idx;
            if idx < self.bufs.len() {
                let b = &self.bufs[idx];
                w.cursor = b.cursor;
                w.top = b.top;
                w.left = b.left;
            }
        }
        self.refresh_git_info();
        self.lsp_ensure_for_current_buffer();
    }

    pub fn open_path(&mut self, path: &Path) -> Result<usize, String> {
        if let Some(i) = self
            .bufs
            .iter()
            .position(|b| b.kind == BufKind::File && b.path.as_deref() == Some(path))
        {
            self.remember_recent(path);
            return Ok(i);
        }
        let b = if path.is_dir() {
            return Err("is a directory".into());
        } else if path.exists() {
            let metadata =
                std::fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
            let file_size = metadata.len();
            if file_size >= ASYNC_FILE_LOAD_THRESHOLD {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_default();
                let mut placeholder = Buffer::new(&name);
                placeholder.path = Some(path.to_path_buf());
                placeholder.file_size = Some(file_size);
                placeholder.mtime = metadata.modified().ok();
                placeholder.redetect();
                placeholder.read_only = true;
                let load_path = path.to_path_buf();
                let (sender, receiver) = mpsc::channel();
                std::thread::Builder::new()
                    .name("ow-file-loader".into())
                    .spawn(move || {
                        let result = Buffer::load(&load_path).map_err(|error| error.to_string());
                        let _ = sender.send(result);
                    })
                    .map_err(|error| {
                        format!("Could not start loading {}: {error}", path.display())
                    })?;
                let index = self.add_buffer(placeholder, path);
                self.pending_loads.push(PendingLoad {
                    buffer_index: index,
                    path: path.to_path_buf(),
                    receiver,
                });
                self.say(format!("Loading {}…", path.display()));
                return Ok(index);
            } else {
                Buffer::load(path).map_err(|e| format!("{}: {e}", path.display()))?
            }
        } else {
            let mut b = Buffer::new(
                &path
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default(),
            );
            b.path = Some(path.to_path_buf());
            b.redetect();
            b
        };
        Ok(self.add_buffer(b, path))
    }

    fn add_buffer(&mut self, b: Buffer, path: &Path) -> usize {
        // drop an untouched *scratch* when the first real file is opened
        if self.bufs.len() == 1
            && self.bufs[0].name == "*scratch*"
            && !self.bufs[0].modified
            && self.bufs[0].line_count() == 1
            && self.bufs[0].line_len(0) == 0
        {
            self.bufs.clear();
            self.cur = 0;
        }
        self.bufs.push(b);
        self.remember_recent(path);
        self.bufs.len() - 1
    }

    fn remember_recent(&mut self, path: &Path) {
        let path = path.to_path_buf();
        self.recent_files.retain(|p| p != &path);
        self.recent_files.insert(0, path);
        self.recent_files.truncate(30);
        let file = ow_config_dir().join("recent");
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let data = self
            .recent_files
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let _ = std::fs::write(file, data);
    }

    pub fn recent_files_cmd(&mut self) {
        if self.recent_files.is_empty() {
            self.recent_files = std::fs::read_to_string(ow_config_dir().join("recent"))
                .map(|s| {
                    s.lines()
                        .map(PathBuf::from)
                        .filter(|p| p.exists())
                        .collect()
                })
                .unwrap_or_default();
        }
        let choices = self
            .recent_files
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>();
        if choices.is_empty() {
            self.say("No recent files");
            return;
        }
        self.start_prompt(Prompt::new("Recent file: ", PKind::FindFile, Some(choices)));
    }

    pub fn bookmark_current_file(&mut self) {
        let Some(path) = self.buf().path.clone() else {
            self.say("Current buffer is not a file");
            return;
        };
        if self.bookmarks.is_empty() {
            self.bookmarks = std::fs::read_to_string(ow_config_dir().join("bookmarks"))
                .map(|s| s.lines().map(PathBuf::from).collect())
                .unwrap_or_default();
        }
        if !self.bookmarks.contains(&path) {
            self.bookmarks.push(path);
        }
        let file = ow_config_dir().join("bookmarks");
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let data = self
            .bookmarks
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let _ = std::fs::write(file, data);
        self.say("File bookmarked");
    }

    pub fn bookmark_list(&mut self) {
        if self.bookmarks.is_empty() {
            self.bookmarks = std::fs::read_to_string(ow_config_dir().join("bookmarks"))
                .map(|s| {
                    s.lines()
                        .map(PathBuf::from)
                        .filter(|p| p.exists())
                        .collect()
                })
                .unwrap_or_default();
        }
        let choices = self
            .bookmarks
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>();
        if choices.is_empty() {
            self.say("No file bookmarks");
            return;
        }
        self.start_prompt(Prompt::new("Bookmark: ", PKind::FindFile, Some(choices)));
    }

    pub fn remove_current_file_bookmark(&mut self) {
        let Some(path) = self.buf().path.clone() else {
            self.say("Current buffer is not a file");
            return;
        };
        if self.bookmarks.is_empty() {
            self.bookmarks = std::fs::read_to_string(ow_config_dir().join("bookmarks"))
                .map(|s| s.lines().map(PathBuf::from).collect())
                .unwrap_or_default();
        }
        let original_len = self.bookmarks.len();
        self.bookmarks.retain(|bookmark| bookmark != &path);
        if self.bookmarks.len() == original_len {
            self.say("Current file is not bookmarked");
            return;
        }

        let file = ow_config_dir().join("bookmarks");
        if let Some(parent) = file.parent() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                self.say(format!("Could not save bookmarks: {error}"));
                return;
            }
        }
        let data = self
            .bookmarks
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        if let Err(error) = std::fs::write(file, data) {
            self.say(format!("Could not save bookmarks: {error}"));
            return;
        }
        self.say("File bookmark removed");
    }

    fn load_quick_files(&mut self) -> Result<(), String> {
        if !self.quick_files.is_empty() {
            return Ok(());
        }
        let file = ow_config_dir().join("quick-files");
        match std::fs::read_to_string(file) {
            Ok(data) => {
                self.quick_files = data
                    .lines()
                    .map(PathBuf::from)
                    .filter(|path| path.exists())
                    .collect();
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("Could not load quick files: {error}")),
        }
    }

    fn save_quick_files(&self, files: &[PathBuf]) -> Result<(), String> {
        let file = ow_config_dir().join("quick-files");
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("Could not save quick files: {error}"))?;
        }
        let data = files
            .iter()
            .map(|path| path.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(file, data).map_err(|error| format!("Could not save quick files: {error}"))
    }

    pub fn add_quick_file(&mut self) {
        let Some(path) = self.buf().path.clone() else {
            self.say("Current buffer is not a file");
            return;
        };
        if let Err(error) = self.load_quick_files() {
            self.say(error);
            return;
        }
        if self.quick_files.contains(&path) {
            self.say("File is already in quick files");
            return;
        }
        let mut files = self.quick_files.clone();
        files.push(path);
        match self.save_quick_files(&files) {
            Ok(()) => {
                self.quick_files = files;
                self.say(format!("Added quick file {}", self.quick_files.len()));
            }
            Err(error) => self.say(error),
        }
    }

    pub fn quick_files_cmd(&mut self) {
        if let Err(error) = self.load_quick_files() {
            self.say(error);
            return;
        }
        self.quick_files.retain(|path| path.exists());
        let choices = self
            .quick_files
            .iter()
            .map(|path| path.to_string_lossy().to_string())
            .collect::<Vec<_>>();
        if choices.is_empty() {
            self.say("No quick files");
            return;
        }
        self.start_prompt(Prompt::new(
            "Quick file (RET open, d delete): ",
            PKind::QuickFiles,
            Some(choices),
        ));
    }

    pub fn quick_file_at(&mut self, slot: usize) {
        if let Err(error) = self.load_quick_files() {
            self.say(error);
            return;
        }
        let Some(path) = slot
            .checked_sub(1)
            .and_then(|index| self.quick_files.get(index))
            .cloned()
        else {
            self.say(format!("No quick file at slot {slot}"));
            return;
        };
        if !path.exists() {
            self.say(format!("Quick file does not exist: {}", path.display()));
            return;
        }
        match self.open_path(&path) {
            Ok(index) => self.switch_to(index),
            Err(error) => self.say(error),
        }
    }

    fn remove_selected_quick_file(&mut self, prompt: &mut Prompt) {
        let Some(selected) = prompt.matches.get(prompt.sel).cloned() else {
            self.say("No quick file selected");
            return;
        };
        let selected = PathBuf::from(selected);
        let mut files = self.quick_files.clone();
        let original_len = files.len();
        files.retain(|path| path != &selected);
        if files.len() == original_len {
            self.say("Selected file is not in quick files");
            return;
        }
        match self.save_quick_files(&files) {
            Ok(()) => {
                self.quick_files = files;
                let choices: Vec<String> = self
                    .quick_files
                    .iter()
                    .map(|path| path.to_string_lossy().to_string())
                    .collect();
                prompt.lower = choices.iter().map(|path| path.to_lowercase()).collect();
                prompt.choices = Some(choices);
                prompt.input.clear();
                prompt.cur = 0;
                prompt.update();
                self.say("Quick file removed");
            }
            Err(error) => self.say(error),
        }
    }

    pub fn search_history_cmd(&mut self) {
        if self.search_history.is_empty() {
            self.search_history = std::fs::read_to_string(ow_config_dir().join("search-history"))
                .map(|s| s.lines().map(|line| line.to_string()).collect())
                .unwrap_or_default();
        }
        if self.search_history.is_empty() {
            self.say("No search history");
            return;
        }
        self.start_prompt(Prompt::new(
            "Search history: ",
            PKind::SearchHistory,
            Some(self.search_history.clone()),
        ));
    }

    fn remember_command(&mut self, name: &str) {
        if name == "self-insert-command" {
            return;
        }
        self.command_history.retain(|item| item != name);
        self.command_history.insert(0, name.to_string());
        self.command_history.truncate(50);
        let file = ow_config_dir().join("command-history");
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(file, self.command_history.join("\n"));
    }

    pub fn save_session(&self) {
        let file = ow_config_dir().join("session");
        if let Some(parent) = file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut rows = Vec::new();
        for b in &self.bufs {
            if b.kind == BufKind::File {
                if let Some(path) = &b.path {
                    rows.push(format!(
                        "{}\t{}\t{}",
                        path.to_string_lossy(),
                        b.cursor.line,
                        b.cursor.col
                    ));
                }
            }
        }
        let _ = std::fs::write(file, rows.join("\n"));
    }

    pub fn restore_session(&mut self) {
        let data = match std::fs::read_to_string(ow_config_dir().join("session")) {
            Ok(s) => s,
            Err(_) => return,
        };
        for row in data.lines() {
            let mut fields = row.rsplitn(3, '\t');
            let col = fields
                .next()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            let line = fields
                .next()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            let Some(path) = fields.next() else {
                continue;
            };
            if !Path::new(path).exists() {
                continue;
            }
            if let Ok(i) = self.open_path(Path::new(path)) {
                self.switch_to(i);
                let height = self.text_h;
                let b = self.buf_mut();
                b.cursor = b.clamp(Pos::new(line, col));
                b.top = line.saturating_sub(height / 2);
            }
        }
    }

    pub fn find_file(&mut self, s: &str) {
        let p = self.norm_path(s);
        if p.is_dir() {
            self.open_dir(&p);
            return;
        }
        let existed = p.exists();
        match self.open_path(&p) {
            Ok(i) => {
                let ro = self.bufs[i].read_only;
                let is_image = self.bufs[i].kind == BufKind::Image;
                self.switch_to(i);
                if !existed {
                    self.say("(New file)");
                } else if !is_image && ro {
                    self.say("Binary file: opened read-only");
                }
            }
            Err(e) => self.say(e),
        }
    }

    pub fn goto_line_in_cur(&mut self, line: usize, col: usize) {
        let b = self.buf_mut();
        b.cursor = b.clamp(Pos::new(line.saturating_sub(1), col));
    }

    pub fn kill_buffer_idx(&mut self, idx: usize) {
        crate::image_widget::clear_terminal_graphics();
        self.search_highlight = None;
        if self.bufs.len() == 1 {
            self.pending_loads.retain(|load| load.buffer_index != idx);
            self.bufs[0] = Buffer::new("*scratch*");
            self.cur = 0;
            for w in &mut self.windows {
                w.buf_idx = 0;
                w.cursor = Pos::default();
                w.top = 0;
                w.left = 0;
            }
            return;
        }
        self.bufs.remove(idx);
        self.pending_loads.retain_mut(|load| {
            if load.buffer_index == idx {
                false
            } else {
                if load.buffer_index > idx {
                    load.buffer_index -= 1;
                }
                true
            }
        });
        let target = match self.prev_cur {
            Some(p) if p != idx => Some(if p > idx { p - 1 } else { p }),
            _ => None,
        };
        if idx < self.cur {
            self.cur -= 1;
        } else if idx == self.cur {
            self.cur = target.unwrap_or(idx.min(self.bufs.len() - 1));
        }
        self.prev_cur = None;
        self.cur = self.cur.min(self.bufs.len() - 1);
        for w in &mut self.windows {
            if w.buf_idx == idx {
                w.buf_idx = self.cur;
                w.cursor = Pos::default();
                w.top = 0;
                w.left = 0;
            } else if w.buf_idx > idx {
                w.buf_idx -= 1;
            }
        }
        self.refresh_git_info();
    }

    // ----------------------------------------------------------- windows
    pub fn sync_active_win_from_buf(&mut self) {
        if let Some(w) = self.windows.iter_mut().find(|w| w.id == self.active_win_id) {
            if w.buf_idx < self.bufs.len() {
                let b = &self.bufs[w.buf_idx];
                w.cursor = b.cursor;
                w.top = b.top;
                w.left = b.left;
            }
        }
    }

    pub fn set_active_window(&mut self, next_id: usize) {
        if next_id == self.active_win_id {
            return;
        }
        self.terminal_ctrl_x_pending = false;
        self.sync_active_win_from_buf();
        if let Some(w) = self.windows.iter().find(|w| w.id == next_id) {
            let b_idx = w.buf_idx;
            let cursor = w.cursor;
            let top = w.top;
            let left = w.left;
            if self.cur != b_idx {
                self.search_highlight = None;
            }
            self.active_win_id = next_id;
            self.cur = b_idx;
            if b_idx < self.bufs.len() {
                self.bufs[b_idx].cursor = cursor;
                self.bufs[b_idx].top = top;
                self.bufs[b_idx].left = left;
            }
            self.refresh_git_info();
        }
    }

    pub fn split_window(&mut self, dir: SplitDir) {
        self.sync_active_win_from_buf();
        let new_id = self.next_win_id;
        self.next_win_id += 1;
        let active_win = self
            .windows
            .iter()
            .find(|w| w.id == self.active_win_id)
            .cloned();
        if let Some(cur) = active_win {
            let new_win = Window {
                id: new_id,
                buf_idx: cur.buf_idx,
                cursor: cur.cursor,
                top: cur.top,
                left: cur.left,
                workspace_root: cur.workspace_root,
                search_root: cur.search_root,
            };
            self.windows.push(new_win);
            self.win_tree.split(self.active_win_id, new_id, dir);
        }
    }

    pub fn split_window_below(&mut self) {
        self.split_window(SplitDir::Horizontal);
    }

    pub fn split_window_right(&mut self) {
        self.split_window(SplitDir::Vertical);
    }

    pub fn open_terminal(&mut self) {
        let terminal_buffer = self
            .bufs
            .iter()
            .position(|buffer| buffer.kind == BufKind::Terminal);

        let terminal_exited = match self.terminal.as_mut() {
            Some(terminal) => match terminal.is_exited() {
                Ok(exited) => exited,
                Err(error) => {
                    self.say(format!("Could not check terminal process: {error}"));
                    true
                }
            },
            None => true,
        };
        if terminal_exited {
            match EmbeddedTerminal::spawn(&self.workspace_root()) {
                Ok(terminal) => self.terminal = Some(terminal),
                Err(error) => {
                    self.say(format!("Could not open terminal: {error}"));
                    return;
                }
            }
        }

        let terminal_buffer = terminal_buffer.unwrap_or_else(|| {
            let mut buffer = Buffer::new("*terminal*");
            buffer.kind = BufKind::Terminal;
            buffer.read_only = true;
            self.bufs.push(buffer);
            self.bufs.len() - 1
        });

        if let Some(window_id) = self
            .windows
            .iter()
            .find(|window| window.buf_idx == terminal_buffer)
            .map(|window| window.id)
        {
            self.set_active_window(window_id);
            return;
        }

        self.split_window_below();
        let terminal_window_id = self.next_win_id - 1;
        if let Some(window) = self
            .windows
            .iter_mut()
            .find(|window| window.id == terminal_window_id)
        {
            window.buf_idx = terminal_buffer;
            window.cursor = Pos::default();
            window.top = 0;
            window.left = 0;
        }
        self.set_active_window(terminal_window_id);
    }

    fn close_terminal(&mut self) {
        let terminal_window = self
            .windows
            .iter()
            .find(|window| {
                self.bufs
                    .get(window.buf_idx)
                    .is_some_and(|buffer| buffer.kind == BufKind::Terminal)
            })
            .map(|window| window.id);
        if let Some(window_id) = terminal_window {
            self.set_active_window(window_id);
            if self.windows.len() > 1 {
                self.delete_window();
            } else {
                let scratch = self
                    .bufs
                    .iter()
                    .position(|buffer| buffer.name == "*scratch*" && buffer.kind == BufKind::File)
                    .unwrap_or_else(|| {
                        self.bufs.push(Buffer::new("*scratch*"));
                        self.bufs.len() - 1
                    });
                self.switch_to(scratch);
            }
        }
        self.terminal = None;
        self.terminal_ctrl_x_pending = false;
    }

    fn switch_terminal_focus(&mut self) {
        let target = if self.buf().kind == BufKind::Terminal {
            self.windows
                .iter()
                .find(|window| {
                    self.bufs
                        .get(window.buf_idx)
                        .is_some_and(|buffer| buffer.kind != BufKind::Terminal)
                })
                .map(|window| window.id)
        } else {
            self.windows
                .iter()
                .find(|window| {
                    self.bufs
                        .get(window.buf_idx)
                        .is_some_and(|buffer| buffer.kind == BufKind::Terminal)
                })
                .map(|window| window.id)
        };
        if let Some(window_id) = target {
            self.set_active_window(window_id);
            self.terminal_ctrl_x_pending = false;
        }
    }

    pub fn move_current_window(&mut self, direction: char) {
        self.sync_active_win_from_buf();
        let current_id = self.active_win_id;
        let tree_width = self.project_tree_width();
        let window_x = if tree_width > 0 {
            tree_width.saturating_add(1)
        } else {
            0
        };
        let area = ratatui::layout::Rect::new(
            window_x,
            0,
            self.screen_w.saturating_sub(window_x),
            self.screen_h.saturating_sub(1),
        );
        let mut rects = Vec::new();
        let mut separators = Vec::new();
        self.win_tree
            .compute_rects(area, &mut rects, &mut separators);
        let current_rect = rects
            .iter()
            .find(|(id, _)| *id == current_id)
            .map(|(_, rect)| *rect);
        let Some(current_rect) = current_rect else {
            self.say("Could not find current window");
            return;
        };

        let target_id = directional_window_neighbor(&rects, current_id, direction).or_else(|| {
            let current_x = u32::from(current_rect.x) + u32::from(current_rect.width) / 2;
            let current_y = u32::from(current_rect.y) + u32::from(current_rect.height) / 2;
            rects
                .iter()
                .filter(|(id, _)| *id != current_id)
                .min_by_key(|(_, rect)| {
                    let x = u32::from(rect.x) + u32::from(rect.width) / 2;
                    let y = u32::from(rect.y) + u32::from(rect.height) / 2;
                    current_x.abs_diff(x) + current_y.abs_diff(y)
                })
                .map(|(id, _)| *id)
        });
        let Some(target_id) = target_id else {
            self.say("No other window to move beside");
            return;
        };

        let (split_dir, current_first) = match direction {
            'h' => (SplitDir::Vertical, true),
            'l' => (SplitDir::Vertical, false),
            'k' => (SplitDir::Horizontal, true),
            'j' => (SplitDir::Horizontal, false),
            _ => {
                self.say("Invalid window direction");
                return;
            }
        };
        let mut moved_tree = self.win_tree.clone();
        let moved = moved_tree.remove_leaf(current_id)
            && moved_tree.split(target_id, current_id, split_dir)
            && (!current_first || moved_tree.swap_leaf_positions(current_id, target_id));
        if moved {
            self.win_tree = moved_tree;
            self.say("Moved window");
        } else {
            self.say("Could not move window");
        }
    }

    pub fn delete_other_windows(&mut self) {
        self.windows.retain(|w| w.id == self.active_win_id);
        self.win_tree = WindowTree::Leaf(self.active_win_id);
    }

    pub fn delete_window(&mut self) {
        if self.windows.len() <= 1 {
            self.say("Cannot delete the only window");
            return;
        }
        let target_id = self.active_win_id;
        self.win_tree.remove_leaf(target_id);
        self.windows.retain(|w| w.id != target_id);
        let leaves = self.win_tree.leaves();
        if let Some(&first) = leaves.first() {
            self.set_active_window(first);
        }
    }

    pub fn other_window(&mut self) {
        if self.windows.iter().any(|window| {
            self.bufs
                .get(window.buf_idx)
                .is_some_and(|buffer| buffer.kind == BufKind::Terminal)
        }) {
            self.switch_terminal_focus();
            return;
        }
        let leaves = self.win_tree.leaves();
        if leaves.len() <= 1 {
            return;
        }
        if let Some(pos) = leaves.iter().position(|&id| id == self.active_win_id) {
            let next_id = leaves[(pos + 1) % leaves.len()];
            self.set_active_window(next_id);
        }
    }

    pub fn balance_windows(&mut self) {
        self.win_tree.balance();
        self.say("Balanced windows");
    }

    pub fn open_special(
        &mut self,
        name: &str,
        kind: BufKind,
        text: &str,
        meta: Vec<LineMeta>,
        keep_pos: bool,
    ) {
        let idx = match self
            .bufs
            .iter()
            .position(|b| b.name == name && b.kind == kind)
        {
            Some(i) => i,
            None => {
                let mut b = Buffer::new(name);
                b.kind = kind;
                self.bufs.push(b);
                self.bufs.len() - 1
            }
        };
        let old = self.bufs[idx].cursor;
        {
            let b = &mut self.bufs[idx];
            b.hl = match kind {
                BufKind::GitDiff => Highlighter::by_name("Diff").unwrap_or_else(Highlighter::plain),
                _ => Highlighter::plain(),
            };
            b.set_special(text, meta);
            b.top = if keep_pos { b.top } else { 0 };
            b.cursor = if keep_pos {
                b.clamp(old)
            } else {
                Pos::default()
            };
        }
        let (cursor, top, left) = {
            let buffer = &self.bufs[idx];
            (buffer.cursor, buffer.top, buffer.left)
        };
        for window in self
            .windows
            .iter_mut()
            .filter(|window| window.buf_idx == idx)
        {
            window.cursor = cursor;
            window.top = top;
            window.left = left;
        }
        if idx != self.cur {
            self.switch_to(idx);
        }
    }

    pub fn git_merge_resolve(&mut self) {
        if self.merge_resolution.is_some() {
            self.say("A merge conflict is already open");
            return;
        }

        self.sync_active_win_from_buf();
        let buffer = self.buf();
        let cursor_line = buffer.cursor.line;
        let line_count = buffer.line_count();
        let mut first_conflict = None;
        let mut selected_conflict = None;
        for start in 0..line_count {
            if !buffer
                .line_text(start)
                .is_some_and(|line| line.starts_with("<<<<<<< "))
            {
                continue;
            }
            let Some(separator) = (start + 1..line_count).find(|&line| {
                buffer
                    .line_text(line)
                    .is_some_and(|text| text.starts_with("======="))
            }) else {
                continue;
            };
            let Some(end) = (separator + 1..line_count).find(|&line| {
                buffer
                    .line_text(line)
                    .is_some_and(|text| text.starts_with(">>>>>>> "))
            }) else {
                continue;
            };
            let conflict = (start, separator, end);
            first_conflict.get_or_insert(conflict);
            if cursor_line >= start && cursor_line <= end {
                selected_conflict = Some(conflict);
                break;
            }
        }
        let Some((start, separator, end)) = selected_conflict.or(first_conflict) else {
            self.say("No merge conflict found in this buffer");
            return;
        };

        let original_buffer_idx = self.cur;
        let replace_start = Pos::new(start, 0);
        let append_newline = end + 1 < line_count;
        let replace_end = if append_newline {
            Pos::new(end + 1, 0)
        } else {
            buffer.end()
        };
        let ours = (start + 1..separator)
            .filter_map(|line| buffer.line_text(line))
            .collect::<Vec<_>>()
            .join("\n");
        let theirs = (separator + 1..end)
            .filter_map(|line| buffer.line_text(line))
            .collect::<Vec<_>>()
            .join("\n");
        let saved_tree = self.win_tree.clone();
        let saved_windows = self.windows.clone();
        let saved_active_win_id = self.active_win_id;
        let saved_cur = self.cur;

        let suffix = self.next_win_id;
        let mut ours_buffer = Buffer::new(&format!("*merge ours {suffix}*"));
        ours_buffer.set_text(&ours);
        ours_buffer.read_only = true;
        let ours_buffer_idx = self.bufs.len();
        self.bufs.push(ours_buffer);

        let mut theirs_buffer = Buffer::new(&format!("*merge incoming {suffix}*"));
        theirs_buffer.set_text(&theirs);
        theirs_buffer.read_only = true;
        let theirs_buffer_idx = self.bufs.len();
        self.bufs.push(theirs_buffer);

        let mut result_buffer = Buffer::new(&format!("*merge result {suffix}*"));
        result_buffer.set_text(&ours);
        let result_buffer_idx = self.bufs.len();
        self.bufs.push(result_buffer);

        self.split_window_below();
        let result_window_id = self.next_win_id - 1;
        self.split_window_right();
        let incoming_window_id = self.next_win_id - 1;
        self.set_active_window(result_window_id);
        for window in &mut self.windows {
            if window.id == saved_active_win_id {
                window.buf_idx = ours_buffer_idx;
            } else if window.id == result_window_id {
                window.buf_idx = result_buffer_idx;
            } else if window.id == incoming_window_id {
                window.buf_idx = theirs_buffer_idx;
            }
            window.cursor = Pos::default();
            window.top = 0;
            window.left = 0;
        }
        self.cur = result_buffer_idx;
        self.merge_resolution = Some(MergeResolution {
            saved_tree,
            saved_windows,
            saved_active_win_id,
            saved_cur,
            original_buffer_idx,
            replace_start,
            replace_end,
            append_newline,
            ours,
            theirs,
            result_buffer_idx,
            ours_buffer_idx,
            theirs_buffer_idx,
            result_window_id,
        });
        self.say("Merge view: 1 ours, 2 incoming, edit result below, Enter apply, q cancel");
    }

    fn merge_resolution_key(&mut self, key: &str) -> bool {
        if !matches!(self.mode, Mode::Normal) || self.vim_mode != VimMode::Normal {
            return false;
        }
        match key {
            "1" | "2" => {
                let Some(session) = self.merge_resolution.as_ref() else {
                    return false;
                };
                let (buffer_idx, window_id, text, label) = if key == "1" {
                    (
                        session.result_buffer_idx,
                        session.result_window_id,
                        session.ours.clone(),
                        "current",
                    )
                } else {
                    (
                        session.result_buffer_idx,
                        session.result_window_id,
                        session.theirs.clone(),
                        "incoming",
                    )
                };
                self.bufs[buffer_idx].set_text(&text);
                self.set_active_window(window_id);
                self.cur = buffer_idx;
                self.say(format!(
                    "Copied {label} change to result; edit it or press Enter to apply"
                ));
                true
            }
            "RET" => {
                self.finish_merge_resolution(true);
                true
            }
            "q" | "C-g" => {
                self.finish_merge_resolution(false);
                true
            }
            _ => false,
        }
    }

    fn finish_merge_resolution(&mut self, apply: bool) {
        let Some(session) = self.merge_resolution.take() else {
            return;
        };
        if apply {
            let result = self.bufs[session.result_buffer_idx]
                .text_in(Pos::default(), self.bufs[session.result_buffer_idx].end());
            let mut replacement = result;
            if session.append_newline {
                replacement.push('\n');
            }
            let buffer = &mut self.bufs[session.original_buffer_idx];
            buffer.begin_undo_group();
            buffer.delete(session.replace_start, session.replace_end);
            buffer.insert(session.replace_start, &replacement);
            buffer.cursor = session.replace_start;
            buffer.mark_active = false;
            buffer.modified = true;
            buffer.end_undo_group();
        }

        self.win_tree = session.saved_tree;
        self.windows = session.saved_windows;
        self.active_win_id = session.saved_active_win_id;
        self.cur = session.saved_cur;
        if apply {
            if let Some(window) = self.windows.iter_mut().find(|w| w.id == self.active_win_id) {
                window.cursor = session.replace_start;
            }
        }
        let mut temporary_buffers = [
            session.result_buffer_idx,
            session.ours_buffer_idx,
            session.theirs_buffer_idx,
        ];
        temporary_buffers.sort_unstable_by(|left, right| right.cmp(left));
        for index in temporary_buffers {
            self.bufs.remove(index);
        }
        self.refresh_git_info();
        self.say(if apply {
            "Merge conflict resolved"
        } else {
            "Merge resolution cancelled"
        });
    }

    /// Open a directory in a Dired buffer. The current directory is stored in
    /// Buffer::path; line metadata is reserved for the entries shown on screen.
    pub fn open_dir(&mut self, dir: &Path) {
        self.open_dir_at(dir, None);
    }

    /// Open a directory and optionally select an entry inside it.
    pub fn open_dir_at(&mut self, dir: &Path, select: Option<&Path>) {
        let dir = match std::fs::canonicalize(dir) {
            Ok(path) => path,
            Err(err) => {
                self.say(format!("Dired: cannot access {}: {err}", dir.display()));
                return;
            }
        };
        let read_dir = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                self.say(format!("Dired: cannot read {}: {err}", dir.display()));
                return;
            }
        };

        let mut entries: Vec<(bool, String, PathBuf)> = Vec::new();
        let mut entry_error = None;
        for item in read_dir {
            match item {
                Ok(entry) => {
                    let path = entry.path();
                    let is_dir = std::fs::metadata(&path)
                        .map(|metadata| metadata.is_dir())
                        .unwrap_or(false);
                    entries.push((
                        is_dir,
                        entry.file_name().to_string_lossy().into_owned(),
                        path,
                    ));
                }
                Err(err) => entry_error = Some(err),
            }
        }
        entries.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
        });

        let mut text = format!("{}:\n", dir.display());
        let parent_meta = dir
            .parent()
            .map(|parent| LineMeta::Path(parent.to_path_buf()))
            .unwrap_or(LineMeta::None);
        let mut meta = vec![LineMeta::None, parent_meta];
        text.push_str("  ../\n");
        for (is_dir, name, path) in &entries {
            text.push_str(&format!("  {}{}\n", name, if *is_dir { "/" } else { "" }));
            meta.push(LineMeta::Path(path.clone()));
        }

        let name = format!("*dired {}*", dir.display());
        self.open_special(&name, BufKind::Dired, &text, meta, false);
        {
            let visible_height = self.text_h.saturating_sub(2) / 2;
            let buffer = self.buf_mut();
            buffer.path = Some(dir.clone());
            let selected_line = select
                .and_then(|wanted| {
                    buffer.meta.iter().position(
                        |item| matches!(item, LineMeta::Path(path) if path.as_path() == wanted),
                    )
                })
                .unwrap_or(1);
            buffer.cursor = Pos::new(selected_line.min(buffer.line_count().saturating_sub(1)), 2);
            buffer.top = buffer.cursor.line.saturating_sub(visible_height);
        }
        if let Some(err) = entry_error {
            self.say(format!("Dired: some entries could not be read: {err}"));
        }
    }

    pub fn project_tree_root(&self) -> Option<PathBuf> {
        self.project_tree.as_ref().map(|tree| tree.root.clone())
    }

    pub fn open_project_tree(&mut self, root: &Path) {
        let root = match std::fs::canonicalize(root) {
            Ok(path) if path.is_dir() => path,
            _ => {
                self.say(format!("Project tree: not a directory: {}", root.display()));
                return;
            }
        };
        self.tree_expanded.insert(root.clone());
        self.project_tree = Some(ProjectTree {
            root: root.clone(),
            entries: Vec::new(),
            cursor: 0,
            top: 0,
            pending: String::new(),
        });
        self.refresh_project_tree(None);
        self.project_tree_open = true;
        self.project_tree_focused = true;
        self.proj_root = Some(root);
    }

    fn refresh_project_tree(&mut self, selected: Option<&Path>) {
        let Some(root) = self.project_tree.as_ref().map(|tree| tree.root.clone()) else {
            return;
        };
        let mut entries = Vec::new();
        self.append_project_tree(&root, 0, &mut entries);
        if let Some(tree) = self.project_tree.as_mut() {
            tree.entries = entries;
            if let Some(selected) = selected {
                if let Some(cursor) = tree.entries.iter().position(|entry| entry.path == selected) {
                    tree.cursor = cursor;
                } else {
                    tree.cursor = tree.cursor.min(tree.entries.len().saturating_sub(1));
                }
            }
            tree.top = tree.top.min(tree.cursor);
        }
    }

    fn append_project_tree(&self, dir: &Path, depth: usize, entries: &mut Vec<ProjectTreeEntry>) {
        let Ok(dir_entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut dir_entries: Vec<_> = dir_entries.flatten().collect();
        dir_entries.sort_by(|a, b| {
            let a_dir = a.file_type().is_ok_and(|kind| kind.is_dir());
            let b_dir = b.file_type().is_ok_and(|kind| kind.is_dir());
            b_dir.cmp(&a_dir).then_with(|| {
                a.file_name()
                    .to_string_lossy()
                    .to_lowercase()
                    .cmp(&b.file_name().to_string_lossy().to_lowercase())
            })
        });

        for entry in dir_entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            if matches!(name.as_str(), ".git" | "target" | "node_modules") {
                continue;
            }
            let path = entry.path();
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            let expanded = is_dir && self.tree_expanded.contains(&path);
            entries.push(ProjectTreeEntry {
                path: path.clone(),
                name,
                depth,
                is_dir,
                expanded,
            });
            if expanded {
                self.append_project_tree(&path, depth + 1, entries);
            }
        }
    }

    pub fn toggle_project_tree_directory(&mut self, path: &Path) {
        if self.tree_expanded.contains(path) {
            self.tree_expanded.remove(path);
        } else {
            self.tree_expanded.insert(path.to_path_buf());
        }
        self.refresh_project_tree(Some(path));
    }

    pub fn project_tree_selected_path(&self) -> Option<PathBuf> {
        self.project_tree
            .as_ref()
            .and_then(|tree| tree.entries.get(tree.cursor))
            .map(|entry| entry.path.clone())
    }

    fn project_tree_current_dir(&self) -> Option<PathBuf> {
        let tree = self.project_tree.as_ref()?;
        match tree.entries.get(tree.cursor) {
            Some(entry) if entry.is_dir => Some(entry.path.clone()),
            Some(entry) => entry.path.parent().map(Path::to_path_buf),
            None => Some(tree.root.clone()),
        }
    }

    pub fn project_tree_width(&self) -> u16 {
        if !self.project_tree_open || self.screen_w < 30 {
            return 0;
        }
        (self.screen_w / 4)
            .clamp(18, 30)
            .min(self.screen_w.saturating_sub(13))
    }

    fn move_project_tree_cursor(&mut self, delta: isize) {
        let Some(tree) = self.project_tree.as_mut() else {
            return;
        };
        if tree.entries.is_empty() {
            tree.cursor = 0;
        } else if delta < 0 {
            tree.cursor = tree.cursor.saturating_sub(delta.unsigned_abs());
        } else {
            tree.cursor = tree
                .cursor
                .saturating_add(delta as usize)
                .min(tree.entries.len() - 1);
        }
        self.fix_project_tree_scroll();
    }

    fn fix_project_tree_scroll(&mut self) {
        let height = self.screen_h.saturating_sub(2) as usize;
        if height == 0 {
            return;
        }
        if let Some(tree) = self.project_tree.as_mut() {
            if tree.cursor < tree.top {
                tree.top = tree.cursor;
            } else if tree.cursor >= tree.top + height {
                tree.top = tree.cursor + 1 - height;
            }
        }
    }

    fn open_project_tree_file(&mut self, path: &Path) {
        self.split_window_right();
        let new_window = self.next_win_id - 1;
        self.set_active_window(new_window);
        match self.open_path(path) {
            Ok(index) => {
                self.switch_to(index);
                self.project_tree_focused = false;
            }
            Err(error) => {
                self.say(error);
                self.delete_window();
            }
        }
    }

    pub fn visit_project_tree_entry(&mut self) {
        let Some(entry) = self
            .project_tree
            .as_ref()
            .and_then(|tree| tree.entries.get(tree.cursor))
            .cloned()
        else {
            return;
        };
        if entry.is_dir {
            self.toggle_project_tree_directory(&entry.path);
        } else {
            self.open_project_tree_file(&entry.path);
        }
    }

    pub fn copy_file(&mut self, path: PathBuf) {
        if !path_exists(path.as_path()) {
            self.say(format!("Copy failed: {} no longer exists", path.display()));
            return;
        }
        self.file_clipboard = Some(path.clone());
        self.file_clipboard_cut = false;
        self.say(format!(
            "Copied: {}",
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
    }

    pub fn cut_file(&mut self, path: PathBuf) {
        if !path_exists(path.as_path()) {
            self.say(format!("Cut failed: {} no longer exists", path.display()));
            return;
        }
        self.file_clipboard = Some(path.clone());
        self.file_clipboard_cut = true;
        self.say(format!(
            "Cut: {}",
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
    }

    pub fn paste_file(&mut self, dest_dir: PathBuf) {
        let Some(src) = self.file_clipboard.clone() else {
            self.say("No file in clipboard");
            return;
        };
        let Some(file_name) = src.file_name() else {
            self.say("Paste failed: invalid source path");
            return;
        };
        let dest = dest_dir.join(file_name);
        if !path_exists(src.as_path()) {
            self.say(format!("Paste failed: {} no longer exists", src.display()));
            return;
        }
        if src == dest {
            self.say("Paste cancelled: source and destination are identical");
            return;
        }
        if src.is_dir() && dest.starts_with(&src) {
            self.say("Paste cancelled: cannot copy a directory into itself");
            return;
        }
        if path_exists(dest.as_path()) {
            self.say(format!("Paste failed: {} already exists", dest.display()));
            return;
        }

        let result = if self.file_clipboard_cut {
            match std::fs::rename(&src, &dest) {
                Ok(()) => Ok(()),
                Err(rename_error) => {
                    // Cross-device moves cannot be completed with rename alone.
                    match copy_path_recursive(&src, &dest) {
                        Ok(()) => match remove_path_recursive(&src) {
                            Ok(()) => Ok(()),
                            Err(err) => {
                                let _ = remove_path_recursive(&dest);
                                Err(err)
                            }
                        },
                        Err(copy_error) => Err(io::Error::new(
                            copy_error.kind(),
                            format!("{copy_error} (rename also failed: {rename_error})"),
                        )),
                    }
                }
            }
        } else {
            copy_path_recursive(&src, &dest)
        };

        match result {
            Err(err) => self.say(format!("Paste failed: {err}")),
            Ok(()) => {
                if self.file_clipboard_cut {
                    self.file_clipboard = None;
                    self.file_clipboard_cut = false;
                }
                self.say(format!(
                    "Pasted: {}",
                    dest.file_name().unwrap_or_default().to_string_lossy()
                ));
                self.dired_refresh();
            }
        }
    }

    pub fn create_file(&mut self, name: &str) {
        let p = self.norm_path(name);
        if let Err(e) = std::fs::File::create(&p) {
            self.say(format!("Create failed: {e}"));
        } else {
            self.say(format!(
                "Created: {}",
                p.file_name().unwrap_or_default().to_string_lossy()
            ));
            self.dired_refresh();
        }
    }

    pub fn delete_file(&mut self, path: PathBuf) {
        if !path_exists(path.as_path()) {
            self.say(format!(
                "Delete failed: {} no longer exists",
                path.display()
            ));
            return;
        }
        match remove_path_recursive(&path) {
            Err(err) => self.say(format!("Delete failed: {err}")),
            Ok(()) => {
                self.say(format!(
                    "Deleted: {}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ));
                if self.file_clipboard.as_deref() == Some(path.as_path()) {
                    self.file_clipboard = None;
                    self.file_clipboard_cut = false;
                }
                self.dired_refresh();
            }
        }
    }

    /// Return the directory represented by the active Dired buffer.
    pub fn dired_current_dir(&self) -> Option<PathBuf> {
        if self.buf().kind == BufKind::Dired {
            self.buf().path.clone()
        } else {
            None
        }
    }

    /// Refresh the current listing while keeping the selected entry if possible.
    pub fn dired_refresh(&mut self) {
        if self.project_tree_open {
            let selected = self.project_tree_selected_path();
            self.refresh_project_tree(selected.as_deref());
        }
        if self.buf().kind != BufKind::Dired {
            return;
        }
        let dir = self.dired_current_dir();
        let selected = self
            .buf()
            .meta
            .get(self.buf().cursor.line)
            .and_then(|meta| {
                if let LineMeta::Path(path) = meta {
                    Some(path.clone())
                } else {
                    None
                }
            });
        if let Some(dir) = dir {
            self.open_dir_at(&dir, selected.as_deref());
        } else {
            self.say("Dired: current directory is unavailable");
        }
    }

    fn save_buffer_at(
        &mut self,
        index: usize,
        path: Option<PathBuf>,
    ) -> Result<(usize, PathBuf, Option<String>), String> {
        let target = path.clone().or_else(|| self.bufs[index].path.clone());
        let mut format_warning = None;
        if self.bufs[index].kind == BufKind::File {
            match crate::formatting::format_on_save_enabled() {
                Ok(true) => {
                    if let Some(target) = target {
                        match crate::formatting::format_for_save(&target, &self.bufs[index].text())
                        {
                            Ok(Some(formatted)) => {
                                let output = formatted.text.replace("\r\n", "\n");
                                let body = output.strip_suffix('\n').unwrap_or(&output);
                                let buffer = &mut self.bufs[index];
                                let existing = buffer.text();
                                let existing_body =
                                    existing.strip_suffix('\n').unwrap_or(&existing);
                                if body != existing_body {
                                    let cursor = buffer.cursor;
                                    let mark = buffer.mark;
                                    buffer.replace(Pos::default(), buffer.end(), body);
                                    buffer.cursor = buffer.clamp(cursor);
                                    buffer.mark = mark.map(|position| buffer.clamp(position));
                                }
                            }
                            Ok(None) => {}
                            Err(error) => {
                                format_warning = Some(format!(
                                    "formatting skipped; saved without formatting ({error})"
                                ));
                            }
                        }
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    format_warning = Some(format!(
                        "formatting preference unreadable; saved without formatting ({error})"
                    ));
                }
            }
        }

        let buffer = &mut self.bufs[index];
        buffer
            .save(path.as_deref())
            .map_err(|error| error.to_string())?;
        let line_count = buffer.line_count();
        let path = buffer.path.clone().unwrap_or_default();
        buffer.git_marks_version = u64::MAX;
        Ok((line_count, path, format_warning))
    }

    pub fn save_current(&mut self, path: Option<PathBuf>) {
        match self.save_buffer_at(self.cur, path) {
            Ok((line_count, path, format_warning)) => {
                self.lsp_did_save();
                let message = format!("Wrote {} ({line_count} lines)", path.display());
                self.say(match format_warning {
                    Some(warning) => format!("{message}; {warning}"),
                    None => message,
                });
                self.refresh_git_info();
            }
            Err(error) => self.say(format!("Save failed: {error}")),
        }
    }

    pub fn reload_buffer(&mut self, idx: usize) {
        let Some(p) = self.bufs[idx].path.clone() else {
            return;
        };
        match std::fs::read(&p) {
            Ok(bytes) => {
                let b = &mut self.bufs[idx];
                b.set_text(&String::from_utf8_lossy(&bytes));
                if let Ok(metadata) = std::fs::metadata(&p) {
                    b.mtime = metadata.modified().ok();
                    b.file_size = Some(metadata.len());
                }
                b.git_marks_version = u64::MAX;
            }
            Err(_) => {} // file vanished: keep contents
        }
    }

    /// Reload unmodified buffers whose file changed on disk (after pull/checkout/external edits).
    pub fn revert_unmodified(&mut self) -> usize {
        let mut n = 0;
        for i in 0..self.bufs.len() {
            let b = &self.bufs[i];
            if b.kind != BufKind::File || b.modified {
                continue;
            }
            let Some(p) = &b.path else { continue };
            let metadata = std::fs::metadata(p);
            let changed = metadata.as_ref().is_ok_and(|metadata| {
                Some(metadata.len()) != b.file_size || metadata.modified().ok() != b.mtime
            });
            if changed {
                self.reload_buffer(i);
                n += 1;
            }
        }
        n
    }

    // ------------------------------------------------------------- scroll
    pub fn gutter(&self) -> (usize, usize) {
        let b = self.buf();
        let marks = if b.kind == BufKind::File && b.git_tracked {
            1
        } else {
            0
        };
        let ln = if (self.line_numbers || self.relative_line_numbers) && b.kind != BufKind::Dired {
            b.line_count().to_string().len() + 1
        } else {
            0
        };
        (marks, ln)
    }

    pub fn fix_scroll(&mut self) {
        let h = self.text_h.max(1);
        let (g1, g2) = self.gutter();
        let avail = self.text_w.saturating_sub(g1 + g2).max(1);
        let b = &mut self.bufs[self.cur];
        let l = b.cursor.line;
        if self.wrap {
            if l < b.top {
                b.top = l;
                b.left = 0;
            }

            let top_text = b.line_text(b.top).unwrap_or_default();
            let top_segment = wrap_segments(&top_text, b.tab_width, avail)
                .iter()
                .position(|(start, _)| *start == b.left)
                .unwrap_or(0);
            let mut cursor_row = if l == b.top {
                0
            } else {
                wrap_segments(&top_text, b.tab_width, avail)
                    .len()
                    .saturating_sub(top_segment)
            };
            for line in b.top + 1..l {
                if cursor_row >= h {
                    break;
                }
                let line_text = b.line_text(line).unwrap_or_default();
                cursor_row += wrap_segments(&line_text, b.tab_width, avail).len();
            }
            let cursor_text = b.line_text(l).unwrap_or_default();
            let cursor_segments = wrap_segments(&cursor_text, b.tab_width, avail);
            let display_column = display_col(&cursor_text, b.cursor.col, b.tab_width);
            let cursor_segment = cursor_segments
                .iter()
                .position(|(start, end)| display_column >= *start && display_column < *end)
                .or_else(|| {
                    cursor_segments
                        .iter()
                        .position(|(start, end)| display_column == *start && *start == *end)
                })
                .unwrap_or(cursor_segments.len().saturating_sub(1));
            if l == b.top {
                cursor_row += cursor_segment.saturating_sub(top_segment);
            } else if cursor_row < h {
                cursor_row += cursor_segment;
            }

            if cursor_row >= h {
                b.top = l;
                b.left = 0;
                if cursor_segment >= h {
                    b.left = cursor_segments[cursor_segment + 1 - h].0;
                }
            }
            b.top = b.top.min(b.line_count() - 1);
            return;
        }

        if l < b.top {
            b.top = if b.top - l == 1 {
                l
            } else {
                l.saturating_sub(h / 2)
            };
        } else if l >= b.top + h {
            b.top = if l + 1 - (b.top + h) == 1 {
                l + 1 - h
            } else {
                l.saturating_sub(h / 2)
            };
        }
        b.top = b.top.min(b.line_count() - 1);
        let line_text = b.line_text(l).unwrap_or_default();
        let d = display_col(&line_text, b.cursor.col, b.tab_width);
        if d < b.left || d >= b.left + avail {
            b.left = d.saturating_sub(avail / 2);
            if d < avail.saturating_sub(1) {
                b.left = 0;
            }
        }
    }

    // ---------------------------------------------------------- git glue
    pub fn repo_here(&self) -> Option<git2::Repository> {
        if let Some(root) = self.active_workspace_root() {
            return git::open(root);
        }
        let b = self.buf();
        if b.kind == BufKind::File {
            if let Some(p) = b.path.as_ref().and_then(|p| p.parent()) {
                if let Some(r) = git::open(p) {
                    return Some(r);
                }
            }
        }
        if let Some(root) = &self.proj_root {
            if let Some(r) = git::open(root) {
                return Some(r);
            }
        }
        git::open(&self.cwd)
    }

    fn active_workspace_root(&self) -> Option<&Path> {
        self.windows
            .iter()
            .find(|window| window.id == self.active_win_id)
            .and_then(|window| window.workspace_root.as_deref())
    }

    fn active_search_root(&self) -> Option<&Path> {
        self.windows
            .iter()
            .find(|window| window.id == self.active_win_id)
            .and_then(|window| window.search_root.as_deref())
    }

    pub fn workspace_root(&self) -> PathBuf {
        self.active_workspace_root()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.cwd.clone())
    }

    pub fn refresh_git_info(&mut self) {
        #[cfg(test)]
        {
            self.git = self.repo_here().map(|r| git::info(&r));
            self.git_stamp = Instant::now();
            return;
        }
        #[cfg(not(test))]
        {
            if self.git_info_rx.is_some() {
                return;
            }
            let Some(repo) = self.repo_here() else {
                self.git = None;
                self.git_stamp = Instant::now();
                return;
            };
            let Some(root) = repo.workdir().map(Path::to_path_buf) else {
                self.git = None;
                self.git_stamp = Instant::now();
                return;
            };
            let (sender, receiver) = mpsc::channel();
            self.git_info_rx = Some(receiver);
            self.git_stamp = Instant::now();
            if std::thread::Builder::new()
                .name("ow-git-info".into())
                .spawn(move || {
                    let info = match git2::Repository::open(root) {
                        Ok(repo) => Some(git::info(&repo)),
                        Err(_) => None,
                    };
                    let _ = sender.send(info);
                })
                .is_err()
            {
                self.git_info_rx = None;
                self.git = None;
                self.git_stamp = Instant::now();
            }
        }
    }

    pub fn refresh_marks(&mut self) {
        if self.git_marks_rx.is_some() {
            return;
        }
        let (_buffer_index, path, text, n, version) = {
            let b = self.buf();
            if b.kind != BufKind::File {
                return;
            }
            let Some(p) = b.path.clone() else { return };
            (self.cur, p, b.text(), b.line_count(), b.version)
        };
        let Some(repo) = self.repo_here() else { return };
        let Some(rel) = git::rel_path(&repo, &path) else {
            return;
        };
        #[cfg(test)]
        {
            let marks = git::line_marks(&repo, &rel, text.as_bytes(), n);
            let b = self.buf_mut();
            b.git_tracked = marks.is_some();
            b.git_marks = marks.unwrap_or_default();
            b.git_marks_version = version;
            self.git_marks_stamp = Instant::now();
            return;
        }
        #[cfg(not(test))]
        {
            let Some(root) = repo.workdir().map(Path::to_path_buf) else {
                return;
            };
            let (sender, receiver) = mpsc::channel();
            self.git_marks_rx = Some(receiver);
            self.git_marks_stamp = Instant::now();
            if std::thread::Builder::new()
                .name("ow-git-marks".into())
                .spawn(move || {
                    let marks = git2::Repository::open(root)
                        .ok()
                        .and_then(|repo| git::line_marks(&repo, &rel, text.as_bytes(), n));
                    let _ = sender.send((_buffer_index, version, marks));
                })
                .is_err()
            {
                self.git_marks_rx = None;
            }
        }
    }

    fn poll_git_info(&mut self) -> bool {
        let result = match self.git_info_rx.as_ref().map(Receiver::try_recv) {
            Some(Ok(info)) => Some(info),
            Some(Err(TryRecvError::Disconnected)) => Some(None),
            Some(Err(TryRecvError::Empty)) | None => None,
        };
        let Some(info) = result else {
            return false;
        };
        self.git_info_rx = None;
        self.git = info;
        self.git_stamp = Instant::now();
        true
    }

    fn poll_git_marks(&mut self) -> bool {
        let result = match self.git_marks_rx.as_ref().map(Receiver::try_recv) {
            Some(Ok(result)) => Some(result),
            Some(Err(TryRecvError::Disconnected)) => None,
            Some(Err(TryRecvError::Empty)) | None => return false,
        };
        self.git_marks_rx = None;
        let Some((buffer_index, version, marks)) = result else {
            return false;
        };
        let Some(buffer) = self.bufs.get_mut(buffer_index) else {
            return false;
        };
        if buffer.version != version {
            return false;
        }
        buffer.git_tracked = marks.is_some();
        buffer.git_marks = marks.unwrap_or_default();
        buffer.git_marks_version = version;
        true
    }

    fn poll_run(&mut self) -> bool {
        let mut redraw = false;
        loop {
            let event = match self.run_rx.as_ref().map(Receiver::try_recv) {
                Some(Ok(event)) => event,
                Some(Err(TryRecvError::Empty)) | None => break,
                Some(Err(TryRecvError::Disconnected)) => {
                    self.finish_current_run(
                        Err("command process ended unexpectedly".to_string()),
                        false,
                    );
                    return true;
                }
            };
            match event {
                RunEvent::Output(line) => {
                    self.append_run_output(line);
                    redraw = true;
                }
                RunEvent::Finished(result, stopped) => {
                    self.finish_current_run(result, stopped);
                    return true;
                }
            }
        }
        redraw
    }

    fn append_run_output(&mut self, line: String) {
        let root = self.run_dir.clone().unwrap_or_else(|| self.cwd.clone());
        let meta = command_location(&line, &root);
        self.run_output.push(line.clone());
        let Some(index) = self
            .bufs
            .iter()
            .position(|buffer| buffer.kind == BufKind::Run)
        else {
            return;
        };
        let buffer = &mut self.bufs[index];
        buffer.append_line(line);
        buffer.meta.push(meta);
        let cursor = Pos::new(buffer.line_count().saturating_sub(1), 0);
        buffer.cursor = cursor;
        for window in self
            .windows
            .iter_mut()
            .filter(|window| window.buf_idx == index)
        {
            window.cursor = cursor;
        }
    }

    fn finish_current_run(&mut self, result: Result<ExitStatus, String>, stopped: bool) {
        self.run_rx = None;
        self.run_stop_tx = None;
        self.run_stopping = false;
        let root = self.run_dir.take().unwrap_or_else(|| self.cwd.clone());
        let command = self.run_command.clone();
        let output = std::mem::take(&mut self.run_output);
        let elapsed = self
            .run_started
            .take()
            .map(|start| start.elapsed())
            .unwrap_or_default();
        self.finish_run(result, &output, &root, &command, elapsed, stopped);
    }

    fn update_run_elapsed(&mut self) -> bool {
        let Some(started) = self.run_started else {
            return false;
        };
        let elapsed_tenths = (started.elapsed().as_millis() / 100) as u64;
        if elapsed_tenths == self.run_elapsed_tenths {
            return false;
        }
        self.run_elapsed_tenths = elapsed_tenths;

        let Some(index) = self
            .bufs
            .iter()
            .position(|buffer| buffer.kind == BufKind::Run)
        else {
            return false;
        };
        if self.bufs[index].line_count() > 2 {
            self.bufs[index].replace_line(
                2,
                format!("Command running... ({:.1}s)", elapsed_tenths as f64 / 10.0),
            );
            true
        } else {
            false
        }
    }

    /// Idle work. Returns true when the screen needs a redraw.
    pub fn tick(&mut self) -> bool {
        let mut redraw = self.poll_run();
        redraw |= self.refresh_buffers_list_if_needed();
        redraw |= self.poll_git_info();
        redraw |= self.poll_git_marks();
        redraw |= self.poll_file_loads();
        redraw |= self.poll_directory_search();
        redraw |= self.poll_ai_completion();
        redraw |= self.poll_sql_query();
        redraw |= self.poll_http_request();
        redraw |= self.poll_sql_schemas();
        redraw |= self.poll_lsp();
        redraw |= self.sync_lsp_document();
        redraw |= self.poll_lsp_install();
        redraw |= self.poll_git_operation();
        redraw |= self.update_git_operation_status();
        redraw |= self.update_run_elapsed();
        let mut terminal_message = None;
        let terminal_exited = if let Some(terminal) = &mut self.terminal {
            let (changed, message) = terminal.update();
            redraw |= changed;
            terminal_message = message;
            match terminal.is_exited() {
                Ok(exited) => exited,
                Err(error) => {
                    terminal_message = Some(format!("Could not check terminal process: {error}"));
                    true
                }
            }
        } else {
            false
        };
        if let Some(message) = terminal_message {
            self.say(message);
        }
        if terminal_exited {
            self.close_terminal();
            redraw = true;
        }
        let b = self.buf();
        if self.git_op_rx.is_none()
            && b.kind == BufKind::File
            && b.path.is_some()
            && b.git_marks_version != b.version
            && self.git_marks_stamp.elapsed() >= Duration::from_millis(150)
        {
            self.refresh_marks();
            redraw = true;
        }
        if self.git_op_rx.is_none() && self.git_stamp.elapsed().as_secs() >= 5 {
            self.refresh_git_info();
            redraw = true;
        }
        if self.disk_stamp.elapsed() >= Duration::from_millis(100) {
            self.disk_stamp = Instant::now();
            if self.revert_unmodified() > 0 {
                if matches!(self.mode, Mode::Normal) {
                    self.say("File changed on disk: buffer reloaded");
                }
                redraw = true;
            }
        }
        redraw
    }

    fn poll_directory_search(&mut self) -> bool {
        let is_picker = matches!(
            &self.mode,
            Mode::Prompt(prompt)
                if matches!(&prompt.kind, PKind::SelectDirectory | PKind::WorkspaceDirectory)
        );
        if !is_picker {
            self.directory_search = None;
            return false;
        }

        let Some(search) = self.directory_search.as_ref() else {
            return false;
        };
        let mut events = Vec::new();
        let mut finished = false;
        for _ in 0..4 {
            match search.receiver.try_recv() {
                Ok(event) => {
                    if matches!(event, DirectorySearchEvent::Finished(_)) {
                        finished = true;
                    }
                    events.push(event);
                    if finished {
                        break;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    events.push(DirectorySearchEvent::Finished(Err(
                        "directory search stopped unexpectedly".to_string(),
                    )));
                    break;
                }
            }
        }

        let mut paths = Vec::new();
        let mut result = None;
        for event in events {
            match event {
                DirectorySearchEvent::Batch(batch) => paths.extend(batch),
                DirectorySearchEvent::Finished(finished) => result = Some(finished),
            }
        }

        let mut redraw = false;
        if !paths.is_empty() {
            if let Mode::Prompt(prompt) = &mut self.mode {
                let choices = prompt.choices.get_or_insert_with(Vec::new);
                choices.extend(paths.iter().cloned());
                prompt
                    .lower
                    .extend(paths.iter().map(|path| path.to_lowercase()));
                prompt.update();
                redraw = true;
            }
        }
        if let Some(result) = result {
            self.directory_search = None;
            let mut no_directories = false;
            if let Mode::Prompt(prompt) = &mut self.mode {
                if let Some(label) = prompt.label.strip_suffix(" (searching...)") {
                    prompt.label = label.to_string();
                }
                if let Some(choices) = &mut prompt.choices {
                    choices.sort();
                    no_directories = choices.is_empty();
                    prompt.lower = choices.iter().map(|path| path.to_lowercase()).collect();
                    prompt.update();
                }
            }
            match result {
                Ok(()) if no_directories => {
                    self.mode = Mode::Normal;
                    self.say("No directories found");
                }
                Ok(()) => {}
                Err(error) => self.say(format!("Directory search failed: {error}")),
            }
            redraw = true;
        }
        redraw
    }

    fn poll_file_loads(&mut self) -> bool {
        let mut redraw = false;
        let mut pending = Vec::new();
        let mut completed = Vec::new();
        for load in self.pending_loads.drain(..) {
            match load.receiver.try_recv() {
                Ok(result) => completed.push((load.buffer_index, load.path, result)),
                Err(TryRecvError::Empty) => pending.push(load),
                Err(TryRecvError::Disconnected) => completed.push((
                    load.buffer_index,
                    load.path,
                    Err("file loader stopped unexpectedly".to_string()),
                )),
            }
        }
        self.pending_loads = pending;
        for (index, path, result) in completed {
            let Some(buffer) = self.bufs.get_mut(index) else {
                continue;
            };
            match result {
                Ok(loaded) => {
                    *buffer = loaded;
                    if self.cur == index {
                        self.say(format!("Loaded {}", path.display()));
                    }
                }
                Err(error) => {
                    buffer.read_only = false;
                    if self.cur == index {
                        self.say(format!("Could not load {}: {error}", path.display()));
                    }
                }
            }
            redraw = true;
        }
        redraw
    }

    // ---------------------------------------------------------- key input
    pub fn on_key(&mut self, ev: KeyEvent) {
        if self.git_op_rx.is_some() {
            return;
        }
        let Some(key) = keys::parse(&ev) else { return };
        self.lsp_float = None;
        let key_name = key.name.clone();
        if self.buf().kind == BufKind::Terminal {
            if self.terminal_ctrl_x_pending {
                self.terminal_ctrl_x_pending = false;
                match key.name.as_str() {
                    "0" => {
                        self.close_terminal();
                        return;
                    }
                    "o" => {
                        self.switch_terminal_focus();
                        return;
                    }
                    _ => {
                        if let Some(terminal) = &mut self.terminal {
                            if let Err(error) = terminal.write(&[0x18]) {
                                self.say(format!("Could not write to terminal: {error}"));
                                return;
                            }
                        }
                    }
                }
            } else if key.name == "C-x" {
                self.terminal_ctrl_x_pending = true;
                return;
            }
            if let Some(terminal) = &mut self.terminal {
                if let Err(error) = terminal.send_key(&key) {
                    self.say(format!("Could not write to terminal: {error}"));
                }
            }
            return;
        }
        if self.merge_resolution.is_some() && self.merge_resolution_key(&key.name) {
            return;
        }
        if matches!(self.mode, Mode::Normal)
            && matches!(key_name.as_str(), "M-RET" | "C-M-RET" | "C-RET")
            && (self.buf().sql_server.is_some() || self.buf().http_request)
        {
            self.execute_sql_query();
            return;
        }
        if self.completion.preview.is_some()
            && !matches!(key.name.as_str(), "TAB" | "S-TAB" | "RET" | "ESC" | "C-[")
        {
            self.completion.clear();
        }
        if matches!(self.mode, Mode::Normal)
            && self.project_tree_open
            && self.project_tree_focused
            && self.handle_project_tree_key(&key)
        {
            return;
        }
        let mode = std::mem::replace(&mut self.mode, Mode::Normal);
        match mode {
            Mode::Normal => {
                if matches!(key.name.as_str(), "ESC" | "C-[") {
                    if self.vim_mode == VimMode::Insert && self.buf().kind != BufKind::Dired {
                        self.handle_vim_key(key);
                    }
                    self.cancel_key_sequences();
                } else if !self.pending.is_empty() {
                    self.normal_key(key);
                } else if self.special_key(&key.name) {
                    // Handled by special buffer (git status, log, diff, etc.)
                } else if self.vim_mode == VimMode::Normal && self.handle_vim_page_key(&key.name) {
                    // Ctrl-B / Ctrl-D are Vim page motions, not Emacs cursor/edit commands.
                } else if self.vim_mode == VimMode::Insert && is_emacs_motion_key(&key.name) {
                    self.normal_key(key);
                } else if !self.handle_vim_key(key.clone()) && !is_emacs_motion_key(&key.name) {
                    self.normal_key(key);
                }
            }
            Mode::Prompt(p) => self.prompt_key(p, key),
            Mode::ISearch(s) => self.isearch_key(s, key),
            Mode::QReplace(q) => self.qr_key(q, key),
            Mode::YesNo(y) => self.yesno_key(y, key),
            Mode::CommitEditor(commit) => self.commit_editor_key(commit, key),
        }
        if matches!(self.mode, Mode::Normal) && self.vim_mode == VimMode::Insert {
            self.update_completion();
        } else {
            self.completion.clear();
        }
        if !matches!(key_name.as_str(), "TAB" | "S-TAB") {
            self.schedule_ai_completion();
        }
    }

    fn cycle_completion(&mut self, forward: bool) {
        let len = self.completion.items.len();
        if len == 0 {
            return;
        }
        if self.completion.preview.is_some() {
            self.completion.selected = if forward {
                (self.completion.selected + 1) % len
            } else {
                (self.completion.selected + len - 1) % len
            };
        }
        self.preview_completion();
    }

    fn preview_completion(&mut self) {
        if let (Some(original), Some((start, end))) =
            (self.completion.original.clone(), self.completion.range)
        {
            let original_cursor = self.completion.original_cursor;
            let original_range = self.completion.original_range;
            let buffer = self.buf_mut();
            buffer.replace(start, end, &original);
            if let Some(cursor) = original_cursor {
                buffer.cursor = cursor;
            }
            self.completion.range = original_range;
        }
        let Some((mut start, mut end)) = self.completion.range else {
            return;
        };
        let Some(candidate) = self.completion.items.get(self.completion.selected).cloned() else {
            return;
        };
        let replacement = self
            .completion
            .lsp_items
            .get(&candidate)
            .and_then(|item| {
                if let Some(range) = item.pointer("/textEdit/range")
                    && let Some((edit_start, edit_end)) = lsp_range_positions(self.buf(), range)
                {
                    start = edit_start;
                    end = edit_end;
                } else if let Some(range) = item.pointer("/textEdit/replace")
                    && let Some((edit_start, edit_end)) = lsp_range_positions(self.buf(), range)
                {
                    start = edit_start;
                    end = edit_end;
                }
                item.pointer("/textEdit/newText")
                    .or_else(|| {
                        item.get("insertText").filter(|_| {
                            item.get("insertTextFormat")
                                .and_then(serde_json::Value::as_u64)
                                != Some(2)
                        })
                    })
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| candidate.clone());
        if self.completion.original.is_none() {
            let original_cursor = self.buf().cursor;
            let original = self.buf().text_in(start, end);
            self.completion.original = Some(original);
            self.completion.original_range = Some((start, end));
            self.completion.original_cursor = Some(original_cursor);
        }
        let buffer = self.buf_mut();
        buffer.delete(start, end);
        let preview_end = buffer.insert(start, &replacement);
        buffer.cursor = preview_end;
        self.completion.range = Some((start, preview_end));
        self.completion.preview = Some(replacement);
    }

    fn update_completion(&mut self) {
        if self.completion.preview.is_some() {
            return;
        }
        let buffer = self.buf();
        if buffer.kind != BufKind::File || !self.vim_multi_cursors.is_empty() {
            self.completion.clear();
            return;
        }
        let cursor = buffer.cursor;
        let Some(line) = buffer.line_text(cursor.line) else {
            self.completion.clear();
            return;
        };
        let chars: Vec<char> = line.chars().collect();
        let mut start = cursor.col.min(chars.len());
        while start > 0 && is_word(chars[start - 1]) {
            start -= 1;
        }
        let mut end = cursor.col.min(chars.len());
        while end < chars.len() && is_word(chars[end]) {
            end += 1;
        }
        let prefix: String = chars[start..cursor.col.min(chars.len())].iter().collect();
        if prefix.chars().count() < 2 {
            self.completion.clear();
            return;
        }
        let range = (Pos::new(cursor.line, start), Pos::new(cursor.line, end));
        let keep_selection =
            self.completion.prefix == prefix && self.completion.range == Some(range);
        let previous_selection = self.completion.selected;
        let current_language = self.buf().hl.name.clone();

        self.refresh_project_completion_words();
        let mut scores: HashMap<String, i32> = self
            .completion_project_words
            .iter()
            .filter(|(word, _)| word.starts_with(&prefix) && word.as_str() != prefix.as_str())
            .map(|(word, count)| (word.clone(), 10 + (*count).min(10) as i32))
            .collect();

        if let Some(server_id) = self.buf().sql_server.as_deref() {
            if let Some(tables) = self.sql_schema_tables.get(server_id) {
                for table in tables {
                    if table.starts_with(&prefix) && table != &prefix {
                        scores
                            .entry(table.clone())
                            .and_modify(|score| *score = (*score).max(500))
                            .or_insert(500);
                    }
                }
            }
        }

        for word in crate::langs::completion_words(&self.buf().hl.name) {
            let matches_prefix = if current_language.eq_ignore_ascii_case("SQL") {
                word.to_ascii_lowercase()
                    .starts_with(&prefix.to_ascii_lowercase())
            } else {
                word.starts_with(&prefix)
            };
            if matches_prefix && word != prefix.as_str() {
                scores.entry(word.to_string()).or_insert(100);
            }
        }

        for (index, candidate_buffer) in self.bufs.iter().enumerate() {
            if candidate_buffer.kind != BufKind::File
                || !candidate_buffer
                    .hl
                    .name
                    .eq_ignore_ascii_case(&current_language)
            {
                continue;
            }
            let base_score = if index == self.cur { 1_000 } else { 300 };
            let from = if index == self.cur {
                cursor.line.saturating_sub(500)
            } else {
                0
            };
            let to = if index == self.cur {
                (cursor.line + 501).min(candidate_buffer.line_count())
            } else {
                candidate_buffer.line_count().min(2_000)
            };
            let text = (from..to)
                .filter_map(|line| candidate_buffer.line_text(line))
                .collect::<Vec<_>>()
                .join("\n");
            let mut found = HashMap::<String, usize>::new();
            collect_completion_words(&text, &mut found);
            for (word, count) in found {
                if word.starts_with(&prefix) && word != prefix {
                    let score = base_score + count.min(20) as i32;
                    scores
                        .entry(word)
                        .and_modify(|existing| *existing = (*existing).max(score))
                        .or_insert(score);
                }
            }
        }

        let mut items: Vec<(String, i32)> = scores.into_iter().collect();
        items.sort_by(|(a, score_a), (b, score_b)| {
            score_b
                .cmp(score_a)
                .then(a.len().cmp(&b.len()))
                .then(a.cmp(b))
        });
        self.completion.items = items.into_iter().take(5).map(|(word, _)| word).collect();
        self.completion.selected = if keep_selection {
            previous_selection.min(self.completion.items.len().saturating_sub(1))
        } else {
            0
        };
        self.completion.range = Some(range);
        self.completion.prefix = prefix;
        self.completion.lsp_items.clear();
        self.lsp_request_completion();
    }

    fn refresh_project_completion_words(&mut self) {
        let language = self.buf().hl.name.clone();
        let repo = self.repo_here();
        let root = self
            .active_workspace_root()
            .map(Path::to_path_buf)
            .or_else(|| self.proj_root.clone())
            .or_else(|| repo.as_ref().and_then(git::workdir))
            .unwrap_or_else(|| self.workspace_root());
        let fresh = self.completion_project_root.as_ref() == Some(&root)
            && self.completion_project_language == language
            && self
                .completion_project_stamp
                .is_some_and(|stamp| stamp.elapsed() < Duration::from_secs(10));
        if fresh {
            return;
        }

        let files = repo
            .as_ref()
            .map(git::project_files)
            .unwrap_or_else(|| git::walk_files(&root, 5_000));
        let mut words = HashMap::new();
        let mut bytes_read = 0usize;
        for relative_path in files
            .iter()
            .filter(|path| is_completion_source_for(path, &language))
            .take(1_000)
        {
            let path = root.join(relative_path);
            let Ok(metadata) = std::fs::metadata(&path) else {
                continue;
            };
            let size = metadata.len() as usize;
            if size > 256 * 1024 || bytes_read + size > 8 * 1024 * 1024 {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            bytes_read += text.len();
            collect_completion_words(&text, &mut words);
        }
        self.completion_project_root = Some(root);
        self.completion_project_stamp = Some(Instant::now());
        self.completion_project_language = language;
        self.completion_project_words = words;
    }

    fn handle_project_tree_key(&mut self, key: &Key) -> bool {
        let name = key.name.as_str();
        if !self.pending.is_empty()
            || self.vim_pending.starts_with("SPC")
            || name == "SPC"
            || name == "C-g"
            || name.starts_with("M-")
            || name.starts_with("C-x")
        {
            return false;
        }

        if self
            .project_tree
            .as_ref()
            .is_some_and(|tree| tree.pending == "g")
        {
            if let Some(tree) = self.project_tree.as_mut() {
                tree.pending.clear();
                if name == "g" {
                    tree.cursor = 0;
                    self.fix_project_tree_scroll();
                }
            }
            return true;
        }

        match name {
            "j" | "<down>" | "n" => self.move_project_tree_cursor(1),
            "k" | "<up>" => self.move_project_tree_cursor(-1),
            "G" => {
                if let Some(tree) = self.project_tree.as_mut() {
                    tree.cursor = tree.entries.len().saturating_sub(1);
                }
                self.fix_project_tree_scroll();
            }
            "g" => {
                if let Some(tree) = self.project_tree.as_mut() {
                    tree.pending = "g".to_string();
                }
            }
            "C-f" | "C-d" => {
                let amount = self.screen_h.saturating_sub(2).max(1) as isize;
                self.move_project_tree_cursor(amount);
            }
            "C-b" | "C-u" => {
                let amount = self.screen_h.saturating_sub(2).max(1) as isize;
                self.move_project_tree_cursor(-amount);
            }
            "RET" | "l" | "<right>" => self.visit_project_tree_entry(),
            "h" | "<left>" => {
                if let Some(entry) = self
                    .project_tree
                    .as_ref()
                    .and_then(|tree| tree.entries.get(tree.cursor))
                    .cloned()
                {
                    if entry.is_dir && entry.expanded {
                        self.toggle_project_tree_directory(&entry.path);
                    } else if let Some(parent) = entry.path.parent()
                        && let Some(tree) = self.project_tree.as_mut()
                        && let Some(index) =
                            tree.entries.iter().position(|item| item.path == parent)
                    {
                        tree.cursor = index;
                        self.fix_project_tree_scroll();
                    }
                }
            }
            "c" | "x" | "d" | "r" => {
                let Some(path) = self.project_tree_selected_path() else {
                    return true;
                };
                let dir = self.project_tree_current_dir().unwrap_or_else(|| {
                    self.project_tree_root().unwrap_or_else(|| self.cwd.clone())
                });
                match name {
                    "c" => self.copy_file(path),
                    "x" => self.cut_file(path),
                    "d" => self.delete_file(path),
                    "r" => {
                        let old_name = path.file_name().unwrap_or_default().to_string_lossy();
                        let label = format!("Rename {old_name} to: ");
                        self.start_prompt(Prompt::new(
                            &label,
                            PKind::DiredRename { dir, source: path },
                            None,
                        ));
                    }
                    _ => {}
                }
            }
            "p" => {
                let dest = self.project_tree_current_dir().unwrap_or_else(|| {
                    self.project_tree_root().unwrap_or_else(|| self.cwd.clone())
                });
                self.paste_file(dest);
            }
            "%" => {
                let dir = self.project_tree_current_dir().unwrap_or_else(|| {
                    self.project_tree_root().unwrap_or_else(|| self.cwd.clone())
                });
                self.start_prompt(Prompt::new(
                    "Create (name or dir/): ",
                    PKind::DiredCreate(dir),
                    None,
                ));
            }
            "R" => self.dired_refresh(),
            "q" => {
                self.project_tree_open = false;
                self.project_tree_focused = false;
            }
            "TAB" => self.project_tree_focused = false,
            _ => return false,
        }
        true
    }

    fn cancel_key_sequences(&mut self) {
        self.pending.clear();
        self.vim_pending.clear();
        self.vim_op = None;
        self.vim_replace_next = false;
        self.vim_replace_mode = false;
        self.vim_multi_cursors.clear();
        self.vim_count = 0;
        self.vim_operator_count = 0;
        self.meta_pending = false;
        self.arg = None;
        self.arg_typing = false;
        self.arg_digits = false;
        self.quote_next = false;
        self.vim_mode = VimMode::Normal;
        self.buf_mut().mark_active = false;
        self.say("Quit");
    }

    /// Handle Vim's page motions before the Emacs command dispatcher.
    /// This keeps the two keybinding systems from assigning different
    /// meanings to the same key in Normal mode.
    fn handle_vim_page_key(&mut self, name: &str) -> bool {
        match name {
            "C-b" => {
                self.vim_goal_col = None;
                self.vim_display_goal_col = None;
                self.vim_scroll_half_page(false);
                true
            }
            "C-u" => {
                self.vim_goal_col = None;
                self.scroll_up();
                true
            }
            "C-d" => {
                self.vim_goal_col = None;
                self.scroll_down();
                true
            }
            _ => false,
        }
    }

    pub fn on_paste(&mut self, s: &str) {
        if self.git_op_rx.is_some() {
            return;
        }
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        if let Mode::CommitEditor(commit) = &mut self.mode {
            commit.text.insert_str(commit.cursor, &s);
            commit.cursor += s.len();
            return;
        }
        if self.buf().kind == BufKind::Terminal {
            if let Some(terminal) = &mut self.terminal {
                if let Err(error) = terminal.paste(&s) {
                    self.say(format!("Could not paste into terminal: {error}"));
                }
            }
            return;
        }
        self.vim_goal_col = None;
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        match &mut self.mode {
            Mode::Prompt(p) => {
                let line = s.lines().next().unwrap_or("");
                let at = p.byte();
                p.input.insert_str(at, line);
                p.cur += line.chars().count();
                p.update();
            }
            Mode::Normal => {
                let b = self.buf_mut();
                b.group += 1;
                let at = b.cursor;
                let e = b.insert(at, &s);
                b.cursor = e;
                if b.ro_attempt {
                    b.ro_attempt = false;
                    self.say("Buffer is read-only");
                }
            }
            _ => {}
        }
        if matches!(self.mode, Mode::Normal) && self.vim_mode == VimMode::Insert {
            self.update_completion();
            self.schedule_ai_completion();
        }
    }

    pub fn on_mouse(&mut self, ev: ratatui::crossterm::event::MouseEvent) {
        use ratatui::crossterm::event::{MouseButton, MouseEventKind};
        use ratatui::layout::Rect;

        if self.git_op_rx.is_some() {
            return;
        }
        self.vim_goal_col = None;
        if self.screen_w == 0 || self.screen_h <= 1 {
            return;
        }

        if ev.kind == MouseEventKind::Up(MouseButton::Left) {
            self.mouse_resize = None;
            return;
        }

        let tree_width = self.project_tree_width();
        if tree_width > 0 && ev.column < tree_width {
            match ev.kind {
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                    if let Some(tree) = self.project_tree.as_mut() {
                        let visible = self.screen_h.saturating_sub(2) as usize;
                        let max_top = tree.entries.len().saturating_sub(visible);
                        tree.top = if ev.kind == MouseEventKind::ScrollUp {
                            tree.top.saturating_sub(3)
                        } else {
                            tree.top.saturating_add(3).min(max_top)
                        };
                    }
                    return;
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    self.project_tree_focused = true;
                    if ev.row == 0 {
                        return;
                    }
                    let Some(tree) = self.project_tree.as_mut() else {
                        return;
                    };
                    let line = tree.top + ev.row.saturating_sub(1) as usize;
                    if line >= tree.entries.len() {
                        return;
                    }
                    tree.cursor = line;
                    let now = Instant::now();
                    let double = matches!(
                        self.last_click,
                        Some((time, window, previous_line))
                            if window == usize::MAX
                                && previous_line == line
                                && now.duration_since(time).as_millis() < 600
                    );
                    if double {
                        self.last_click = None;
                        self.visit_project_tree_entry();
                    } else {
                        self.last_click = Some((now, usize::MAX, line));
                    }
                    return;
                }
                MouseEventKind::Up(MouseButton::Left) => {}
                _ => return,
            }
        }

        let window_x = if tree_width > 0 { tree_width + 1 } else { 0 };
        let win_area = Rect::new(
            window_x,
            0,
            self.screen_w.saturating_sub(window_x),
            self.screen_h.saturating_sub(1),
        );
        let mut win_rects = Vec::new();
        let mut separators = Vec::new();
        self.win_tree
            .compute_rects(win_area, &mut win_rects, &mut separators);

        if ev.kind == MouseEventKind::Drag(MouseButton::Left) {
            if let Some(resize) = &self.mouse_resize {
                let offset = match resize.dir {
                    SplitDir::Vertical => {
                        ev.column.saturating_sub(resize.area.x) as f32
                            / resize.area.width.saturating_sub(1).max(1) as f32
                    }
                    SplitDir::Horizontal => {
                        ev.row.saturating_sub(resize.area.y) as f32
                            / resize.area.height.max(1) as f32
                    }
                };
                self.win_tree.set_ratio_at_path(&resize.path, offset);
                return;
            }
        }

        if ev.kind == MouseEventKind::Down(MouseButton::Left) {
            let mut path = Vec::new();
            if let Some((path, dir, area)) = self
                .win_tree
                .split_at(win_area, ev.column, ev.row, &mut path)
            {
                self.mouse_resize = Some(MouseResize { path, dir, area });
                return;
            }
            self.mouse_resize = None;
        }

        let found = win_rects
            .iter()
            .find(|(_, r)| {
                ev.column >= r.x
                    && ev.column < r.x + r.width
                    && ev.row >= r.y
                    && ev.row < r.y + r.height
            })
            .copied();

        let Some((target_win_id, rect)) = found else {
            return;
        };

        if matches!(
            ev.kind,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) {
            if target_win_id == self.active_win_id && self.buf().kind == BufKind::Image {
                let b = self.buf_mut();
                if ev.kind == MouseEventKind::ScrollUp {
                    b.image_zoom = (b.image_zoom * 1.15).min(20.0);
                } else {
                    b.image_zoom = (b.image_zoom / 1.15).max(1.0);
                    if (b.image_zoom - 1.0).abs() < 0.05 {
                        b.image_zoom = 1.0;
                        b.image_pan_x = 0;
                        b.image_pan_y = 0;
                    }
                }
                return;
            }
            if target_win_id == self.active_win_id {
                for _ in 0..3 {
                    if ev.kind == MouseEventKind::ScrollUp {
                        self.previous_line();
                    } else {
                        self.next_line();
                    }
                }
            } else if let Some(window) = self
                .windows
                .iter_mut()
                .find(|window| window.id == target_win_id)
            {
                let Some(buffer) = self.bufs.get(window.buf_idx) else {
                    return;
                };
                let max_top = buffer
                    .line_count()
                    .saturating_sub((rect.height as usize).saturating_sub(1));
                window.top = if ev.kind == MouseEventKind::ScrollUp {
                    window.top.saturating_sub(3)
                } else {
                    window.top.saturating_add(3).min(max_top)
                };
            }
            return;
        }

        let activates_window = matches!(ev.kind, MouseEventKind::Down(MouseButton::Left));
        if activates_window && self.project_tree_open {
            self.project_tree_focused = false;
        }
        if activates_window && target_win_id != self.active_win_id {
            self.set_active_window(target_win_id);
        }

        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) if self.buf().kind == BufKind::Dired => {
                let text_h = (rect.height as usize).saturating_sub(1);
                let click_rel_y = (ev.row as usize).saturating_sub(rect.y as usize);
                if click_rel_y >= text_h {
                    return;
                }
                let line = self.buf().top + click_rel_y;
                let has_entry = matches!(self.buf().meta.get(line), Some(LineMeta::Path(_)));
                if !has_entry {
                    return;
                }
                self.buf_mut().cursor = Pos::new(line, 2);
                self.buf_mut().mark_active = false;
                let now = Instant::now();
                let double = matches!(
                    self.last_click,
                    Some((t, w, l)) if w == target_win_id && l == line
                        && now.duration_since(t).as_millis() < 600
                );
                if double {
                    self.last_click = None;
                    self.visit_line();
                } else {
                    self.last_click = Some((now, target_win_id, line));
                }
            }
            MouseEventKind::Down(MouseButton::Left)
                if matches!(self.buf().kind, BufKind::Grep | BufKind::Run) =>
            {
                let text_h = (rect.height as usize).saturating_sub(1);
                let click_rel_y = (ev.row as usize).saturating_sub(rect.y as usize);
                if click_rel_y >= text_h {
                    return;
                }
                let line = self.buf().top + click_rel_y;
                if !matches!(self.buf().meta.get(line), Some(LineMeta::Grep { .. })) {
                    return;
                }
                self.buf_mut().cursor = Pos::new(line, 0);
                self.buf_mut().mark_active = false;
                let now = Instant::now();
                let double = matches!(
                    self.last_click,
                    Some((t, w, l)) if w == target_win_id && l == line
                        && now.duration_since(t).as_millis() < 600
                );
                if double {
                    self.last_click = None;
                    self.visit_line();
                } else {
                    self.last_click = Some((now, target_win_id, line));
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.buf().kind == BufKind::Dired => {}
            MouseEventKind::Down(MouseButton::Left) if self.buf().kind == BufKind::Image => {}
            MouseEventKind::Drag(MouseButton::Left) if self.buf().kind == BufKind::Image => {}
            MouseEventKind::Down(MouseButton::Left) => {
                let text_h = (rect.height as usize).saturating_sub(1);
                let click_rel_y = (ev.row as usize).saturating_sub(rect.y as usize);
                if click_rel_y < text_h {
                    let b = self.buf();
                    let top = b.top;
                    let target_line = (top + click_rel_y).min(b.line_count().saturating_sub(1));
                    let gm = if b.kind == BufKind::File && b.git_tracked {
                        1
                    } else {
                        0
                    };
                    let gl = if (self.line_numbers || self.relative_line_numbers)
                        && b.kind != BufKind::Dired
                    {
                        b.line_count().to_string().len() + 1
                    } else {
                        0
                    };
                    let gutter = (gm + gl) as u16;
                    let text_rel_x = ev.column.saturating_sub(rect.x + gutter) as usize;
                    let target_d = b.left + text_rel_x;
                    let line_str = b.line_text(target_line).unwrap_or_default();
                    let target_col = col_from_display(&line_str, target_d, b.tab_width);
                    let new_pos = Pos::new(target_line, target_col);

                    if self.vim_mode == VimMode::Visual
                        || self.vim_mode == VimMode::VisualLine
                        || self.vim_mode == VimMode::VisualBlock
                    {
                        self.buf_mut().cursor = new_pos;
                    } else {
                        self.buf_mut().cursor = new_pos;
                        self.buf_mut().mark_active = false;
                        self.buf_mut().mark = Some(new_pos);
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let text_h = (rect.height as usize).saturating_sub(1);
                let click_rel_y = (ev.row as usize).saturating_sub(rect.y as usize);
                if click_rel_y < text_h {
                    let b = self.buf();
                    let top = b.top;
                    let target_line = (top + click_rel_y).min(b.line_count().saturating_sub(1));
                    let gm = if b.kind == BufKind::File && b.git_tracked {
                        1
                    } else {
                        0
                    };
                    let gl = if (self.line_numbers || self.relative_line_numbers)
                        && b.kind != BufKind::Dired
                    {
                        b.line_count().to_string().len() + 1
                    } else {
                        0
                    };
                    let gutter = (gm + gl) as u16;
                    let text_rel_x = ev.column.saturating_sub(rect.x + gutter) as usize;
                    let target_d = b.left + text_rel_x;
                    let line_str = b.line_text(target_line).unwrap_or_default();
                    let target_col = col_from_display(&line_str, target_d, b.tab_width);
                    let new_pos = Pos::new(target_line, target_col);

                    if self.vim_mode == VimMode::Normal {
                        self.vim_mode = VimMode::Visual;
                        self.say("-- VISUAL --");
                        if self.buf().mark.is_none() {
                            let cur = self.buf().cursor;
                            self.buf_mut().mark = Some(cur);
                        }
                    }
                    self.buf_mut().mark_active = true;
                    self.buf_mut().cursor = new_pos;
                }
            }
            _ => {}
        }
    }

    fn normal_key(&mut self, key: Key) {
        let mut name = key.name.clone();
        let mut ch = key.ch;
        self.msg.clear();
        if matches!(name.as_str(), "ESC" | "C-[") {
            self.cancel_key_sequences();
            return;
        }
        if self.quote_next {
            self.quote_next = false;
            let c = match (name.as_str(), ch) {
                (_, Some(c)) => Some(c),
                ("RET", _) => Some('\n'),
                ("TAB", _) => Some('\t'),
                (n, _) if n.starts_with("C-") && n.len() == 3 => {
                    Some((n.as_bytes()[2] & 0x1f) as char)
                }
                _ => None,
            };
            if let Some(c) = c {
                self.last_char = Some(c);
                self.run("self-insert-command");
            }
            return;
        }
        if self.meta_pending {
            self.meta_pending = false;
            name = keys::meta_of(&name);
            ch = None;
        }
        if name == "C-g" {
            self.pending.clear();
            self.arg = None;
            self.arg_typing = false;
            self.arg_digits = false;
            let b = self.buf_mut();
            b.mark_active = false;
            self.say("Quit");
            return;
        }
        // numeric argument digits after C-u / M-digit
        if let Some(d) = digit_of(&name, self.arg.is_some() && self.arg_typing, ch) {
            let base = if self.arg_digits {
                self.arg.unwrap_or(0)
            } else {
                0
            };
            self.arg = Some((base * 10 + d).min(100_000));
            self.arg_typing = true;
            self.arg_digits = true;
            self.say(format!("C-u {}", self.arg.unwrap_or(0)));
            return;
        }
        if self.pending.is_empty() && self.special_key(&name) {
            return;
        }
        self.pending.push(name.clone());
        let seq = self.pending.join(" ");
        if let Some(cmd) = self.keymap.get(&seq).copied() {
            self.pending.clear();
            self.last_char = ch;
            self.run(cmd);
        } else if self.prefixes.contains(&seq) {
            self.say(format!("{seq} -"));
        } else if self.pending.len() == 1 && ch.is_some() {
            self.pending.clear();
            self.last_char = ch;
            self.run("self-insert-command");
        } else {
            self.pending.clear();
            self.arg = None;
            self.say(format!("{seq} is undefined"));
        }
    }

    pub fn run(&mut self, name: &str) {
        let Some(f) = COMMANDS.iter().find(|c| c.0 == name).map(|c| c.1) else {
            self.say(format!("[No match] {name}"));
            return;
        };
        let n = if name == "universal-argument" {
            1
        } else {
            self.arg.take().unwrap_or(1).clamp(1, 100_000)
        };
        if name != "universal-argument" {
            self.arg_typing = false;
            self.arg_digits = false;
        }
        let is_ins = name == "self-insert-command";
        if !self.buf().is_undo_grouping() && !(is_ins && self.last_cmd == "self-insert-command") {
            self.buf_mut().group += 1;
        }
        if !matches!(
            name,
            "next-line" | "previous-line" | "scroll-up-command" | "scroll-down-command"
        ) {
            self.buf_mut().goal = None;
        }
        self.this_kill = false;
        let was = self.cur;
        if REPEATABLE.contains(&name) {
            for _ in 0..n {
                f(self);
                if self.buf().ro_attempt {
                    break;
                }
            }
        } else {
            f(self);
        }
        let _ = was;
        if self.cur < self.bufs.len() && self.buf().ro_attempt {
            self.buf_mut().ro_attempt = false;
            self.say("Buffer is read-only");
        }
        self.prev_kill = self.this_kill;
        self.last_cmd = name.to_string();
    }

    // ------------------------------------------------------ yes/no, prompt
    fn yesno_key(&mut self, y: YesNo, key: Key) {
        match key.name.as_str() {
            "y" | "Y" | "SPC" => match y.act {
                YAct::Quit => self.quit = true,
                YAct::KillBuf(i) => {
                    if i < self.bufs.len() {
                        self.kill_buffer_idx(i)
                    }
                }
                YAct::Restore(rel) => self.restore_file_now(&rel),
            },
            "n" | "N" | "C-g" | "ESC" => self.say("Cancelled"),
            _ => self.mode = Mode::YesNo(y),
        }
    }

    pub fn start_prompt(&mut self, p: Prompt) {
        self.mode = Mode::Prompt(p);
    }

    fn commit_editor_key(&mut self, mut commit: CommitEditor, key: Key) {
        if matches!(key.name.as_str(), "C-g" | "ESC" | "C-[") {
            self.mode = Mode::Normal;
            commit.submit_pending = false;
            self.say("Commit cancelled");
            return;
        }
        if commit.submit_pending {
            if key.name == "C-c" {
                commit.submit_pending = false;
                let message = commit.text.trim().to_string();
                self.mode = Mode::Normal;
                if message.is_empty() {
                    self.say("Empty commit message: aborted");
                } else {
                    self.git_commit_now(&message, commit.amend);
                }
                return;
            }
            commit.submit_pending = false;
        }
        match key.name.as_str() {
            "C-c" => commit.submit_pending = true,
            "M-RET" => {
                commit.submit_pending = false;
                let message = commit.text.trim().to_string();
                self.mode = Mode::Normal;
                if message.is_empty() {
                    self.say("Empty commit message: aborted");
                } else {
                    self.git_commit_now(&message, commit.amend);
                }
                return;
            }
            "RET" => {
                commit.text.insert(commit.cursor, '\n');
                commit.cursor += 1;
            }
            "DEL" | "<backspace>" => {
                if commit.cursor > 0 {
                    let previous = commit.text[..commit.cursor]
                        .char_indices()
                        .next_back()
                        .map(|(index, _)| index)
                        .unwrap_or(0);
                    commit.text.replace_range(previous..commit.cursor, "");
                    commit.cursor = previous;
                }
            }
            "C-d" | "<delete>" => {
                if commit.cursor < commit.text.len() {
                    let end = commit.text[commit.cursor..]
                        .chars()
                        .next()
                        .map(|character| commit.cursor + character.len_utf8())
                        .unwrap_or(commit.text.len());
                    commit.text.replace_range(commit.cursor..end, "");
                }
            }
            "C-a" | "<home>" => {
                commit.cursor = commit.text[..commit.cursor]
                    .rfind('\n')
                    .map(|index| index + 1)
                    .unwrap_or(0);
            }
            "C-e" | "<end>" => {
                commit.cursor = commit.text[commit.cursor..]
                    .find('\n')
                    .map(|index| commit.cursor + index)
                    .unwrap_or(commit.text.len());
            }
            "C-b" | "<left>" => {
                commit.cursor = commit.text[..commit.cursor]
                    .char_indices()
                    .next_back()
                    .map(|(index, _)| index)
                    .unwrap_or(0)
            }
            "C-f" | "<right>" => {
                commit.cursor = commit.text[commit.cursor..]
                    .chars()
                    .next()
                    .map(|character| commit.cursor + character.len_utf8())
                    .unwrap_or(commit.text.len())
            }
            _ => {
                if let Some(c) = key.ch {
                    commit.text.insert(commit.cursor, c);
                    commit.cursor += c.len_utf8();
                }
            }
        }
        self.mode = Mode::CommitEditor(commit);
    }

    fn prompt_key(&mut self, mut p: Prompt, key: Key) {
        let n = key.name.as_str();
        match n {
            "C-g" | "ESC" => {
                self.say("Quit");
                return;
            }
            "RET" => {
                let value = if p.choices.is_some() && !p.matches.is_empty() {
                    p.matches[p.sel.min(p.matches.len() - 1)].clone()
                } else {
                    p.input.clone()
                };
                self.prompt_done(p.kind, value);
                return;
            }
            "d" if matches!(&p.kind, PKind::QuickFiles) => {
                self.remove_selected_quick_file(&mut p);
            }
            "TAB" => {
                if p.choices.is_some() && !p.matches.is_empty() {
                    p.sel = (p.sel + 1) % p.matches.len();
                } else {
                    self.prompt_complete(&mut p);
                }
            }
            "S-TAB" => {
                if !p.matches.is_empty() {
                    p.sel = (p.sel + p.matches.len() - 1) % p.matches.len();
                }
            }
            "DEL" => {
                if p.cur > 0 {
                    let a = byte_of(&p.input, p.cur - 1);
                    let b = p.byte();
                    p.input.replace_range(a..b, "");
                    p.cur -= 1;
                    p.update();
                }
            }
            "C-d" | "<delete>" => {
                if p.cur < p.input.chars().count() {
                    let a = p.byte();
                    let b = byte_of(&p.input, p.cur + 1);
                    p.input.replace_range(a..b, "");
                    p.update();
                }
            }
            "C-a" | "<home>" => p.cur = 0,
            "C-e" | "<end>" => p.cur = p.input.chars().count(),
            "C-b" | "<left>" => p.cur = p.cur.saturating_sub(1),
            "C-f" | "<right>" => p.cur = (p.cur + 1).min(p.input.chars().count()),
            "C-k" => {
                let a = p.byte();
                p.input.truncate(a);
                p.update();
            }
            "C-u" => {
                p.input.clear();
                p.cur = 0;
                p.update();
            }
            "M-DEL" | "C-w" => {
                let chars: Vec<char> = p.input.chars().collect();
                let mut i = p.cur;
                while i > 0 && chars[i - 1] == ' ' {
                    i -= 1;
                }
                while i > 0 && chars[i - 1] != ' ' && chars[i - 1] != '/' {
                    i -= 1;
                }
                let a = byte_of(&p.input, i);
                let b = p.byte();
                p.input.replace_range(a..b, "");
                p.cur = i;
                p.update();
            }
            "C-y" => {
                if let Some(t) = self.kill_ring.last() {
                    let line = t.lines().next().unwrap_or("").to_string();
                    let at = p.byte();
                    p.input.insert_str(at, &line);
                    p.cur += line.chars().count();
                    p.update();
                }
            }
            "C-n" | "<down>" => {
                if !p.matches.is_empty() {
                    p.sel = (p.sel + 1) % p.matches.len();
                }
            }
            "<up>" => {
                if !p.matches.is_empty() {
                    p.sel = (p.sel + p.matches.len() - 1) % p.matches.len();
                }
            }
            _ => {
                if let Some(c) = key.ch {
                    let at = p.byte();
                    p.input.insert(at, c);
                    p.cur += 1;
                    p.update();
                }
            }
        }
        self.mode = Mode::Prompt(p);
    }

    fn prompt_complete(&mut self, p: &mut Prompt) {
        if matches!(p.kind, PKind::FindFile | PKind::WriteFile) {
            let (dir_part, prefix) = match p.input.rfind('/') {
                Some(i) => (p.input[..=i].to_string(), p.input[i + 1..].to_string()),
                None => (String::new(), p.input.clone()),
            };
            let dir = if dir_part.is_empty() {
                self.cwd.clone()
            } else {
                self.norm_path(&dir_part)
            };
            let mut names: Vec<String> = std::fs::read_dir(&dir)
                .map(|rd| {
                    rd.flatten()
                        .filter_map(|e| {
                            let n = e.file_name().to_string_lossy().to_string();
                            if !n.starts_with(&prefix)
                                || (n.starts_with('.') && !prefix.starts_with('.'))
                            {
                                return None;
                            }
                            Some(if e.path().is_dir() {
                                format!("{n}/")
                            } else {
                                n
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            names.sort();
            if names.is_empty() {
                p.hint = vec!["[No match]".into()];
                return;
            }
            let lcp = common_prefix(&names);
            if lcp.chars().count() > prefix.chars().count() {
                p.input = format!("{dir_part}{lcp}");
                p.cur = p.input.chars().count();
            }
            p.hint = if names.len() == 1 {
                vec!["[Sole completion]".into()]
            } else {
                names
            };
        } else if p.choices.is_some() && !p.matches.is_empty() {
            let m = p.matches[p.sel.min(p.matches.len() - 1)].clone();
            p.input = m;
            p.cur = p.input.chars().count();
            let sel = p.sel;
            p.update();
            p.sel = sel.min(p.matches.len().saturating_sub(1));
            p.sel = 0;
        }
    }

    fn prompt_done(&mut self, kind: PKind, value: String) {
        match kind {
            PKind::FindFile => {
                if value.trim().is_empty() {
                    self.say("Quit");
                } else {
                    self.find_file(value.trim());
                }
            }
            PKind::QuickFiles => {
                if value.trim().is_empty() {
                    self.say("Quit");
                } else {
                    self.find_file(value.trim());
                }
            }
            PKind::WriteFile => {
                if !value.trim().is_empty() {
                    let p = self.norm_path(value.trim());
                    self.save_current(Some(p));
                }
            }
            PKind::Switch => {
                if let Some(i) = self.bufs.iter().position(|b| b.name == value) {
                    self.switch_to(i);
                } else {
                    let p = self.norm_path(&value);
                    if p.is_dir() {
                        self.open_dir(&p);
                    } else if p.exists() {
                        self.find_file(&value);
                    } else {
                        self.say(format!("No such path: {value}"));
                    }
                }
            }
            PKind::SelectDirectory => {
                if let Some(i) = self.bufs.iter().position(|b| b.name == value) {
                    self.switch_to(i);
                    if self.buf().kind == BufKind::Dired {
                        let path = self.buf().path.clone();
                        if let Some(window) = self
                            .windows
                            .iter_mut()
                            .find(|window| window.id == self.active_win_id)
                        {
                            window.search_root = path;
                        }
                    }
                } else {
                    let path = self.norm_path(value.trim());
                    match std::fs::canonicalize(&path) {
                        Ok(path) if path.is_dir() => {
                            self.open_dir(&path);
                            if self.buf().kind == BufKind::Dired
                                && self.buf().path.as_deref() == Some(path.as_path())
                            {
                                if let Some(window) = self
                                    .windows
                                    .iter_mut()
                                    .find(|window| window.id == self.active_win_id)
                                {
                                    window.search_root = Some(path.clone());
                                }
                                self.say(format!("Search base: {}", path.display()));
                            }
                        }
                        _ if path.exists() => self.find_file(value.trim()),
                        _ => self.say(format!("No such path: {value}")),
                    }
                }
            }
            PKind::WorkspaceDirectory => {
                let path = self.norm_path(value.trim());
                match std::fs::canonicalize(&path) {
                    Ok(path) if path.is_dir() => {
                        self.open_dir(&path);
                        if self.buf().kind == BufKind::Dired
                            && self.buf().path.as_deref() == Some(path.as_path())
                        {
                            if let Some(window) = self
                                .windows
                                .iter_mut()
                                .find(|window| window.id == self.active_win_id)
                            {
                                window.workspace_root = Some(path.clone());
                                window.search_root = None;
                            }
                            self.refresh_git_info();
                            self.say(format!("Base directory: {}", path.display()));
                        }
                    }
                    _ => self.say(format!("Not a directory: {}", value.trim())),
                }
            }

            PKind::Kill => {
                if let Some(i) = self.bufs.iter().position(|b| b.name == value) {
                    self.kill_buffer_checked(i);
                } else {
                    self.say(format!("No buffer named {value}"));
                }
            }
            PKind::Command => {
                self.remember_command(value.trim());
                self.run(value.trim());
            }
            PKind::LspServer => self.lsp_server_selected(&value),
            PKind::LspServerAction { server_id } => self.lsp_server_action(&server_id, &value),
            PKind::LspRename {
                path,
                line,
                character,
            } => self.lsp_request_rename(path, line, character, value),
            PKind::LspCodeAction { actions } => {
                if let Some(index) = value
                    .split_once(':')
                    .and_then(|(index, _)| index.parse::<usize>().ok())
                    && let Some(action) = actions.get(index)
                {
                    self.lsp_apply_code_action(action.clone());
                }
            }
            PKind::LspWorkspaceSymbols => {
                if !value.trim().is_empty() {
                    self.lsp_request_workspace_symbols(value);
                } else {
                    self.say("Workspace symbol query is empty");
                }
            }
            PKind::Commit { amend } => self.git_commit_now(value.trim(), amend),
            PKind::Checkout => self.git_checkout_now(value.trim()),
            PKind::Run => self.run_now(&value),
            PKind::ProjFile => self.project_open(&value),
            PKind::ProjGrep => self.project_grep_now(&value),
            PKind::ProjGrepResults { root, entries } => {
                if let Some((_, LineMeta::Grep { path, line, .. }, _)) =
                    entries.iter().find(|(label, _, _)| label == &value)
                {
                    if let Some(grep_index) = self
                        .bufs
                        .iter()
                        .rposition(|buffer| buffer.name == "*grep*" && buffer.kind == BufKind::Grep)
                    {
                        if let Some(result_line) = self.bufs[grep_index].meta.iter().position(|meta| {
                            matches!(meta, LineMeta::Grep { path: result_path, line: result_number, .. }
                                if result_path == path && result_number == line)
                        }) {
                            self.bufs[grep_index].cursor = Pos::new(result_line, 0);
                            self.grep_fresh = false;
                        }
                    }
                    self.visit_file_line(&root.join(path), *line);
                }
            }
            PKind::QrFrom => {
                if value.is_empty() {
                    self.say("Quit");
                } else {
                    let label = format!("Query replace {value} with: ");
                    self.start_prompt(Prompt::new(&label, PKind::QrTo(value), None));
                }
            }
            PKind::QrTo(from) => self.qr_start(from, value),
            PKind::SearchHistory => {
                if !value.is_empty() {
                    self.last_search = value.clone();
                    self.last_search_forward = true;
                    let from = self.buf().cursor;
                    if let Some((a, e)) = self.buf().find_forward(from, &value, true) {
                        self.buf_mut().cursor = a;
                        self.search_highlight = Some((self.cur, a, e));
                    }
                }
            }
            PKind::TabWidth => match value.trim().parse::<usize>() {
                Ok(n) if (1..=16).contains(&n) => {
                    self.buf_mut().tab_width = n;
                    self.say(format!("Tab width {n}"));
                }
                _ => self.say("Invalid width"),
            },
            PKind::SetLang => match Highlighter::by_name(value.trim()) {
                Some(h) => {
                    let name = h.name.clone();
                    let b = self.buf_mut();
                    b.hl = h;
                    self.say(format!("Language: {name}"));
                }
                None => self.say("Unknown language"),
            },
            PKind::SetTheme => match crate::syntax::set_theme(value.trim()) {
                Ok(name) => {
                    for buffer in &mut self.bufs {
                        buffer.hl.refresh_theme();
                    }
                    self.say(format!("Theme set: {name}"));
                }
                Err(error) => self.say(error),
            },
            PKind::AiProvider => self.ai_provider_selected(value.trim()),
            PKind::AiModel => self.ai_model_selected(value.trim()),
            PKind::AiApiKey => self.ai_api_key_entered(&value),
            PKind::SqlDatabase => self.sql_database_selected(value.trim()),
            PKind::HttpToken => self.http_token_entered(&value),
            PKind::DiredCreate(dir) => {
                let input = value.trim();
                if input.is_empty() {
                    self.say("Create cancelled");
                } else {
                    let is_dir = input.ends_with(std::path::MAIN_SEPARATOR) || input.ends_with('/');
                    let name = input.trim_end_matches(&['/', '\\'][..]);
                    if name.is_empty() {
                        self.say("Create failed: invalid name");
                        return;
                    }
                    let path = dir.join(name);
                    let result = if is_dir {
                        std::fs::create_dir_all(&path)
                    } else {
                        std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&path)
                            .map(|_| ())
                    };
                    match result {
                        Ok(()) => {
                            self.say(format!("Created: {}", path.display()));
                            self.dired_refresh();
                        }
                        Err(err) => self.say(format!("Create failed: {err}")),
                    }
                }
            }
            PKind::DiredRename { dir, source } => {
                let input = value.trim();
                if input.is_empty() {
                    self.say("Rename cancelled");
                } else {
                    let destination = dir.join(input);
                    if destination == source {
                        self.say("Rename cancelled: source and destination are identical");
                    } else if path_exists(destination.as_path()) {
                        self.say(format!(
                            "Rename failed: {} already exists",
                            destination.display()
                        ));
                    } else {
                        match std::fs::rename(&source, &destination) {
                            Ok(()) => {
                                self.say(format!("Renamed: {}", destination.display()));
                                self.dired_refresh();
                            }
                            Err(err) => self.say(format!("Rename failed: {err}")),
                        }
                    }
                }
            }
        }
    }

    pub fn kill_buffer_checked(&mut self, i: usize) {
        let b = &self.bufs[i];
        if b.modified && b.kind == BufKind::File {
            let q = format!("Buffer {} modified; kill anyway? (y or n) ", b.name);
            self.mode = Mode::YesNo(YesNo {
                q,
                act: YAct::KillBuf(i),
            });
        } else {
            self.kill_buffer_idx(i);
        }
    }

    // ---------------------------------------------------------- isearch
    pub fn isearch_start(&mut self, forward: bool) {
        self.last_search_forward = forward;
        self.search_highlight = None;
        let origin = self.buf().cursor;
        self.mode = Mode::ISearch(ISearch {
            query: String::new(),
            forward,
            origin,
            matched: None,
            failing: false,
        });
    }

    fn isearch_step(&mut self, s: &mut ISearch, advance: bool) {
        if s.query.is_empty() {
            return;
        }
        let wrap = advance && s.failing;
        let b = &self.bufs[self.cur];
        let from = match (advance, s.matched) {
            (true, _) => b.cursor,
            (false, Some((a, e))) => {
                if s.forward {
                    a
                } else {
                    e
                }
            }
            (false, None) => s.origin,
        };
        let res = if s.forward {
            b.find_forward(from, &s.query, wrap)
        } else {
            b.find_backward(from, &s.query, wrap)
        };
        match res {
            Some((a, e)) => {
                s.matched = Some((a, e));
                s.failing = false;
                self.bufs[self.cur].cursor = if s.forward { e } else { a };
                if wrap {
                    self.say("Wrapped");
                }
            }
            None => s.failing = true,
        }
    }

    fn isearch_key(&mut self, mut s: ISearch, key: Key) {
        match key.name.as_str() {
            "C-g" => {
                self.bufs[self.cur].cursor = s.origin;
                self.search_highlight = None;
                self.say("Quit");
                return;
            }
            "RET" => {
                self.finish_isearch(&s);
                return;
            }
            "ESC" | "C-[" => {
                self.finish_isearch(&s);
                self.search_highlight = None;
                self.normal_key(key);
                return;
            }
            "C-s" | "C-r" => {
                s.forward = key.name == "C-s";
                if s.query.is_empty() {
                    s.query = self.last_search.clone();
                }
                self.isearch_step(&mut s, true);
            }
            "DEL" => {
                s.query.pop();
                s.matched = None;
                s.failing = false;
                self.bufs[self.cur].cursor = s.origin;
                self.isearch_step(&mut s, false);
            }
            "C-w" => {
                let b = &self.bufs[self.cur];
                let e = b.forward_word(b.cursor);
                s.query.push_str(&b.text_in(b.cursor, e));
                self.isearch_step(&mut s, false);
            }
            _ => {
                if let Some(c) = key.ch {
                    s.query.push(c);
                    self.isearch_step(&mut s, false);
                } else {
                    self.finish_isearch(&s);
                    self.normal_key(key);
                    return;
                }
            }
        }
        self.mode = Mode::ISearch(s);
    }

    fn finish_isearch(&mut self, s: &ISearch) {
        self.last_search_forward = s.forward;
        self.search_highlight = if s.failing {
            None
        } else {
            s.matched.map(|(start, end)| (self.cur, start, end))
        };
        if !s.query.is_empty() {
            self.last_search = s.query.clone();
            self.search_history.retain(|q| q != &s.query);
            self.search_history.insert(0, s.query.clone());
            self.search_history.truncate(50);
            let file = ow_config_dir().join("search-history");
            if let Some(parent) = file.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(file, self.search_history.join("\n"));
        }
        let b = self.buf_mut();
        if b.cursor != s.origin {
            b.mark = Some(s.origin);
            b.mark_active = false;
        }
    }

    // ---------------------------------------------------- query-replace
    fn qr_start(&mut self, from: String, to: String) {
        if self.buf().read_only {
            self.say("Buffer is read-only");
            return;
        }
        self.buf_mut().group += 1;
        let q = QReplace {
            from,
            to,
            count: 0,
            cur: None,
        };
        self.qr_next(q);
    }

    fn qr_finish(&mut self, q: QReplace) {
        if q.count > 0 {
            self.buf_mut().end_undo_group();
        }
        self.say(format!(
            "Replaced {} occurrence{}",
            q.count,
            if q.count == 1 { "" } else { "s" }
        ));
    }

    fn qr_next(&mut self, mut q: QReplace) {
        let cur = self.buf().cursor;
        match self.buf().find_forward(cur, &q.from, false) {
            Some((a, e)) => {
                q.cur = Some((a, e));
                self.buf_mut().cursor = e;
                self.mode = Mode::QReplace(q);
            }
            None => self.qr_finish(q),
        }
    }

    fn qr_replace_cur(&mut self, q: &mut QReplace) {
        if let Some((a, e)) = q.cur.take() {
            let b = self.buf_mut();
            if q.count == 0 {
                b.begin_undo_group();
            }
            let end = b.replace(a, e, &q.to);
            b.cursor = end;
            q.count += 1;
        }
    }

    fn qr_key(&mut self, mut q: QReplace, key: Key) {
        match key.name.as_str() {
            "y" | "SPC" => {
                self.qr_replace_cur(&mut q);
                self.qr_next(q);
            }
            "n" | "DEL" => self.qr_next(q),
            "." => {
                self.qr_replace_cur(&mut q);
                self.qr_finish(q);
            }
            "!" => {
                self.qr_replace_cur(&mut q);
                loop {
                    let cur = self.buf().cursor;
                    let Some((a, e)) = self.buf().find_forward(cur, &q.from, false) else {
                        break;
                    };
                    let b = self.buf_mut();
                    let end = b.replace(a, e, &q.to);
                    b.cursor = end;
                    q.count += 1;
                }
                self.qr_finish(q);
            }
            "q" | "RET" | "ESC" | "C-g" => self.qr_finish(q),
            _ => self.mode = Mode::QReplace(q),
        }
    }

    // ------------------------------------------------- special buffers
    fn special_key(&mut self, key: &str) -> bool {
        if !self.vim_pending.is_empty() {
            return false;
        }
        let kind = self.buf().kind;
        if kind == BufKind::File {
            return false;
        }
        if kind == BufKind::Image {
            match key {
                "q" => {
                    crate::image_widget::clear_terminal_graphics();
                    let i = self.cur;
                    self.kill_buffer_idx(i);
                    return true;
                }
                "+" | "=" | "z" | "i" => {
                    let b = self.buf_mut();
                    b.image_zoom = (b.image_zoom * 1.25).min(20.0);
                    b.image_graphic_dirty = true;
                    return true;
                }
                "-" | "_" | "Z" | "o" => {
                    let b = self.buf_mut();
                    b.image_zoom = (b.image_zoom / 1.25).max(1.0);
                    if (b.image_zoom - 1.0).abs() < 0.05 {
                        b.image_zoom = 1.0;
                        b.image_pan_x = 0;
                        b.image_pan_y = 0;
                    }
                    b.image_graphic_dirty = true;
                    return true;
                }
                "0" | "f" => {
                    let b = self.buf_mut();
                    b.image_zoom = 1.0;
                    b.image_pan_x = 0;
                    b.image_pan_y = 0;
                    b.image_graphic_dirty = true;
                    return true;
                }
                "h" | "<left>" => {
                    let b = self.buf_mut();
                    if let Some(img) = &b.image_data {
                        let step = ((img.width() as f32 * 0.06) / b.image_zoom).max(4.0) as i32;
                        b.image_pan_x = b.image_pan_x.saturating_sub(step);
                        b.image_graphic_dirty = true;
                    }
                    return true;
                }
                "l" | "<right>" => {
                    let b = self.buf_mut();
                    if let Some(img) = &b.image_data {
                        let step = ((img.width() as f32 * 0.06) / b.image_zoom).max(4.0) as i32;
                        b.image_pan_x = b.image_pan_x.saturating_add(step);
                        b.image_graphic_dirty = true;
                    }
                    return true;
                }
                "k" | "<up>" => {
                    let b = self.buf_mut();
                    if let Some(img) = &b.image_data {
                        let step = ((img.height() as f32 * 0.06) / b.image_zoom).max(4.0) as i32;
                        b.image_pan_y = b.image_pan_y.saturating_sub(step);
                        b.image_graphic_dirty = true;
                    }
                    return true;
                }
                "j" | "<down>" => {
                    let b = self.buf_mut();
                    if let Some(img) = &b.image_data {
                        let step = ((img.height() as f32 * 0.06) / b.image_zoom).max(4.0) as i32;
                        b.image_pan_y = b.image_pan_y.saturating_add(step);
                        b.image_graphic_dirty = true;
                    }
                    return true;
                }
                "t" | "m" => {
                    let b = self.buf_mut();
                    if b.image_render_mode == ImageRenderMode::Graphic {
                        b.image_render_mode = ImageRenderMode::Quadrants;
                        crate::image_widget::clear_terminal_graphics();
                        self.say("Image mode: Unicode Quadrants");
                    } else {
                        b.image_render_mode = ImageRenderMode::Graphic;
                        b.image_graphic_dirty = true;
                        self.say("Image mode: Terminal Graphics Protocol");
                    }
                    return true;
                }
                _ => return false,
            }
        }
        if kind == BufKind::Run && key == "q" && self.windows.len() > 1 {
            self.delete_window();
            return true;
        }
        match key {
            "q" => {
                let i = self.cur;
                self.kill_buffer_idx(i);
                return true;
            }
            "n" | "p" => {
                if kind == BufKind::Dired {
                    return false;
                }
                let down = key == "n";
                if kind == BufKind::GitDiff {
                    self.diff_hunk_jump(down);
                } else if down {
                    self.next_line();
                } else {
                    self.previous_line();
                }
                return true;
            }
            "RET" | "o" => {
                self.visit_line();
                return true;
            }
            _ => {}
        }
        match (kind, key) {
            (BufKind::GitStatus, "s") => self.status_stage_line(true),
            (BufKind::GitStatus, "u") => self.status_stage_line(false),
            (BufKind::GitStatus, "g") => self.git_status_refresh(),
            (BufKind::GitStatus, "d") => self.status_diff_line(),
            (BufKind::GitStatus, "D") => self.run("git-diff"),
            (BufKind::GitStatus, "c") => self.run("git-commit"),
            (BufKind::GitStatus, "C") => self.run("git-commit-amend"),
            (BufKind::GitStatus, "m") => self.git_commit_prompt_cmd(false),
            (BufKind::GitStatus, "M") => self.git_commit_prompt_cmd(true),
            (BufKind::GitStatus, "l") => self.run("git-log"),
            (BufKind::GitStatus, "P") => self.run("git-push"),
            (BufKind::GitStatus, "F") => self.run("git-pull"),
            (BufKind::GitStatus, "b") => self.run("git-checkout"),
            (BufKind::GitStatus, "x") => self.status_restore_line(),
            (BufKind::GitLog, "g") => self.run("git-log"),
            (BufKind::List, "d") => {
                if let Some(LineMeta::Buf(n)) = self.buf().meta.get(self.buf().cursor.line).cloned()
                {
                    if let Some(i) = self.bufs.iter().position(|b| b.name == n) {
                        self.kill_buffer_checked(i);
                    }
                }
            }
            (BufKind::Dired, "R") => self.dired_refresh(),
            _ => return false,
        }
        true
    }

    fn diff_hunk_jump(&mut self, down: bool) {
        let b = self.buf_mut();
        let n = b.line_count();
        let is_h = |l: &str| l.starts_with("@@") || l.starts_with("diff --git");
        let cur = b.cursor.line;
        let found = if down {
            (cur + 1..n).find(|&i| b.line_text(i).is_some_and(|line| is_h(&line)))
        } else {
            (0..cur)
                .rev()
                .find(|&i| b.line_text(i).is_some_and(|line| is_h(&line)))
        };
        if let Some(i) = found {
            b.cursor = Pos::new(i, 0);
        }
    }

    pub fn visit_line(&mut self) {
        let b = self.buf();
        let Some(meta) = b.meta.get(b.cursor.line).cloned() else {
            return;
        };
        let root = self.proj_root.clone().unwrap_or_else(|| self.cwd.clone());
        match meta {
            LineMeta::File { path, .. } => self.visit_file_line(&root.join(path), 1),
            LineMeta::Grep { path, line, .. } => self.visit_file_line(&root.join(path), line),
            LineMeta::Commit(id) => self.git_show_commit(&id),
            LineMeta::Path(p) => {
                if p.is_dir() {
                    self.open_dir(&p)
                } else if p.is_file() {
                    self.visit_file_line(&p, 1)
                } else {
                    self.say(format!("Dired: {} no longer exists", p.display()));
                    self.dired_refresh();
                }
            }
            LineMeta::Buf(n) => {
                if let Some(i) = self.bufs.iter().position(|b| b.name == n) {
                    self.switch_to(i);
                }
            }
            LineMeta::LspCode { .. } => {}
            LineMeta::None => {}
        }
    }

    pub fn visit_file_line(&mut self, path: &Path, line: usize) {
        let p = self.norm_path(&path.to_string_lossy());
        match self.open_path(&p) {
            Ok(i) => {
                self.switch_to(i);
                self.goto_line_in_cur(line, 0);
                self.buf_mut().top = line.saturating_sub(self.text_h / 2);
            }
            Err(e) => self.say(e),
        }
    }
}

pub(crate) fn line_numbers_enabled() -> Result<bool, String> {
    let path = ow_config_dir().join("line-numbers");
    match std::fs::read_to_string(&path) {
        Ok(value) => match value.trim() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(format!("{} must contain `true` or `false`", path.display())),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("could not read {}: {error}", path.display())),
    }
}

pub(crate) fn set_line_numbers_enabled(enabled: bool) -> Result<(), String> {
    let path = ow_config_dir().join("line-numbers");
    let parent = path
        .parent()
        .ok_or_else(|| "invalid line-numbers config path".to_string())?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    std::fs::write(&path, enabled.to_string())
        .map_err(|error| format!("could not save {}: {error}", path.display()))
}

pub(crate) fn relative_line_numbers_enabled() -> Result<bool, String> {
    let path = ow_config_dir().join("relative-line-numbers");
    match std::fs::read_to_string(&path) {
        Ok(value) => match value.trim() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(format!("{} must contain `true` or `false`", path.display())),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("could not read {}: {error}", path.display())),
    }
}

pub(crate) fn set_relative_line_numbers_enabled(enabled: bool) -> Result<(), String> {
    let path = ow_config_dir().join("relative-line-numbers");
    let parent = path
        .parent()
        .ok_or_else(|| "invalid relative-line-numbers config path".to_string())?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    std::fs::write(&path, enabled.to_string())
        .map_err(|error| format!("could not save {}: {error}", path.display()))
}

pub(crate) fn ow_config_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(path).join("ow");
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config/ow")
}

// --------------------------------------------------------------- Dired filesystem helpers
fn copy_path_recursive(source: &Path, destination: &Path) -> io::Result<()> {
    let result = copy_path_recursive_inner(source, destination);
    if result.is_err() {
        let _ = remove_path_recursive(destination);
    }
    result
}

fn copy_path_recursive_inner(source: &Path, destination: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(source)?;
    if metadata.file_type().is_symlink() {
        let target = std::fs::read_link(source)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, destination)?;
        #[cfg(windows)]
        {
            if std::fs::metadata(source)
                .map(|m| m.is_dir())
                .unwrap_or(false)
            {
                std::os::windows::fs::symlink_dir(target, destination)?;
            } else {
                std::os::windows::fs::symlink_file(target, destination)?;
            }
        }
        return Ok(());
    }
    if metadata.is_dir() {
        std::fs::create_dir(destination)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            copy_path_recursive_inner(&entry.path(), &destination.join(entry.file_name()))?;
        }
        std::fs::set_permissions(destination, metadata.permissions())?;
    } else {
        std::fs::copy(source, destination)?;
    }
    Ok(())
}

fn path_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn remove_path_recursive(path: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

// --------------------------------------------------------------- helpers
fn digit_of(name: &str, typing: bool, ch: Option<char>) -> Option<usize> {
    if typing {
        if let Some(c) = ch {
            return c.to_digit(10).map(|d| d as usize);
        }
    }
    if let Some(r) = name.strip_prefix("M-") {
        if r.len() == 1 {
            return r
                .chars()
                .next()
                .and_then(|c| c.to_digit(10))
                .map(|d| d as usize);
        }
    }
    None
}

pub fn common_prefix(v: &[String]) -> String {
    let Some(first) = v.first() else {
        return String::new();
    };
    let mut end = first.chars().count();
    for s in &v[1..] {
        end = end.min(
            first
                .chars()
                .zip(s.chars())
                .take_while(|(a, b)| a == b)
                .count(),
        );
    }
    first.chars().take(end).collect()
}

pub fn display_col(line: &str, col: usize, tab: usize) -> usize {
    let mut d = 0;
    for c in line.chars().take(col) {
        d += if c == '\t' {
            tab - d % tab
        } else {
            c.width().unwrap_or(0)
        };
    }
    d
}

pub(crate) fn wrap_segments(line: &str, tab: usize, width: usize) -> Vec<(usize, usize)> {
    let width = width.max(1);
    let mut segments = Vec::new();
    let (mut segment_start, mut display_column) = (0, 0);

    for character in line.chars() {
        let cell_width = if character == '\t' {
            tab - display_column % tab
        } else if character.is_control() {
            1
        } else {
            UnicodeWidthChar::width(character).unwrap_or(0)
        };
        if display_column > segment_start && display_column + cell_width > segment_start + width {
            segments.push((segment_start, display_column));
            segment_start = display_column;
        }
        display_column += cell_width;
    }

    if display_column > segment_start || segments.is_empty() {
        segments.push((segment_start, display_column));
    }
    if display_column > 0 && display_column == segment_start + width {
        segments.push((display_column, display_column));
    }
    segments
}

pub fn col_from_display(line: &str, target_d: usize, tab: usize) -> usize {
    let mut d = 0;
    for (i, c) in line.chars().enumerate() {
        let cw = if c == '\t' {
            tab - d % tab
        } else if c.is_control() {
            1
        } else {
            unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)
        };
        if d + cw > target_d {
            return i;
        }
        d += cw;
    }
    line.chars().count()
}

// ------------------------------------------------------------- commands
include!("commands.rs");
/// Emacs-style movement keys are deliberately not dispatched by the
/// command map: cursor navigation belongs to Vim. Non-movement Emacs
/// commands (editing, kill ring, mark, buffers, windows, Git, etc.) remain.
fn is_emacs_motion_key(name: &str) -> bool {
    matches!(
        name,
        "C-n"
            | "C-p"
            | "M-f"
            | "M-b"
            | "M-<"
            | "M->"
            | "C-v"
            | "M-v"
            | "M-m"
            | "M-{"
            | "M-}"
            | "C-<left>"
            | "C-<right>"
            | "C-<home>"
            | "C-<end>"
            | "<pageup>"
            | "<pagedown>"
    )
}

fn collect_completion_words(text: &str, words: &mut HashMap<String, usize>) {
    for word in text.split(|c: char| !is_word(c)) {
        if word.chars().count() >= 2 {
            *words.entry(word.to_string()).or_default() += 1;
        }
    }
}

fn format_http_response_body(body: &str) -> String {
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(body) {
        if let Ok(pretty) = serde_json::to_string_pretty(&json) {
            return pretty;
        }
    }
    body.to_string()
}

fn is_completion_source(path: &str) -> bool {
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        extension.as_str(),
        "c" | "cc"
            | "cpp"
            | "cs"
            | "dart"
            | "ex"
            | "exs"
            | "go"
            | "h"
            | "hpp"
            | "java"
            | "js"
            | "jsx"
            | "kt"
            | "lua"
            | "php"
            | "py"
            | "rb"
            | "rs"
            | "scala"
            | "sh"
            | "swift"
            | "ts"
            | "tsx"
            | "vue"
            | "zig"
    )
}

fn is_completion_source_for(path: &str, language: &str) -> bool {
    if !is_completion_source(path) {
        return false;
    }
    Highlighter::detect(Some(Path::new(path)), "")
        .name
        .eq_ignore_ascii_case(language)
}

include!("vim.rs");

#[cfg(test)]
mod ai_completion_tests {
    use super::*;

    fn editor_with_suggestion() -> Editor {
        let mut editor = Editor::new();
        editor.buf_mut().kind = BufKind::File;
        editor.buf_mut().set_text("let value =");
        editor.vim_mode = VimMode::Insert;
        let cursor = editor.buf().end();
        editor.buf_mut().cursor = cursor;
        editor.ai_suggestion = Some(" 42;".into());
        editor.ai_suggestion_context = Some((editor.cur, cursor, editor.buf().version));
        editor
    }

    #[test]
    fn accepts_current_ai_suggestion_at_the_cursor() {
        let mut editor = editor_with_suggestion();

        assert_eq!(editor.current_ai_suggestion(), Some(" 42;"));
        assert!(editor.accept_ai_suggestion());
        assert_eq!(editor.buf().text(), "let value = 42;");
        assert!(editor.ai_suggestion.is_none());
    }

    #[test]
    fn meta_a_accepts_inline_ai_suggestion() {
        let mut editor = editor_with_suggestion();

        editor.on_key(KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char('a'),
            ratatui::crossterm::event::KeyModifiers::ALT,
        ));

        assert_eq!(editor.buf().text(), "let value = 42;");
        assert!(editor.ai_suggestion.is_none());
    }

    #[test]
    fn ai_completion_is_disabled_by_default() {
        let editor = Editor::new();

        assert!(!editor.ai_config.as_ref().unwrap().completion_enabled);
    }

    #[test]
    fn does_not_accept_stale_ai_suggestion() {
        let mut editor = editor_with_suggestion();
        let cursor = editor.buf().cursor;
        editor.buf_mut().insert(cursor, "!");
        editor.buf_mut().cursor = cursor;

        assert!(!editor.accept_ai_suggestion());
        assert_eq!(editor.buf().text(), "let value =!");
    }
}

#[cfg(test)]
mod sql_editor_tests {
    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    fn editor_with_sql_buffer() -> Editor {
        let mut editor = Editor::new();
        let mut query = Buffer::new("*SQL: test-db*");
        query.sql_server = Some("test-db".into());
        query.hl = Highlighter::by_name("SQL").unwrap_or_else(Highlighter::plain);
        editor.bufs.push(query);
        editor.switch_to(1);
        editor.vim_mode = VimMode::Insert;
        editor
    }

    #[test]
    fn http_request_sends_bearer_token_and_shows_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                headers.push_str(&line);
            }
            let content_length = headers
                .lines()
                .find_map(|line| {
                    line.split_once(':')
                        .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            let mut body = vec![0; content_length];
            reader.read_exact(&mut body).unwrap();
            assert!(
                headers
                    .lines()
                    .any(|line| line.eq_ignore_ascii_case("authorization: Bearer test-token"))
            );
            assert!(headers.starts_with("POST /items HTTP/1.1"));
            assert_eq!(body, br#"{"name":"test"}"#);
            stream
                .write_all(
                    b"HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
                )
                .unwrap();
        });

        let mut editor = Editor::new();
        editor.http_command();
        editor.buf_mut().set_text(&format!(
            "POST http://{address}/items\nContent-Type: application/json\n\n{{\"name\":\"test\"}}"
        ));
        editor.http_bearer_token = Some("test-token".into());
        editor.vim_mode = VimMode::Normal;
        editor.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));

        let deadline = Instant::now() + Duration::from_secs(3);
        while editor.http_request.is_some() && Instant::now() < deadline {
            editor.poll_http_request();
            std::thread::sleep(Duration::from_millis(5));
        }
        server.join().unwrap();

        let response = editor
            .bufs
            .iter()
            .find(|buffer| buffer.name == "*HTTP Response*")
            .unwrap();
        assert!(response.text().contains("HTTP 201 Created"));
        assert!(response.text().contains("{\n  \"ok\": true\n}"));
        assert_eq!(response.hl.name, "JSON");
        assert!(response.syntax_start_line.is_some());
        assert_eq!(editor.buf().name, "*HTTP Request*");
    }

    #[test]
    fn http_token_prompt_masks_input() {
        let prompt = Prompt::new("Bearer token: ", PKind::HttpToken, None).with_input("secret");

        assert_eq!(prompt.display_input(), "******");
    }

    #[test]
    fn http_stop_signals_the_running_request_worker() {
        let mut editor = Editor::new();
        editor.http_command();
        let (_sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        editor.http_request = Some(PendingHttpRequest {
            request_buffer_name: editor.buf().name.clone(),
            vim_mode: editor.vim_mode,
            cancel: Arc::clone(&cancel),
            receiver,
        });

        editor.http_stop_cmd();

        assert!(cancel.load(Ordering::Relaxed));
        assert!(editor.http_request.is_some());
        assert!(editor.msg.contains("cancellation requested"));
    }

    #[test]
    fn http_worker_stops_before_network_io_when_already_cancelled() {
        let request = HttpRequestSpec {
            method: "GET".into(),
            url: "not a URL".into(),
            headers: Vec::new(),
            body: String::new(),
        };
        let cancel = Arc::new(AtomicBool::new(true));

        assert_eq!(
            Editor::perform_http_request(request, None, cancel),
            Err("HTTP request cancelled".into())
        );
    }

    #[test]
    fn http_request_follows_relative_redirects_with_bearer_auth() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for (path, response) in [
                (
                    "/redirect",
                    b"HTTP/1.1 301 Moved Permanently\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".as_slice(),
                ),
                (
                    "/final",
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".as_slice(),
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    headers.push_str(&line);
                }
                assert!(headers.starts_with(&format!("GET {path} HTTP/1.1")));
                assert!(headers.lines().any(|line| {
                    line.eq_ignore_ascii_case("authorization: Bearer test-token")
                }));
                stream.write_all(response).unwrap();
            }
        });
        let request =
            Editor::parse_http_request(&format!("GET http://{address}/redirect")).unwrap();

        let response = Editor::perform_http_request(
            request,
            Some("test-token".into()),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        server.join().unwrap();

        assert!(response.starts_with("HTTP 200 OK"));
        assert!(response.ends_with("ok"));
    }

    #[test]
    fn http_redirect_does_not_forward_bearer_token_to_another_origin() {
        let destination = TcpListener::bind("127.0.0.1:0").unwrap();
        let destination_address = destination.local_addr().unwrap();
        let destination_server = std::thread::spawn(move || {
            let (mut stream, _) = destination.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                headers.push_str(&line);
            }
            assert!(
                !headers
                    .to_ascii_lowercase()
                    .contains("authorization: bearer")
            );
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
        });

        let origin = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin_address = origin.local_addr().unwrap();
        let origin_server = std::thread::spawn(move || {
            let (mut stream, _) = origin.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut headers = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                headers.push_str(&line);
            }
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("authorization: bearer test-token")
            );
            let response = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{destination_address}/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        let request =
            Editor::parse_http_request(&format!("GET http://{origin_address}/redirect")).unwrap();

        let response = Editor::perform_http_request(
            request,
            Some("test-token".into()),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        origin_server.join().unwrap();
        destination_server.join().unwrap();

        assert!(response.starts_with("HTTP 200 OK"));
    }

    #[test]
    fn control_enter_starts_a_sql_request() {
        let mut editor = editor_with_sql_buffer();

        editor.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));

        assert_eq!(editor.msg, "No SQL statement at cursor or selection");
    }

    #[test]
    fn alt_enter_starts_a_sql_request() {
        let mut editor = editor_with_sql_buffer();

        editor.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));

        assert_eq!(editor.msg, "No SQL statement at cursor or selection");
    }

    #[test]
    fn sql_stop_signals_the_running_query_worker() {
        let mut editor = editor_with_sql_buffer();
        let (_result_sender, receiver) = mpsc::channel();
        let (cancel, cancel_receiver) = mpsc::channel();
        editor.sql_request = Some(PendingSqlQuery {
            query_buffer_name: editor.buf().name.clone(),
            server_id: "test-db".into(),
            query: "SELECT 1".into(),
            vim_mode: VimMode::Insert,
            cancel,
            receiver,
        });

        editor.sql_stop_cmd();

        assert_eq!(cancel_receiver.try_recv(), Ok(()));
        assert!(editor.sql_request.is_none());
        assert!(editor.msg.contains("Cancellation requested"));
    }

    #[test]
    fn sql_fallback_binding_runs_in_legacy_terminals() {
        let mut editor = editor_with_sql_buffer();

        editor.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        editor.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));

        assert_eq!(editor.msg, "No SQL statement at cursor or selection");
    }

    #[test]
    fn sql_completion_includes_tables_loaded_from_the_database() {
        let mut editor = editor_with_sql_buffer();
        editor.buf_mut().set_text("SELECT api_re");
        let end = editor.buf().end();
        editor.buf_mut().cursor = end;
        editor.sql_schema_tables.insert(
            "test-db".into(),
            vec!["api_requerimentos".into(), "users".into()],
        );

        editor.update_completion();

        assert!(
            editor
                .completion
                .items
                .contains(&"api_requerimentos".to_string())
        );
    }

    #[test]
    fn sql_completion_includes_basic_sql_keywords() {
        let mut editor = editor_with_sql_buffer();

        for (prefix, expected) in [
            ("sel", "SELECT"),
            ("INS", "INSERT"),
            ("upd", "UPDATE"),
            ("del", "DELETE"),
            ("whe", "WHERE"),
            ("JOI", "JOIN"),
            ("ord", "ORDER"),
            ("GRO", "GROUP"),
            ("cre", "CREATE"),
        ] {
            editor.buf_mut().set_text(prefix);
            let end = editor.buf().end();
            editor.buf_mut().cursor = end;

            editor.update_completion();

            assert!(
                editor.completion.items.iter().any(|item| item == expected),
                "{expected} missing for {prefix}: {:?}",
                editor.completion.items
            );
        }
    }

    #[test]
    fn sql_execution_uses_statement_under_cursor() {
        let mut editor = editor_with_sql_buffer();
        editor.buf_mut().set_text("SELECT 1;\nSELECT 2;\nSELECT 3;");
        editor.buf_mut().cursor = Pos::new(1, 8);

        assert_eq!(editor.sql_query_at_cursor(), "SELECT 2");
    }

    #[test]
    fn sql_execution_prefers_active_selection() {
        let mut editor = editor_with_sql_buffer();
        editor.buf_mut().set_text("SELECT 1;\nSELECT 2;");
        editor.buf_mut().mark = Some(Pos::new(0, 0));
        editor.buf_mut().mark_active = true;
        editor.buf_mut().cursor = Pos::new(0, 8);

        assert_eq!(editor.sql_query_at_cursor(), "SELECT 1");
    }

    #[test]
    fn sql_results_open_below_and_return_focus_to_query() {
        let mut editor = editor_with_sql_buffer();

        editor.vim_mode = VimMode::Normal;
        editor.show_sql_results(
            "*SQL: test-db*",
            "test-db",
            "SELECT id FROM users",
            "id\n42",
            VimMode::Normal,
        );
        editor.show_sql_results(
            "*SQL: test-db*",
            "test-db",
            "SELECT id FROM users",
            "id\n99",
            VimMode::Normal,
        );

        assert_eq!(editor.buf().name, "*SQL: test-db*");
        assert_eq!(editor.vim_mode, VimMode::Normal);
        assert_eq!(editor.windows.len(), 2);
        assert_eq!(
            editor
                .bufs
                .iter()
                .filter(|buffer| buffer.name == "*SQL results: test-db*")
                .count(),
            1
        );
        let result_buffer = editor
            .bufs
            .iter()
            .find(|buffer| buffer.name == "*SQL results: test-db*")
            .unwrap();
        assert_eq!(
            result_buffer.text(),
            "Database: test-db\nTables (from SQL): users\n\nid\n99"
        );
        assert!(result_buffer.sql_result);
        assert!(editor.bufs.iter().any(|buffer| {
            buffer.name == "*SQL results: test-db*"
                && buffer.kind == BufKind::List
                && buffer.read_only
        }));
        let result_window = editor
            .windows
            .iter()
            .find(|window| editor.bufs[window.buf_idx].name == "*SQL results: test-db*")
            .unwrap();
        assert_eq!(result_window.cursor, result_buffer.cursor);
        assert_eq!(result_window.top, result_buffer.top);
    }
}
