// Included into editor.rs: git + project commands built on libgit2.

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl Editor {
    fn need_repo(&mut self) -> Option<git2::Repository> {
        let r = self.repo_here();
        if r.is_none() {
            self.say("Not a git repository (M-x git-init to create one)");
        }
        r
    }

    fn cur_rel(&mut self, repo: &git2::Repository) -> Option<String> {
        let rel = self.buf().path.as_ref().and_then(|p| git::rel_path(repo, p));
        if rel.is_none() {
            self.say("Buffer is not visiting a file inside the repository");
        }
        rel
    }

    fn gerr(&mut self, what: &str, e: git2::Error) {
        self.say(format!("git {what}: {}", e.message()));
    }

    // -------------------------------------------------------------- status
    fn status_text(&self, repo: &git2::Repository) -> Result<(String, Vec<LineMeta>), git2::Error> {
        let ents = git::entries(repo)?;
        let info = git::info(repo);
        let root = git::workdir(repo).unwrap_or_else(|| self.cwd.clone());
        let mut t = String::new();
        let mut m: Vec<LineMeta> = Vec::new();
        let push = |t: &mut String, m: &mut Vec<LineMeta>, s: String, meta: LineMeta| {
            t.push_str(&s);
            t.push('\n');
            m.push(meta);
        };
        push(&mut t, &mut m, format!("Repository: {}", root.display()), LineMeta::None);
        let mut b = format!("Branch:     {}", info.branch);
        if info.ahead > 0 || info.behind > 0 {
            b.push_str(&format!("  (ahead {}, behind {})", info.ahead, info.behind));
        }
        push(&mut t, &mut m, b, LineMeta::None);
        push(&mut t, &mut m, String::new(), LineMeta::None);
        let staged: Vec<_> = ents.iter().filter(|e| e.index.is_some()).collect();
        let unstaged: Vec<_> = ents.iter().filter(|e| e.wt.is_some_and(|c| c != '?')).collect();
        let untracked: Vec<_> = ents.iter().filter(|e| e.wt == Some('?')).collect();
        if ents.is_empty() {
            push(&mut t, &mut m, "Nothing to commit, working tree clean".into(), LineMeta::None);
        }
        if !staged.is_empty() {
            push(&mut t, &mut m, format!("Staged changes ({}):", staged.len()), LineMeta::None);
            for e in staged {
                push(&mut t, &mut m, format!("  {}  {}", e.index.unwrap_or(' '), e.path), LineMeta::File { path: e.path.clone(), staged: true });
            }
            push(&mut t, &mut m, String::new(), LineMeta::None);
        }
        if !unstaged.is_empty() {
            push(&mut t, &mut m, format!("Unstaged changes ({}):", unstaged.len()), LineMeta::None);
            for e in unstaged {
                push(&mut t, &mut m, format!("  {}  {}", e.wt.unwrap_or(' '), e.path), LineMeta::File { path: e.path.clone(), staged: false });
            }
            push(&mut t, &mut m, String::new(), LineMeta::None);
        }
        if !untracked.is_empty() {
            push(&mut t, &mut m, format!("Untracked files ({}):", untracked.len()), LineMeta::None);
            for e in untracked {
                push(&mut t, &mut m, format!("  ?  {}", e.path), LineMeta::File { path: e.path.clone(), staged: false });
            }
            push(&mut t, &mut m, String::new(), LineMeta::None);
        }
        push(
            &mut t,
            &mut m,
            " s stage  u unstage  RET visit  d diff  D diff all  c popup commit  C popup amend  m one-line commit  M one-line amend  l log  b branch  x discard  P push  F pull  g refresh  q quit".into(),
            LineMeta::None,
        );
        Ok((t, m))
    }

    fn git_status(&mut self) {
        self.git_status_inner(false);
    }
    fn git_status_refresh(&mut self) {
        self.git_status_inner(true);
    }

    fn git_status_inner(&mut self, keep: bool) {
        let Some(repo) = self.need_repo() else { return };
        self.proj_root = git::workdir(&repo);
        match self.status_text(&repo) {
            Ok((t, m)) => {
                self.open_special("*git-status*", BufKind::GitStatus, &t, m, keep);
                if !keep {
                    // start on the first file line
                    let b = self.buf_mut();
                    if let Some(i) = b.meta.iter().position(|x| matches!(x, LineMeta::File { .. })) {
                        b.cursor = Pos::new(i, 0);
                    }
                }
                self.git = Some(git::info(&repo));
            }
            Err(e) => self.gerr("status", e),
        }
    }

    /// Rebuild the status buffer in the background (if one exists) after a git operation.
    fn refresh_status_buf(&mut self) {
        let Some(i) = self.bufs.iter().position(|b| b.kind == BufKind::GitStatus) else { return };
        let Some(repo) = self.repo_here() else { return };
        if let Ok((t, m)) = self.status_text(&repo) {
            let b = &mut self.bufs[i];
            let c = b.cursor;
            b.set_special(&t, m);
            b.cursor = b.clamp(c);
        }
        self.git = Some(git::info(&repo));
    }

    fn line_file(&self) -> Option<(String, bool)> {
        let b = self.buf();
        match b.meta.get(b.cursor.line) {
            Some(LineMeta::File { path, staged }) => Some((path.clone(), *staged)),
            _ => None,
        }
    }

    fn status_stage_line(&mut self, stage: bool) {
        let Some((path, staged)) = self.line_file() else {
            self.say("No file on this line");
            return;
        };
        if stage && staged {
            self.say("Already staged");
            return;
        }
        if !stage && !staged {
            self.say("Not staged");
            return;
        }
        let Some(repo) = self.need_repo() else { return };
        // remember a neighbour in the same section so the cursor can stay put after the file moves
        let neighbour = {
            let b = self.buf();
            let pick = |i: usize| match b.meta.get(i) {
                Some(LineMeta::File { path: p, staged: s }) if *s == staged => Some(p.clone()),
                _ => None,
            };
            let l = b.cursor.line;
            (l + 1..b.meta.len()).find_map(pick).or_else(|| (0..l).rev().find_map(pick))
        };
        let r = if stage { git::stage(&repo, &path) } else { git::unstage(&repo, &path) };
        match r {
            Ok(()) => {
                self.git_status_inner(true);
                if let Some(n) = neighbour {
                    let b = self.buf_mut();
                    if let Some(i) = b.meta.iter().position(|m| matches!(m, LineMeta::File { path: p, staged: s } if *p == n && *s == staged)) {
                        b.cursor = Pos::new(i, 0);
                    }
                }
                self.say(format!("{} {path}", if stage { "Staged" } else { "Unstaged" }));
                self.mark_all_marks_stale();
            }
            Err(e) => self.gerr("stage", e),
        }
    }

    fn mark_all_marks_stale(&mut self) {
        for b in &mut self.bufs {
            b.git_marks_version = u64::MAX;
        }
    }

    fn status_diff_line(&mut self) {
        let Some((path, staged)) = self.line_file() else {
            self.say("No file on this line");
            return;
        };
        let Some(repo) = self.need_repo() else { return };
        let kind = if staged { git::DiffKind::Staged } else { git::DiffKind::Unstaged };
        match git::diff(&repo, kind, Some(&path)) {
            Ok(t) if !t.is_empty() => self.open_special("*git-diff*", BufKind::GitDiff, &t, Vec::new(), false),
            Ok(_) => self.say("No diff (untracked file?)"),
            Err(e) => self.gerr("diff", e),
        }
    }

    fn status_restore_line(&mut self) {
        match self.line_file() {
            Some((path, false)) => {
                let is_new = self.buf().line_text(self.buf().cursor.line)
                    .is_some_and(|line| line.trim_start().starts_with('?'));
                if is_new {
                    self.say("Untracked file: delete it from a shell");
                } else {
                    self.mode = Mode::YesNo(YesNo { q: format!("Discard unstaged changes to {path}? (y or n) "), act: YAct::Restore(path) });
                }
            }
            _ => self.say("Only unstaged changes can be discarded here"),
        }
    }

    // --------------------------------------------------------------- diff
    fn show_diff(&mut self, kind: git::DiffKind, rel: Option<String>, empty_msg: &str) {
        let Some(repo) = self.need_repo() else { return };
        self.proj_root = git::workdir(&repo);
        match git::diff(&repo, kind, rel.as_deref()) {
            Ok(t) if t.is_empty() => self.say(empty_msg.to_string()),
            Ok(t) => self.open_special("*git-diff*", BufKind::GitDiff, &t, Vec::new(), false),
            Err(e) => self.gerr("diff", e),
        }
    }
    fn git_diff_repo(&mut self) {
        self.show_diff(git::DiffKind::All, None, "No changes");
    }
    fn git_diff_staged(&mut self) {
        self.show_diff(git::DiffKind::Staged, None, "No staged changes");
    }
    fn git_diff_file(&mut self) {
        let Some(repo) = self.need_repo() else { return };
        let Some(rel) = self.cur_rel(&repo) else { return };
        self.show_diff(git::DiffKind::All, Some(rel), "No changes in this file");
    }

    // ---------------------------------------------------------------- log
    fn git_log(&mut self, file: bool) {
        let Some(repo) = self.need_repo() else { return };
        self.proj_root = git::workdir(&repo);
        let rel = if file {
            match self.cur_rel(&repo) {
                Some(r) => Some(r),
                None => return,
            }
        } else {
            None
        };
        match git::log(&repo, rel.as_deref(), 300) {
            Ok(v) if v.is_empty() => self.say("No commits"),
            Ok(v) => {
                let now = now_secs();
                let mut t = String::new();
                let mut m = Vec::new();
                for c in &v {
                    let (y, mo, d, _, _) = git::civil(c.secs);
                    t.push_str(&format!(
                        "{:.7}  {y:04}-{mo:02}-{d:02}  {:<9}  {:<14.14}  {}\n",
                        c.id,
                        git::ago(c.secs, now),
                        c.author,
                        c.summary
                    ));
                    m.push(LineMeta::Commit(c.id.clone()));
                }
                let repo_root = git::workdir(&repo).unwrap_or_else(|| self.workspace_root());
                let name = match &rel {
                    Some(r) => format!("*git-log: {}: {r}*", repo_root.display()),
                    None => format!("*git-log: {}*", repo_root.display()),
                };
                self.open_special(&name, BufKind::GitLog, &t, m, false);
            }
            Err(e) => self.gerr("log", e),
        }
    }

    fn git_show_commit(&mut self, id: &str) {
        let Some(repo) = self.need_repo() else { return };
        match git::show(&repo, id) {
            Ok(t) => {
                let name = format!("*git-show {:.7}*", id);
                self.open_special(&name, BufKind::GitDiff, &t, Vec::new(), false);
            }
            Err(e) => self.gerr("show", e),
        }
    }

    // -------------------------------------------------------------- blame
    const BLAME_W: usize = 33;

    fn git_blame(&mut self) {
        let Some(repo) = self.need_repo() else { return };
        let Some(rel) = self.cur_rel(&repo) else { return };
        let modified = self.buf().modified;
        match git::blame(&repo, &rel) {
            Ok(labels) => {
                let b = self.buf();
                let line = b.cursor.line;
                let name = format!("*blame {}*", b.name);
                let mut t = String::new();
                for i in 0..b.line_count() {
                    let l = b.line_text(i).unwrap_or_default();
                    let lab = labels.get(i).filter(|s| !s.is_empty()).cloned().unwrap_or_else(|| format!("{:<w$}", "Not Committed Yet", w = Self::BLAME_W));
                    t.push_str(&format!("{lab} │ {l}\n"));
                }
                self.open_special(&name, BufKind::GitBlame, &t, Vec::new(), false);
                let bm = self.buf_mut();
                bm.cursor = Pos::new(line, Self::BLAME_W + 3);
                bm.top = line.saturating_sub(5);
                if modified {
                    self.say("Buffer has unsaved changes: blame reflects the committed file");
                }
            }
            Err(e) => self.gerr("blame", e),
        }
    }

    fn git_blame_line(&mut self) {
        let Some(repo) = self.need_repo() else { return };
        let Some(rel) = self.cur_rel(&repo) else { return };
        let line = self.buf().cursor.line;
        match git::blame(&repo, &rel) {
            Ok(labels) => match labels.get(line).filter(|s| !s.is_empty()) {
                Some(l) => {
                    let summary = repo
                        .revparse_single(&l[..7])
                        .ok()
                        .and_then(|o| o.peel_to_commit().ok())
                        .and_then(|c| c.summary().ok().flatten().map(|s| s.to_string()))
                        .unwrap_or_default();
                    self.say(format!("{}  {summary}", l.trim_end()));
                }
                None => self.say("Not committed yet"),
            },
            Err(e) => self.gerr("blame", e),
        }
    }

    // ---------------------------------------------------- stage / commit
    fn git_stage_file(&mut self, stage: bool) {
        let Some(repo) = self.need_repo() else { return };
        let Some(rel) = self.cur_rel(&repo) else { return };
        let warn = self.buf().modified;
        let r = if stage { git::stage(&repo, &rel) } else { git::unstage(&repo, &rel) };
        match r {
            Ok(()) => {
                self.refresh_git_info();
                self.refresh_status_buf();
                let verb = if stage { "Staged" } else { "Unstaged" };
                if warn && stage {
                    self.say(format!("{verb} {rel} (buffer has unsaved changes, only the saved file was staged)"));
                } else {
                    self.say(format!("{verb} {rel}"));
                }
            }
            Err(e) => self.gerr("stage", e),
        }
    }

    fn git_stage_all(&mut self) {
        let Some(repo) = self.need_repo() else { return };
        match git::stage_all(&repo) {
            Ok(()) => {
                self.refresh_git_info();
                self.refresh_status_buf();
                self.say("Staged all changes");
            }
            Err(e) => self.gerr("stage", e),
        }
    }

    fn git_commit_prompt_cmd(&mut self, amend: bool) {
        let Some(repo) = self.need_repo() else { return };
        let info = git::info(&repo);
        if !amend && info.staged == 0 {
            self.say("Nothing staged (C-x v a stages this file, C-x g opens the status buffer)");
            return;
        }
        let pre = if amend {
            repo.head()
                .ok()
                .and_then(|h| h.peel_to_commit().ok())
                .and_then(|c| c.summary().ok().flatten().map(|s| s.to_string()))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let label = if amend { "Amend message: " } else { "Commit message: " };
        self.start_prompt(Prompt::new(label, PKind::Commit { amend }, None).with_input(&pre));
    }

    fn git_commit_cmd(&mut self, amend: bool) {
        let Some(repo) = self.need_repo() else { return };
        let info = git::info(&repo);
        if !amend && info.staged == 0 {
            self.say("Nothing staged (C-x v a stages this file, C-x g opens the status buffer)");
            return;
        }
        let pre = if amend {
            repo.head()
                .ok()
                .and_then(|h| h.peel_to_commit().ok())
                .and_then(|c| c.message().ok().map(str::to_string))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let cursor = pre.len();
        self.mode = Mode::CommitEditor(CommitEditor {
            text: pre,
            cursor,
            amend,
            submit_pending: false,
        });
        self.say("C-c C-c or M-RET commit  |  C-g cancel  |  RET new line");
    }

    fn git_commit_now(&mut self, msg: &str, amend: bool) {
        if msg.is_empty() {
            self.say("Empty commit message: aborted");
            return;
        }
        let Some(repo) = self.need_repo() else { return };
        match git::commit(&repo, msg, amend) {
            Ok(id) => {
                self.refresh_git_info();
                self.refresh_status_buf();
                self.mark_all_marks_stale();
                self.say(format!("{} {id}: {msg}", if amend { "Amended" } else { "Committed" }));
            }
            Err(e) => self.gerr("commit", e),
        }
    }

    // ------------------------------------------------------------- stash
    fn git_stash_save(&mut self) {
        let Some(mut repo) = self.need_repo() else { return };
        let sig = match repo.signature() {
            Ok(sig) => sig,
            Err(e) => { self.gerr("stash", e); return; }
        };
        match repo.stash_save(&sig, "ow", Some(git2::StashFlags::INCLUDE_UNTRACKED)) {
            Ok(oid) => {
                self.revert_unmodified();
                self.refresh_git_info();
                self.refresh_status_buf();
                self.say(format!("Stash saved: {oid}"));
            }
            Err(e) => self.gerr("stash save", e),
        }
    }

    fn git_stash_apply_latest(&mut self) {
        let Some(mut repo) = self.need_repo() else { return };
        let mut indexes = Vec::new();
        let _ = repo.stash_foreach(|index, _message, _oid| { indexes.push(index); true });
        let Some(index) = indexes.into_iter().min() else { self.say("No stashes"); return; };
        match repo.stash_apply(index, None) {
            Ok(()) => {
                self.revert_unmodified();
                self.refresh_git_info();
                self.refresh_status_buf();
                self.say(format!("Applied stash@{{{index}}}"));
            }
            Err(e) => self.gerr("stash apply", e),
        }
    }

    fn git_stash_drop_latest(&mut self) {
        let Some(mut repo) = self.need_repo() else { return };
        let mut indexes = Vec::new();
        let _ = repo.stash_foreach(|index, _message, _oid| { indexes.push(index); true });
        let Some(index) = indexes.into_iter().min() else { self.say("No stashes"); return; };
        match repo.stash_drop(index) {
            Ok(()) => self.say(format!("Dropped stash@{{{index}}}")),
            Err(e) => self.gerr("stash drop", e),
        }
    }

    fn git_stash_list(&mut self) {
        let Some(mut repo) = self.need_repo() else { return };
        let mut entries = Vec::new();
        let _ = repo.stash_foreach(|index, message, oid| {
            entries.push(format!("stash@{{{index}}}  {oid}  {message}"));
            true
        });
        if entries.is_empty() { self.say("No stashes"); return; }
        entries.reverse();
        let text = format!("Git stashes\n\n{}\n", entries.join("\n"));
        self.open_special("*git-stash*", BufKind::GitLog, &text, Vec::new(), false);
    }

    // ---------------------------------------------------------- branches
    fn git_checkout_cmd(&mut self) {
        let Some(repo) = self.need_repo() else { return };
        let cur = git::branch_name(&repo);
        let mut bs = git::branches(&repo);
        bs.retain(|b| *b != cur);
        self.start_prompt(Prompt::new(&format!("Checkout (now on {cur}; -b NAME creates): "), PKind::Checkout, Some(bs)));
    }

    fn git_checkout_now(&mut self, spec: &str) {
        if spec.is_empty() {
            return;
        }
        let Some(repo) = self.need_repo() else { return };
        match git::checkout(&repo, spec) {
            Ok(m) => {
                self.revert_unmodified();
                self.mark_all_marks_stale();
                self.refresh_git_info();
                self.refresh_status_buf();
                self.say(m);
            }
            Err(e) => self.gerr("checkout", e),
        }
    }

    fn git_restore_cmd(&mut self) {
        let Some(repo) = self.need_repo() else { return };
        let Some(rel) = self.cur_rel(&repo) else { return };
        self.mode = Mode::YesNo(YesNo { q: format!("Discard ALL changes to {rel} and restore from HEAD? (y or n) "), act: YAct::Restore(rel) });
    }

    fn restore_file_now(&mut self, rel: &str) {
        let Some(repo) = self.need_repo() else { return };
        match git::restore_file(&repo, rel) {
            Ok(()) => {
                let abs = git::workdir(&repo).map(|w| w.join(rel));
                for i in 0..self.bufs.len() {
                    let same = match (&self.bufs[i].path, &abs) {
                        (Some(p), Some(a)) => std::fs::canonicalize(p).ok() == std::fs::canonicalize(a).ok(),
                        _ => false,
                    };
                    if same {
                        self.reload_buffer(i);
                    }
                }
                self.refresh_git_info();
                self.refresh_status_buf();
                self.say(format!("Restored {rel}"));
            }
            Err(e) => self.gerr("restore", e),
        }
    }

    fn git_hunk(&mut self, next: bool) {
        if self.buf().git_marks_version != self.buf().version {
            self.refresh_marks();
        }
        let b = self.buf_mut();
        let m = &b.git_marks;
        let starts: Vec<usize> = (0..m.len()).filter(|&i| m[i] != 0 && (i == 0 || m[i - 1] == 0)).collect();
        let cur = b.cursor.line;
        let target = if next { starts.iter().copied().find(|&s| s > cur) } else { starts.iter().rev().copied().find(|&s| s < cur) };
        match target {
            Some(l) => {
                b.cursor = Pos::new(l, 0);
                let n = starts.iter().position(|&s| s == l).map(|i| i + 1).unwrap_or(0);
                let total = starts.len();
                self.say(format!("Hunk {n}/{total}"));
            }
            None => self.say(if starts.is_empty() { "No changes against HEAD" } else { "No more hunks" }),
        }
    }

    // ------------------------------------------------------ remote ops
    fn git_pull(&mut self) {
        self.start_git_operation(GitOperation::Pull);
    }

    fn git_push(&mut self) {
        self.start_git_operation(GitOperation::Push);
    }

    fn start_git_operation(&mut self, operation: GitOperation) {
        if self.git_op_rx.is_some() {
            self.say("A Git network operation is already running");
            return;
        }
        let Some(repo) = self.need_repo() else { return };
        let root = repo.workdir().unwrap_or_else(|| repo.path()).to_path_buf();
        let (sender, receiver) = mpsc::channel();
        self.git_op_rx = Some(receiver);
        self.git_op_kind = Some(operation);
        self.git_op_started = Some(Instant::now());
        self.git_op_frame = 0;
        self.say(match operation {
            GitOperation::Pull => "Git pull started...",
            GitOperation::Push => "Git push started...",
        });
        std::thread::spawn(move || {
            let result = git2::Repository::open(root)
                .map_err(|error| error.message().to_string())
                .and_then(|repo| match operation {
                    GitOperation::Pull => git::pull(&repo).map_err(|error| error.message().to_string()),
                    GitOperation::Push => git::push(&repo).map_err(|error| error.message().to_string()),
                });
            let _ = sender.send(result);
        });
    }

    fn poll_git_operation(&mut self) -> bool {
        let result = match self.git_op_rx.as_ref().map(Receiver::try_recv) {
            Some(Ok(result)) => result,
            Some(Err(TryRecvError::Disconnected)) => {
                Err("Git operation ended unexpectedly".to_string())
            }
            Some(Err(TryRecvError::Empty)) | None => return false,
        };
        let Some(operation) = self.git_op_kind.take() else {
            self.git_op_rx = None;
            self.git_op_started = None;
            self.say("Git operation state was lost");
            return true;
        };
        self.git_op_rx = None;
        self.git_op_started = None;
        match (operation, result) {
            (GitOperation::Pull, Ok(message)) => {
                let reloaded = self.revert_unmodified();
                self.mark_all_marks_stale();
                self.refresh_git_info();
                self.refresh_status_buf();
                self.say(if reloaded > 0 {
                    format!("{message} ({reloaded} buffer(s) reloaded)")
                } else {
                    message
                });
            }
            (GitOperation::Push, Ok(message)) => {
                self.refresh_git_info();
                self.refresh_status_buf();
                self.say(message);
            }
            (GitOperation::Pull, Err(error)) => self.say(format!("git pull: {error}")),
            (GitOperation::Push, Err(error)) => self.say(format!("git push: {error}")),
        }
        true
    }

    fn update_git_operation_status(&mut self) -> bool {
        let Some(started) = self.git_op_started else { return false };
        let elapsed = started.elapsed();
        let frame = (elapsed.as_millis() / 200) as usize;
        if frame == self.git_op_frame {
            return false;
        }
        self.git_op_frame = frame;
        let Some(operation) = self.git_op_kind else { return false };
        let label = match operation {
            GitOperation::Pull => "Pulling",
            GitOperation::Push => "Pushing",
        };
        let spinner = ['|', '/', '-', '\\'][frame % 4];
        self.msg = format!("{label} {spinner} ({:.1}s)", elapsed.as_secs_f64());
        true
    }

    fn git_init(&mut self) {
        let root = self.workspace_root();
        match git2::Repository::init(&root) {
            Ok(r) => {
                self.proj_root = git::workdir(&r);
                self.refresh_git_info();
                self.say(format!("Initialized git repository in {}", root.display()));
            }
            Err(e) => self.gerr("init", e),
        }
    }

    // ----------------------------------------------------------- project
    fn project_root_and_files(&mut self) -> (PathBuf, Vec<String>) {
        let root = self
            .active_search_root()
            .map(Path::to_path_buf)
            .or_else(|| self.active_workspace_root().map(Path::to_path_buf))
            .or_else(|| self.search_root.clone())
            .unwrap_or_else(|| self.cwd.clone());
        if let Some(repo) = git::open(&root) {
            if let Some(repo_root) = git::workdir(&repo) {
                if let Ok(relative_root) = root.strip_prefix(&repo_root) {
                    let mut files: Vec<String> = git::project_files(&repo)
                        .into_iter()
                        .filter_map(|file| {
                            let path = Path::new(&file);
                            let relative = if relative_root.as_os_str().is_empty() {
                                path
                            } else {
                                path.strip_prefix(relative_root).ok()?
                            };
                            (!relative.as_os_str().is_empty())
                                .then(|| relative.to_string_lossy().replace('\\', "/"))
                        })
                        .collect();
                    files.sort();
                    files.dedup();
                    return (root, files);
                }
            }
        }
        let files = git::walk_files(&root, 50_000);
        (root, files)
    }

    fn project_find_file(&mut self) {
        let (root, files) = self.project_root_and_files();
        if files.is_empty() {
            self.say("No files found in project");
            return;
        }
        self.proj_root = Some(root.clone());
        let label = format!("Project file ({} files): ", files.len());
        self.start_prompt(Prompt::new(&label, PKind::ProjFile, Some(files)));
    }

    fn project_open(&mut self, rel: &str) {
        let root = self
            .active_search_root()
            .map(Path::to_path_buf)
            .or_else(|| self.active_workspace_root().map(Path::to_path_buf))
            .or_else(|| self.search_root.clone())
            .unwrap_or_else(|| self.cwd.clone());
        let p = root.join(rel);
        self.find_file(&p.to_string_lossy());
    }

    fn project_grep_cmd(&mut self) {
        // pre-fill with the selected region (single line) so a fresh query can simply be typed
        let b = self.buf();
        let pre = match b.mark {
            Some(m) if b.mark_active && m.line == b.cursor.line => b.text_in(m, b.cursor),
            _ => String::new(),
        };
        self.start_prompt(Prompt::new("Project grep (regex): ", PKind::ProjGrep, None).with_input(&pre));
    }

    fn grep_chunk(
        root: &Path,
        files: &[String],
        re: &regex::Regex,
        total_matches: &std::sync::atomic::AtomicUsize,
    ) -> Vec<(String, Vec<(usize, String, usize, usize, Vec<(usize, String)>)>)> {
        use std::sync::atomic::Ordering;
        use std::io::Read;

        let mut results = Vec::new();
        for file in files {
            if total_matches.load(Ordering::Relaxed) >= 3000 {
                break;
            }
            let path = root.join(file);
            let Ok(mut handle) = std::fs::File::open(&path) else { continue };
            let Ok(metadata) = handle.metadata() else { continue };
            if metadata.len() > 2_000_000 {
                continue;
            }
            let mut bytes = Vec::with_capacity(metadata.len() as usize);
            if handle.read_to_end(&mut bytes).is_err() || bytes.iter().take(8000).any(|&byte| byte == 0) {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            let source_lines: Vec<&str> = text.lines().collect();
            let mut hits = Vec::new();
            for (line, content) in source_lines.iter().enumerate() {
                if total_matches.load(Ordering::Relaxed) >= 3000 {
                    break;
                }
                if let Some(found) = re.find(content) {
                    if total_matches.fetch_add(1, Ordering::Relaxed) >= 3000 {
                        break;
                    }
                    let trimmed = content.trim();
                    let leading_bytes = content.len() - content.trim_start().len();
                    let leading_chars = content[..leading_bytes].chars().count();
                    let chars: Vec<char> = trimmed.chars().collect();
                    let start = content[..found.start()].chars().count().saturating_sub(leading_chars).min(chars.len());
                    let end = content[..found.end()].chars().count().saturating_sub(leading_chars).min(chars.len());
                    let snippet_start = if start >= 160 { start.saturating_sub(80) } else { 0 };
                    let snippet_end = (snippet_start + 160).min(chars.len());
                    let shown: String = chars[snippet_start..snippet_end].iter().collect();
                    let match_start = start.saturating_sub(snippet_start);
                    let match_end = end.saturating_sub(snippet_start);
                    let preview_start = line.saturating_sub(12);
                    let preview_end = (line + 13).min(source_lines.len());
                    let preview = source_lines[preview_start..preview_end]
                        .iter()
                        .enumerate()
                        .map(|(offset, preview_line)| {
                            let mut text: String = preview_line.chars().take(300).collect();
                            if preview_line.chars().count() > 300 {
                                text.push('…');
                            }
                            (preview_start + offset + 1, text)
                        })
                        .collect();
                    hits.push((line + 1, shown, match_start, match_end, preview));
                }
            }
            if !hits.is_empty() {
                results.push((file.clone(), hits));
            }
            if total_matches.load(Ordering::Relaxed) >= 3000 {
                break;
            }
        }
        results
    }

    fn project_grep_now(&mut self, pat: &str) {
        if pat.is_empty() {
            return;
        }
        let (root, files) = self.project_root_and_files();
        self.proj_root = Some(root.clone());
        let ci = !pat.chars().any(|c| c.is_uppercase());
        let re = regex::RegexBuilder::new(pat).case_insensitive(ci).build().or_else(|_| regex::RegexBuilder::new(&regex::escape(pat)).case_insensitive(ci).build());
        let Ok(re) = re else {
            self.say("Invalid pattern");
            return;
        };
        use std::sync::atomic::AtomicUsize;
        let total_matches = AtomicUsize::new(0);
        let worker_count = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .min(8)
            .min(files.len().max(1));
        let chunk_size = files.len().div_ceil(worker_count).max(1);
        let result_chunks = std::thread::scope(|scope| {
            let root = &root;
            let re = &re;
            let total_matches = &total_matches;
            let workers: Vec<_> = files
                .chunks(chunk_size)
                .map(|chunk| {
                    scope.spawn(move || Self::grep_chunk(root, chunk, re, total_matches))
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().expect("project grep worker panicked"))
                .collect::<Vec<_>>()
        });

        let mut t = format!("Grep for /{pat}/ in {}\n\n", root.display());
        let mut m = vec![LineMeta::None, LineMeta::None];
        let mut popup_entries = Vec::new();
        let mut count = 0;
        let mut nfiles = 0;
        'results: for chunk in result_chunks {
            for (file, hits) in chunk {
                if hits.is_empty() {
                    continue;
                }
                nfiles += 1;
                for (line, shown, match_start, match_end, preview) in hits {
                    let label = format!("{file}:{line}: {shown}");
                    t.push_str(&format!("{label}\n"));
                    let meta = LineMeta::Grep {
                        path: file.clone(),
                        line,
                        match_start,
                        match_end,
                    };
                    popup_entries.push((label, meta.clone(), preview));
                    m.push(meta);
                    count += 1;
                    if count >= 3000 {
                        t.push_str("... (truncated at 3000 matches)\n");
                        m.push(LineMeta::None);
                        break 'results;
                    }
                }
            }
        }
        if count == 0 {
            self.say(format!("No matches for /{pat}/"));
            return;
        }
        let previous_buffer = self.cur;
        self.open_special("*grep*", BufKind::Grep, &t, m, false);
        self.grep_fresh = true;
        let grep_index = self.cur;
        self.bufs[grep_index].cursor = Pos::new(2, 0);
        self.switch_to(previous_buffer);
        let choices = popup_entries
            .iter()
            .map(|(label, _, _)| label.clone())
            .collect();
        let label = format!("Grep {count} in {nfiles} files: ");
        self.start_prompt(Prompt::new(
            &label,
            PKind::ProjGrepResults { root, entries: popup_entries },
            Some(choices),
        ));
    }

    fn next_error(&mut self, down: bool) {
        let gi = self
            .bufs
            .get(self.cur)
            .filter(|buffer| matches!(buffer.kind, BufKind::Grep | BufKind::Run))
            .map(|_| self.cur)
            .or_else(|| self.bufs.iter().rposition(|buffer| matches!(buffer.kind, BufKind::Grep | BufKind::Run)));
        let Some(gi) = gi else {
            self.say("No grep or compilation results");
            return;
        };
        let g = &self.bufs[gi];
        let cur = g.cursor.line;
        let is_hit = |i: usize| matches!(g.meta.get(i), Some(LineMeta::Grep { .. }));
        let n = g.meta.len();
        let found = if down {
            let start = if self.grep_fresh { cur } else { cur + 1 };
            (start..n).find(|&i| is_hit(i))
        } else {
            (0..cur).rev().find(|&i| is_hit(i))
        };
        let Some(i) = found else {
            self.say("No more matches");
            return;
        };
        self.grep_fresh = false;
        let Some(LineMeta::Grep { path, line, .. }) = self.bufs[gi].meta.get(i).cloned() else { return };
        self.bufs[gi].cursor = Pos::new(i, 0);
        let total = self.bufs[gi].meta.iter().filter(|m| matches!(m, LineMeta::Grep { .. })).count();
        let k = self.bufs[gi].meta[..=i].iter().filter(|m| matches!(m, LineMeta::Grep { .. })).count();
        let root = self.proj_root.clone().unwrap_or_else(|| self.cwd.clone());
        self.visit_file_line(&root.join(&path), line);
        self.say(format!("{path}:{line} ({k}/{total})"));
    }
}
