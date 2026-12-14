// Included into editor.rs: the Emacs command set.

impl Editor {
    fn lsp_manager_cmd(&mut self) {
        let choices = crate::lsp::SERVERS.iter().map(|server| {
            let status = if crate::lsp::executable(server).is_some() { "installed" } else { "not installed" };
            format!("{} — {} ({})", server.id, status, server.language)
        }).collect();
        self.start_prompt(Prompt::new("LSP servers: ", PKind::LspServer, Some(choices)));
    }

    fn lsp_server_selected(&mut self, choice: &str) {
        let id = choice.split_whitespace().next().unwrap_or_default();
        if !crate::lsp::SERVERS.iter().any(|server| server.id == id) {
            self.say("Unknown language server");
            return;
        }
        let actions = vec!["Install / update".to_string(), "Activate for current file".to_string()];
        self.start_prompt(Prompt::new(
            &format!("{id}: "),
            PKind::LspServerAction { server_id: id.to_string() },
            Some(actions),
        ));
    }

    fn lsp_server_action(&mut self, server_id: &str, action: &str) {
        match action {
            "Install / update" => {
                if self.lsp_install.is_some() {
                    self.say("A language-server installation is already running");
                    return;
                }
                self.lsp_install = Some(PendingLspInstall {
                    server_id: server_id.to_string(),
                    receiver: crate::lsp::install_server(server_id),
                });
                self.say(format!("Installing/updating {server_id}..."));
            }
            "Activate for current file" => self.lsp_activate_server(server_id),
            _ => self.say("Unknown language-server action"),
        }
    }

    fn lsp_toggle(&mut self) {
        if self.lsp_session.is_some() {
            self.lsp_stop_session();
            self.say("LSP disabled");
            return;
        }
        let Some(server) = self.buf().path.as_deref().and_then(crate::lsp::server_for_path) else {
            self.say("No LSP server is configured for this file type");
            return;
        };
        self.lsp_activate_server(server.id);
    }

    fn lsp_stop_session(&mut self) {
        if let Some(session) = self.lsp_session.take() {
            for path in self.lsp_open_documents.keys() {
                if let Ok(uri) = crate::lsp::file_uri(path) {
                    let _ = session.notify("textDocument/didClose", serde_json::json!({
                        "textDocument":{"uri":uri}
                    }));
                }
            }
        }
        self.lsp_ready = false;
        self.lsp_open_documents.clear();
        self.lsp_requests.clear();
        self.lsp_diagnostics.clear();
        self.lsp_float = None;
    }

    fn lsp_activate_server(&mut self, server_id: &str) {
        let Some(server) = crate::lsp::SERVERS.iter().find(|server| server.id == server_id) else {
            self.say("Unknown language server");
            return;
        };
        let Some(path) = self.buf().path.clone() else {
            self.say("Save the current file before activating LSP");
            return;
        };
        if !crate::lsp::server_supports_path(server, &path) {
            self.say(format!("{} does not support this file type", server.label));
            return;
        }
        let Some(program) = crate::lsp::executable(server) else {
            self.say(format!("{} is not installed; use M-x lsp-servers", server.label));
            return;
        };
        let root = self.lsp_workspace_root(&path);
        self.lsp_stop_session();
        self.lsp_session = Some(crate::lsp::Session::start(server, program, root.clone()));
        self.say(format!("Starting {} for {}", server.label, root.display()));
    }

    fn lsp_workspace_root(&self, path: &Path) -> PathBuf {
        if let Some(root) = self.active_workspace_root() {
            return root.to_path_buf();
        }
        let start = path.parent().unwrap_or(path);
        start.ancestors().find(|directory| {
            [".git", "Cargo.toml", "go.mod", "package.json", "pyproject.toml", "tsconfig.json"]
                .iter()
                .any(|marker| directory.join(marker).exists())
        }).unwrap_or(start).to_path_buf()
    }

    fn lsp_send_cursor_request(&mut self, kind: LspRequestKind, method: &str) {
        if !self.lsp_ready {
            self.say("LSP is not active; use M-x lsp to enable it");
            return;
        }
        self.sync_lsp_document();
        let Some(path) = self.buf().path.clone() else {
            self.say("LSP requires a file-backed buffer");
            return;
        };
        if self
            .lsp_session
            .as_ref()
            .and_then(|session| crate::lsp::server_for_path_with_id(&path, &session.server_id))
            .is_none()
        {
            self.say("No active language server supports this file");
            return;
        }
        let Ok(uri) = crate::lsp::file_uri(&path) else {
            self.say("Could not encode the current file path for LSP");
            return;
        };
        let line = self.buf().cursor.line;
        let text = self.buf().line_text(line).unwrap_or_default();
        let character = text.chars().take(self.buf().cursor.col).map(char::len_utf16).sum::<usize>();
        let params = serde_json::json!({
            "textDocument":{"uri":uri},
            "position":{"line":line,"character":character}
        });
        let Some(session) = self.lsp_session.as_mut() else { return };
        match session.request(method, params) {
            Ok(id) => {
                self.lsp_requests.insert(id, (kind, path));
                self.say(format!("LSP: {method}..."));
            }
            Err(error) => self.say(error),
        }
    }

    pub(crate) fn lsp_definition_or_fallback(&mut self, global: bool) {
        if self.lsp_ready {
            self.lsp_send_cursor_request(LspRequestKind::Definition, "textDocument/definition");
        } else {
            self.vim_jump_declaration(global);
        }
    }

    pub(crate) fn lsp_hover(&mut self) {
        self.lsp_send_cursor_request(LspRequestKind::Hover, "textDocument/hover");
    }

    pub(crate) fn lsp_signature_help(&mut self) {
        self.lsp_send_cursor_request(LspRequestKind::Signature, "textDocument/signatureHelp");
    }

    fn lsp_diagnostics_cmd(&mut self) {
        if self.lsp_diagnostics.is_empty() {
            self.say("No LSP diagnostics");
            return;
        }
        let mut entries = Vec::new();
        for (path, diagnostics) in &self.lsp_diagnostics {
            for diagnostic in diagnostics {
                let line = diagnostic.pointer("/range/start/line").and_then(serde_json::Value::as_u64).unwrap_or(0) + 1;
                let severity = match diagnostic.get("severity").and_then(serde_json::Value::as_u64) {
                    Some(1) => "error",
                    Some(2) => "warning",
                    Some(3) => "info",
                    Some(4) => "hint",
                    _ => "diagnostic",
                };
                let message = diagnostic.get("message").and_then(serde_json::Value::as_str).unwrap_or("");
                entries.push(format!("{}:{line}: [{severity}] {message}", path.display()));
            }
        }
        self.open_special("*LSP Diagnostics*", BufKind::Help, &entries.join("\n"), Vec::new(), false);
    }

    fn lsp_diagnostic_float(&mut self) {
        let Some(path) = self.buf().path.clone() else {
            self.say("LSP diagnostics require a file-backed buffer");
            return;
        };
        let line = self.buf().cursor.line;
        let diagnostics = self.lsp_diagnostics.get(&path).into_iter().flatten()
            .filter(|diagnostic| {
                let start = diagnostic.pointer("/range/start/line").and_then(serde_json::Value::as_u64).unwrap_or(u64::MAX);
                let end = diagnostic.pointer("/range/end/line").and_then(serde_json::Value::as_u64).unwrap_or(start);
                start <= line as u64 && line as u64 <= end
            })
            .map(|diagnostic| {
                let severity = match diagnostic.get("severity").and_then(serde_json::Value::as_u64) {
                    Some(1) => "Error",
                    Some(2) => "Warning",
                    Some(3) => "Info",
                    Some(4) => "Hint",
                    _ => "Diagnostic",
                };
                let source = diagnostic.get("source").and_then(serde_json::Value::as_str)
                    .map(|source| format!(" ({source})")).unwrap_or_default();
                format!("{severity}{source}: {}", diagnostic.get("message").and_then(serde_json::Value::as_str).unwrap_or(""))
            })
            .collect::<Vec<_>>();
        if diagnostics.is_empty() {
            self.say("No diagnostics on this line");
        } else {
            self.lsp_float = Some(diagnostics);
        }
    }

    fn poll_lsp(&mut self) -> bool {
        let Some(session) = self.lsp_session.as_ref() else { return false };
        let mut events = Vec::new();
        for _ in 0..64 {
            match session.events.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    events.push(crate::lsp::Event::Failure("Language-server event channel closed".into()));
                    break;
                }
            }
        }
        let mut redraw = false;
        for event in events {
            match event {
                crate::lsp::Event::Ready => {
                    self.lsp_ready = true;
                    self.say(format!("LSP ready: {}", self.lsp_session.as_ref().map(|session| session.server_id.as_str()).unwrap_or("server")));
                    redraw = true;
                }
                crate::lsp::Event::Failure(error) => {
                    self.lsp_ready = false;
                    self.say(format!("LSP error: {error}"));
                    redraw = true;
                }
                crate::lsp::Event::Stopped => {
                    self.lsp_ready = false;
                    self.lsp_session = None;
                    self.lsp_open_documents.clear();
                    self.lsp_diagnostics.clear();
                    self.lsp_float = None;
                    redraw = true;
                }
                crate::lsp::Event::Diagnostics { uri, items } => {
                    if let Ok(url) = url::Url::parse(&uri)
                        && let Ok(path) = url.to_file_path()
                    {
                        if items.is_empty() {
                            self.lsp_diagnostics.remove(&path);
                        } else {
                            self.lsp_diagnostics.insert(path, items);
                        }
                    }
                    redraw = true;
                }
                crate::lsp::Event::Response { id, result } => {
                    if let Some((kind, path)) = self.lsp_requests.remove(&id) {
                        self.lsp_handle_response(kind, &path, result);
                        redraw = true;
                    }
                }
            }
        }
        redraw
    }

    fn lsp_handle_response(&mut self, kind: LspRequestKind, source: &Path, result: serde_json::Value) {
        if result.get("error").is_some_and(|error| !error.is_null()) {
            self.say(format!("LSP request failed: {}", result["error"]));
            return;
        }
        let result = result.get("result").cloned().unwrap_or(result);
        match kind {
            LspRequestKind::Definition => {
                let location = result.as_array().and_then(|items| items.first()).cloned().unwrap_or(result);
                let uri = location.get("uri")
                    .or_else(|| location.get("targetUri"))
                    .and_then(serde_json::Value::as_str);
                let range = location.get("range")
                    .or_else(|| location.get("targetSelectionRange"))
                    .or_else(|| location.get("targetRange"));
                let Some(uri) = uri else { self.say("LSP: no definition found"); return };
                let Some(range) = range else { self.say("LSP returned a definition without a range"); return };
                let Some(line) = range.pointer("/start/line").and_then(serde_json::Value::as_u64) else {
                    self.say("LSP returned an invalid definition position");
                    return;
                };
                let character = range.pointer("/start/character").and_then(serde_json::Value::as_u64).unwrap_or(0) as usize;
                let Ok(url) = url::Url::parse(uri) else { self.say("LSP returned an invalid definition URI"); return };
                let Ok(path) = url.to_file_path() else { self.say("LSP definition is not a local file"); return };
                self.find_file(&path.to_string_lossy());
                let text = self.buf().line_text(line as usize).unwrap_or_default();
                let column = char_column_from_utf16(&text, character);
                self.goto_line_in_cur(line as usize + 1, column);
            }
            LspRequestKind::Hover => {
                let contents = result.pointer("/contents").map(hover_contents).unwrap_or_default();
                if contents.trim().is_empty() {
                    self.say("LSP: no documentation available");
                } else {
                    let meta = hover_code_meta(&contents, source);
                    self.open_special("*LSP Hover*", BufKind::Help, &contents, meta, false);
                    if let Some(highlighter) = Highlighter::by_name("Markdown") {
                        self.buf_mut().hl = highlighter;
                    }
                }
            }
            LspRequestKind::Signature => {
                let signatures = result.get("signatures").and_then(serde_json::Value::as_array);
                let Some(signatures) = signatures else { self.say("LSP: no signature information"); return };
                let active = result.get("activeSignature").and_then(serde_json::Value::as_u64).unwrap_or(0) as usize;
                let Some(signature) = signatures.get(active.min(signatures.len().saturating_sub(1))) else {
                    self.say("LSP: no signature information");
                    return;
                };
                let mut lines = vec![signature.get("label").and_then(serde_json::Value::as_str).unwrap_or("").to_string()];
                if let Some(documentation) = signature.get("documentation") {
                    let text = hover_contents(documentation);
                    if !text.trim().is_empty() { lines.push(String::new()); lines.extend(text.lines().map(str::to_string)); }
                }
                if let Some(parameters) = signature.get("parameters").and_then(serde_json::Value::as_array) {
                    let active = result.get("activeParameter").and_then(serde_json::Value::as_u64).unwrap_or(0) as usize;
                    if let Some(parameter) = parameters.get(active)
                        && let Some(documentation) = parameter.get("documentation")
                    {
                        let text = hover_contents(documentation);
                        if !text.trim().is_empty() { lines.push(String::new()); lines.extend(text.lines().map(str::to_string)); }
                    }
                }
                self.open_special("*LSP Signature*", BufKind::Help, &lines.join("\n"), Vec::new(), false);
            }
        }
    }

    fn sync_lsp_document(&mut self) -> bool {
        if !self.lsp_ready { return false; }
        let Some(session) = self.lsp_session.as_ref() else { return false };
        let buffer = self.buf();
        if buffer.kind != BufKind::File { return false; }
        let Some(path) = buffer.path.clone() else { return false };
        let Some(server) = crate::lsp::server_for_path_with_id(&path, &session.server_id) else {
            return false;
        };
        let Ok(uri) = crate::lsp::file_uri(&path) else { return false };
        let version = buffer.version.max(1);
        let text = buffer.text();
        let existing = self.lsp_open_documents.get(&path).copied();
        if existing.is_some_and(|(_, old_version)| old_version == version) { return false; }
        let method = if existing.is_some() { "textDocument/didChange" } else { "textDocument/didOpen" };
        let params = if method == "textDocument/didOpen" {
            serde_json::json!({"textDocument":{"uri":uri,"languageId":crate::lsp::language_id(server, &path),"version":version,"text":text}})
        } else {
            serde_json::json!({"textDocument":{"uri":uri,"version":version},"contentChanges":[{"text":text}]})
        };
        if session.notify(method, params).is_ok() {
            self.lsp_open_documents.insert(path, (self.cur, version));
            return true;
        }
        false
    }

    fn lsp_did_save(&mut self) {
        if !self.lsp_ready {
            return;
        }
        self.sync_lsp_document();
        let Some(path) = self.buf().path.clone() else { return };
        if self
            .lsp_session
            .as_ref()
            .and_then(|session| crate::lsp::server_for_path_with_id(&path, &session.server_id))
            .is_none()
        {
            return;
        }
        let Ok(uri) = crate::lsp::file_uri(&path) else { return };
        let text = self.buf().text();
        if let Some(session) = self.lsp_session.as_ref() {
            let _ = session.notify("textDocument/didSave", serde_json::json!({
                "textDocument":{"uri":uri},
                "text":text
            }));
        }
    }

    fn poll_lsp_install(&mut self) -> bool {
        let Some(job) = self.lsp_install.as_ref() else { return false };
        match job.receiver.try_recv() {
            Ok(result) => {
                let server_id = job.server_id.clone();
                self.lsp_install = None;
                match result {
                    Ok(message) => self.say(format!("{server_id}: {message}")),
                    Err(error) => self.say(format!("Could not install {server_id}: {error}")),
                }
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                let server_id = job.server_id.clone();
                self.lsp_install = None;
                self.say(format!("Installer for {server_id} stopped unexpectedly"));
                true
            }
        }
    }

    // ----------------------------------------------------------- movement
    fn forward_char(&mut self) {
        let b = self.buf_mut();
        match b.next_pos(b.cursor) {
            Some(p) => b.cursor = p,
            None => self.say("End of buffer"),
        }
    }
    fn backward_char(&mut self) {
        let b = self.buf_mut();
        match b.prev_pos(b.cursor) {
            Some(p) => b.cursor = p,
            None => self.say("Beginning of buffer"),
        }
    }
    pub fn next_line(&mut self) {
        let b = self.buf_mut();
        if b.cursor.line + 1 >= b.line_count() {
            b.cursor = b.end();
            self.say("End of buffer");
            return;
        }
        let goal = *b.goal.get_or_insert(b.cursor.col);
        b.cursor.line += 1;
        b.cursor.col = goal.min(b.line_len(b.cursor.line));
    }
    pub fn previous_line(&mut self) {
        let b = self.buf_mut();
        if b.cursor.line == 0 {
            b.cursor.col = 0;
            self.say("Beginning of buffer");
            return;
        }
        let goal = *b.goal.get_or_insert(b.cursor.col);
        b.cursor.line -= 1;
        b.cursor.col = goal.min(b.line_len(b.cursor.line));
    }
    fn bol(&mut self) {
        self.buf_mut().cursor.col = 0;
    }
    fn eol(&mut self) {
        let b = self.buf_mut();
        b.cursor.col = b.line_len(b.cursor.line);
    }
    fn fwd_word(&mut self) {
        let b = self.buf_mut();
        b.cursor = b.forward_word(b.cursor);
    }
    fn bwd_word(&mut self) {
        let b = self.buf_mut();
        b.cursor = b.backward_word(b.cursor);
    }
    fn bob(&mut self) {
        let b = self.buf_mut();
        b.mark = Some(b.cursor);
        b.mark_active = false;
        b.cursor = Pos::default();
    }
    fn eob(&mut self) {
        let b = self.buf_mut();
        b.mark = Some(b.cursor);
        b.mark_active = false;
        b.cursor = b.end();
    }
    fn page(&self) -> usize {
        self.text_h.saturating_sub(2).max(1)
    }
    fn scroll_down(&mut self) {
        let page = self.page();
        let b = self.buf_mut();
        let last = b.line_count() - 1;
        if b.cursor.line >= last {
            self.say("End of buffer");
            return;
        }
        let goal = *b.goal.get_or_insert(b.cursor.col);
        b.top = (b.top + page).min(last);
        b.cursor.line = (b.cursor.line + page).min(last);
        b.cursor.col = goal.min(b.line_len(b.cursor.line));
    }
    fn scroll_up(&mut self) {
        let page = self.page();
        let b = self.buf_mut();
        if b.cursor.line == 0 {
            self.say("Beginning of buffer");
            return;
        }
        let goal = *b.goal.get_or_insert(b.cursor.col);
        b.top = b.top.saturating_sub(page);
        b.cursor.line = b.cursor.line.saturating_sub(page);
        b.cursor.col = goal.min(b.line_len(b.cursor.line));
    }
    fn recenter(&mut self) {
        let h = self.text_h;
        let b = self.buf_mut();
        b.top = b.cursor.line.saturating_sub(h / 2);
    }
    fn goto_line_cmd(&mut self) {
        self.start_prompt(Prompt::new("Goto line: ", PKind::Goto, None));
    }
    fn back_to_indentation(&mut self) {
        let b = self.buf_mut();
        b.cursor.col = b.indent_of(b.cursor.line).chars().count();
    }
    fn forward_paragraph(&mut self) {
        let b = self.buf_mut();
        let n = b.line_count();
        let mut i = b.cursor.line;
        while i < n && b.line_text(i).is_some_and(|line| line.trim().is_empty()) {
            i += 1;
        }
        while i < n && b.line_text(i).is_some_and(|line| !line.trim().is_empty()) {
            i += 1;
        }
        b.cursor = if i >= n { b.end() } else { Pos::new(i, 0) };
    }
    fn backward_paragraph(&mut self) {
        let b = self.buf_mut();
        let mut i = b.cursor.line as isize;
        while i >= 0 && b.line_text(i as usize).is_some_and(|line| line.trim().is_empty()) {
            i -= 1;
        }
        while i >= 0 && b.line_text(i as usize).is_some_and(|line| !line.trim().is_empty()) {
            i -= 1;
        }
        b.cursor = Pos::new(i.max(0) as usize, 0);
    }

    // ------------------------------------------------------------ editing
    fn self_insert(&mut self) {
        let Some(c) = self.last_char else { return };
        let b = self.buf_mut();
        let p = b.cursor;
        let e = b.insert(p, &c.to_string());
        b.cursor = e;
    }

    fn indent_unit_str(&self) -> String {
        let b = self.buf();
        if b.use_tabs { "\t".to_string() } else { " ".repeat(b.indent_unit) }
    }

    fn newline(&mut self) {
        if self.auto_indent {
            self.newline_indent();
        } else {
            let b = self.buf_mut();
            let p = b.cursor;
            let e = b.insert(p, "\n");
            b.cursor = e;
        }
    }

    fn newline_indent(&mut self) {
        let unit = self.indent_unit_str();
        let python = self.buf().hl.name == "Python";
        let b = self.buf_mut();
        let p = b.cursor;
        let line: Vec<char> = b.line_text(p.line).unwrap_or_default().chars().collect();
        let lead: String = line.iter().take_while(|c| **c == ' ' || **c == '\t').take(p.col).collect();
        let before: String = line[..p.col].iter().collect();
        let t = before.trim_end();
        let opener = t.ends_with('{') || t.ends_with('(') || t.ends_with('[') || (python && t.ends_with(':'));
        let next = line.get(p.col).copied();
        let closer = matches!((t.chars().last(), next), (Some('{'), Some('}')) | (Some('('), Some(')')) | (Some('['), Some(']')));
        if closer {
            let text = format!("\n{lead}{unit}\n{lead}");
            let e = b.insert(p, &text);
            b.cursor = Pos::new(p.line + 1, lead.chars().count() + unit.chars().count());
            let _ = e;
        } else {
            let ind = if opener { format!("{lead}{unit}") } else { lead };
            let text = format!("\n{ind}");
            // don't leave trailing whitespace behind on whitespace-only lines
            let e = b.insert(p, &text);
            b.cursor = e;
        }
    }

    fn open_line(&mut self) {
        let b = self.buf_mut();
        let p = b.cursor;
        b.insert(p, "\n");
        b.cursor = p;
    }

    fn delete_char(&mut self) {
        let b = self.buf_mut();
        match b.next_pos(b.cursor) {
            Some(n) => b.delete(b.cursor, n),
            None => self.say("End of buffer"),
        }
    }

    fn delete_backward(&mut self) {
        let b = self.buf_mut();
        match b.prev_pos(b.cursor) {
            Some(p) => {
                b.delete(p, b.cursor);
                b.cursor = p;
            }
            None => self.say("Beginning of buffer"),
        }
    }

    pub fn kill(&mut self, text: &str, prepend: bool) {
        if text.is_empty() {
            return;
        }
        if self.prev_kill && !self.kill_ring.is_empty() {
            let last = self.kill_ring.last_mut().unwrap();
            if prepend {
                *last = format!("{text}{last}");
            } else {
                last.push_str(text);
            }
        } else {
            self.kill_ring.push(text.to_string());
            if self.kill_ring.len() > 100 {
                self.kill_ring.remove(0);
            }
        }
        self.clip = self.kill_ring.last().cloned();
        if let Some(c) = &self.clip {
            crate::clipboard::set_clipboard(c);
        }
        self.this_kill = true;
    }

    fn kill_line(&mut self) {
        let b = self.buf();
        let p = b.cursor;
        let len = b.line_len(p.line);
        let end = if p.col < len {
            Pos::new(p.line, len)
        } else if p.line + 1 < b.line_count() {
            Pos::new(p.line + 1, 0)
        } else {
            self.say("End of buffer");
            return;
        };
        let text = b.text_in(p, end);
        self.buf_mut().delete(p, end);
        self.kill(&text, false);
    }

    fn kill_word(&mut self) {
        let b = self.buf();
        let p = b.cursor;
        let e = b.forward_word(p);
        let text = b.text_in(p, e);
        self.buf_mut().delete(p, e);
        self.kill(&text, false);
    }

    fn backward_kill_word(&mut self) {
        let b = self.buf();
        let p = b.cursor;
        let s = b.backward_word(p);
        let text = b.text_in(s, p);
        let bm = self.buf_mut();
        bm.delete(s, p);
        bm.cursor = s;
        self.kill(&text, true);
    }

    fn kill_region(&mut self) {
        let b = self.buf();
        let Some(m) = b.mark else {
            self.say("The mark is not set now, so there is no region");
            return;
        };
        let p = b.cursor;
        let (a, e) = if m <= p { (m, p) } else { (p, m) };
        let text = b.text_in(a, e);
        let bm = self.buf_mut();
        bm.delete(a, e);
        bm.cursor = a;
        bm.mark_active = false;
        self.kill(&text, false);
    }

    fn copy_region(&mut self) {
        let b = self.buf();
        let Some(m) = b.mark else {
            self.say("The mark is not set now, so there is no region");
            return;
        };
        let text = b.text_in(m, b.cursor);
        self.buf_mut().mark_active = false;
        let pk = self.prev_kill;
        self.prev_kill = false;
        self.kill(&text, false);
        self.prev_kill = pk;
        self.this_kill = false;
        self.say("Region copied");
    }

    fn insert_yank(&mut self, t: &str) {
        let b = self.buf_mut();
        let p = b.cursor;
        let e = b.insert(p, t);
        b.cursor = e;
        b.mark = Some(p);
        b.mark_active = false;
        self.yank_span = Some((p, e));
    }

    fn yank(&mut self) {
        if let Some(sys) = crate::clipboard::get_clipboard() {
            if self.kill_ring.last().map(|s| s.as_str()) != Some(&sys) {
                self.kill_ring.push(sys);
                if self.kill_ring.len() > 100 {
                    self.kill_ring.remove(0);
                }
            }
        }
        let Some(t) = self.kill_ring.last().cloned() else {
            self.say("Kill ring is empty");
            return;
        };
        self.yank_n = 0;
        self.insert_yank(&t);
    }

    fn yank_pop(&mut self) {
        let (true, Some((a, e))) = (matches!(self.last_cmd.as_str(), "yank" | "yank-pop"), self.yank_span) else {
            self.say("Previous command was not a yank");
            return;
        };
        let n = self.kill_ring.len();
        self.yank_n = (self.yank_n + 1) % n;
        let t = self.kill_ring[n - 1 - self.yank_n].clone();
        let b = self.buf_mut();
        b.delete(a, e);
        b.cursor = a;
        self.insert_yank(&t);
    }

    fn set_mark(&mut self) {
        let b = self.buf_mut();
        b.mark = Some(b.cursor);
        b.mark_active = true;
        self.say("Mark set");
    }

    fn exchange_mark(&mut self) {
        let b = self.buf_mut();
        if let Some(m) = b.mark {
            b.mark = Some(b.cursor);
            b.cursor = b.clamp(m);
            b.mark_active = true;
        } else {
            self.say("No mark set in this buffer");
        }
    }

    fn mark_whole(&mut self) {
        let b = self.buf_mut();
        b.mark = Some(b.end());
        b.cursor = Pos::default();
        b.mark_active = true;
    }

    fn transpose_chars(&mut self) {
        let b = self.buf_mut();
        let p = b.cursor;
        let len = b.line_len(p.line);
        let (a, e) = if p.col >= len {
            if len < 2 {
                return;
            }
            (len - 2, len)
        } else if p.col == 0 {
            return;
        } else {
            (p.col - 1, p.col + 1)
        };
        let s = b.text_in(Pos::new(p.line, a), Pos::new(p.line, e));
        let sw: String = s.chars().rev().collect();
        b.replace(Pos::new(p.line, a), Pos::new(p.line, e), &sw);
        b.cursor = Pos::new(p.line, e);
    }

    fn case_word(&mut self, mode: u8) {
        let b = self.buf_mut();
        let p = b.cursor;
        let e = b.forward_word(p);
        let t = b.text_in(p, e);
        let new: String = match mode {
            0 => t.to_uppercase(),
            1 => t.to_lowercase(),
            _ => {
                let mut first = true;
                t.chars()
                    .map(|c| {
                        if c.is_alphanumeric() && first {
                            first = false;
                            c.to_uppercase().collect::<String>()
                        } else {
                            c.to_lowercase().collect::<String>()
                        }
                    })
                    .collect()
            }
        };
        let end = b.replace(p, e, &new);
        b.cursor = end;
    }

    fn ws_around(&self) -> (Pos, Pos) {
        let b = self.buf();
        let p = b.cursor;
        let chars: Vec<char> = b.line_text(p.line).unwrap_or_default().chars().collect();
        let (mut s, mut e) = (p.col, p.col);
        while s > 0 && (chars[s - 1] == ' ' || chars[s - 1] == '\t') {
            s -= 1;
        }
        while e < chars.len() && (chars[e] == ' ' || chars[e] == '\t') {
            e += 1;
        }
        (Pos::new(p.line, s), Pos::new(p.line, e))
    }

    fn delete_horizontal_space(&mut self) {
        let (s, e) = self.ws_around();
        let b = self.buf_mut();
        b.delete(s, e);
        b.cursor = s;
    }

    fn just_one_space(&mut self) {
        let (s, e) = self.ws_around();
        let b = self.buf_mut();
        let end = b.replace(s, e, " ");
        b.cursor = end;
    }

    fn delete_indentation(&mut self) {
        let b = self.buf_mut();
        let l = b.cursor.line;
        if l == 0 {
            return;
        }
        let prev_len = b.line_len(l - 1);
        let ws = b.indent_of(l).chars().count();
        let empty_after = b.line_len(l) == ws;
        let sep = if prev_len == 0 || empty_after { "" } else { " " };
        b.replace(Pos::new(l - 1, prev_len), Pos::new(l, ws), sep);
        b.cursor = Pos::new(l - 1, prev_len);
    }

    fn region_lines(&self) -> Option<(usize, usize)> {
        let b = self.buf();
        let m = b.mark?;
        if !b.mark_active {
            return None;
        }
        let (a, e) = if m <= b.cursor { (m, b.cursor) } else { (b.cursor, m) };
        let end = if matches!(self.vim_mode, VimMode::VisualLine | VimMode::VisualBlock) {
            e.line
        } else if e.col == 0 && e.line > a.line {
            e.line - 1
        } else {
            e.line
        };
        Some((a.line, end))
    }

    fn indent_tab(&mut self) {
        let unit = self.indent_unit_str();
        if let Some((l0, l1)) = self.region_lines() {
            let b = self.buf_mut();
            for i in l0..=l1 {
                if b.line_len(i) > 0 {
                    b.insert(Pos::new(i, 0), &unit);
                }
            }
            b.cursor = b.clamp(b.cursor);
            return;
        }
        let b = self.buf_mut();
        let p = b.cursor;
        let text = if b.use_tabs {
            "\t".to_string()
        } else {
            let u = b.indent_unit.max(1);
            " ".repeat(u - p.col % u)
        };
        let e = b.insert(p, &text);
        b.cursor = e;
    }

    fn unindent(&mut self) {
        let (l0, l1) = self.region_lines().unwrap_or((self.buf().cursor.line, self.buf().cursor.line));
        let b = self.buf_mut();
        let unit = b.indent_unit;
        for i in l0..=l1 {
            let line = b.line_text(i).unwrap_or_default();
            let n = if line.starts_with('\t') {
                1
            } else {
                line.chars().take(unit).take_while(|c| *c == ' ').count()
            };
            if n > 0 {
                b.delete(Pos::new(i, 0), Pos::new(i, n));
            }
        }
        b.cursor = b.clamp(b.cursor);
    }

    pub(crate) fn comment_dwim(&mut self) {
        let Some(tok) = self.buf().hl.comment_token() else {
            self.say("No comment syntax known for this language");
            return;
        };
        let cur = self.buf().cursor.line;
        let (l0, l1) = self.region_lines().unwrap_or((cur, cur));
        let b = self.buf_mut();
        let idxs: Vec<usize> = (l0..=l1)
            .filter(|&i| b.line_text(i).is_some_and(|line| !line.trim().is_empty()))
            .collect();
        if idxs.is_empty() {
            return;
        }
        let tlen = tok.chars().count();
        if idxs.iter().all(|&i| b.line_text(i).is_some_and(|line| line.trim_start().starts_with(tok))) {
            for &i in &idxs {
                let ws = b.indent_of(i).chars().count();
                let after = b.line_text(i).and_then(|line| line.chars().nth(ws + tlen));
                let n = tlen + usize::from(after == Some(' '));
                b.delete(Pos::new(i, ws), Pos::new(i, ws + n));
            }
        } else {
            let col = idxs.iter().map(|&i| b.indent_of(i).chars().count()).min().unwrap_or(0);
            for &i in &idxs {
                b.insert(Pos::new(i, col), &format!("{tok} "));
            }
        }
        b.cursor = b.clamp(b.cursor);
        b.mark_active = false;
    }

    fn delete_trailing_ws(&mut self) {
        let b = self.buf_mut();
        let mut n = 0;
        for i in 0..b.line_count() {
            let t = b.line_text(i).unwrap_or_default().trim_end().chars().count();
            let len = b.line_len(i);
            if t < len {
                b.delete(Pos::new(i, t), Pos::new(i, len));
                n += 1;
            }
        }
        b.cursor = b.clamp(b.cursor);
        self.say(format!("Deleted trailing whitespace on {n} line(s)"));
    }

    fn undo_cmd(&mut self) {
        if self.buf_mut().undo() {
            self.say("Undo!");
        } else {
            self.say("No further undo information");
        }
    }
    fn redo_cmd(&mut self) {
        if self.buf_mut().redo() {
            self.say("Redo!");
        } else {
            self.say("Nothing to redo");
        }
    }

    // -------------------------------------------------------- files/buffers
    fn find_file_cmd(&mut self) {
        let dir = self.buf().path.as_ref().and_then(|p| p.parent()).map(|d| d.to_path_buf());
        let pre = match dir {
            Some(d) if d != self.cwd => {
                let rel = d.strip_prefix(&self.cwd).map(|r| r.to_path_buf()).unwrap_or(d);
                format!("{}/", rel.display())
            }
            _ => String::new(),
        };
        let pre = if pre == "/" { pre } else { pre };
        self.start_prompt(Prompt::new("Find file: ", PKind::FindFile, None).with_input(&pre));
    }

    fn save_cmd(&mut self) {
        if self.buf().kind != BufKind::File {
            self.say("Not a file buffer");
        } else if self.buf().path.is_none() {
            self.start_prompt(Prompt::new("Write file: ", PKind::WriteFile, None));
        } else if !self.buf().modified && self.buf().path.as_ref().is_some_and(|p| p.exists()) {
            self.say("(No changes need to be saved)");
        } else {
            self.save_current(None);
        }
    }

    fn write_file_cmd(&mut self) {
        let pre = self.buf().path.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        self.start_prompt(Prompt::new("Write file: ", PKind::WriteFile, None).with_input(&pre));
    }

    fn save_some(&mut self) {
        let mut n = 0;
        let mut errs = 0;
        let mut warnings = Vec::new();
        for i in 0..self.bufs.len() {
            if self.bufs[i].kind == BufKind::File && self.bufs[i].modified && self.bufs[i].path.is_some() {
                match self.save_buffer_at(i, None) {
                    Ok((_, path, warning)) => {
                        n += 1;
                        if let Some(warning) = warning {
                            warnings.push(format!("{}: {warning}", path.display()));
                        }
                    }
                    Err(error) => {
                        errs += 1;
                        warnings.push(format!("{}: save failed ({error})", self.bufs[i].name));
                    }
                }
            }
        }
        self.refresh_git_info();
        let mut message = if errs > 0 {
            format!("Saved {n} buffer(s), {errs} failed")
        } else {
            format!("Saved {n} buffer(s)")
        };
        if !warnings.is_empty() {
            message.push_str(&format!("; {}", warnings.join("; ")));
        }
        self.say(message);
    }

    fn buffer_choices(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        if let Some(p) = self.prev_cur.filter(|p| *p < self.bufs.len() && *p != self.cur) {
            v.push(self.bufs[p].name.clone());
        }
        for (i, b) in self.bufs.iter().enumerate() {
            if i != self.cur && Some(i) != self.prev_cur {
                v.push(b.name.clone());
            }
        }
        v.push(self.bufs[self.cur].name.clone());
        v
    }

    fn switch_buffer_cmd(&mut self) {
        let ch = self.buffer_choices();
        self.start_prompt(Prompt::new("Switch to buffer: ", PKind::Switch, Some(ch)));
    }

    fn kill_buffer_cmd(&mut self) {
        let mut ch = self.buffer_choices();
        let cur = ch.pop().unwrap_or_default();
        ch.insert(0, cur);
        self.start_prompt(Prompt::new("Kill buffer: ", PKind::Kill, Some(ch)));
    }

    fn list_buffers(&mut self) {
        let mut text = String::from(" MR  Name                     Lines  File\n");
        let mut meta = vec![LineMeta::None];
        for b in &self.bufs {
            text.push_str(&format!(
                " {}{}  {:<24} {:>5}  {}\n",
                if b.modified { '*' } else { ' ' },
                if b.read_only { '%' } else { ' ' },
                b.name,
                b.line_count(),
                b.path.as_ref().map(|p| p.display().to_string()).unwrap_or_default()
            ));
            meta.push(LineMeta::Buf(b.name.clone()));
        }
        text.push_str("\n RET switch   d kill   q close\n");
        meta.push(LineMeta::None);
        meta.push(LineMeta::None);
        self.open_special("*Buffers*", BufKind::List, &text, meta, false);
        self.buf_mut().cursor = Pos::new(1, 0);
    }

    fn next_buffer(&mut self) {
        let i = (self.cur + 1) % self.bufs.len();
        self.switch_to(i);
    }
    fn prev_buffer(&mut self) {
        let i = (self.cur + self.bufs.len() - 1) % self.bufs.len();
        self.switch_to(i);
    }

    fn quit_cmd(&mut self) {
        let n = self.bufs.iter().filter(|b| b.kind == BufKind::File && b.modified && b.path.is_some()).count();
        if n > 0 {
            self.mode = Mode::YesNo(YesNo { q: format!("{n} modified buffer(s) not saved; exit anyway? (y or n) "), act: YAct::Quit });
        } else {
            self.quit = true;
        }
    }

    fn dired_cmd(&mut self) {
        let dir = self.dired_current_dir().or_else(|| {
            self.buf().path.as_ref().and_then(|path| path.parent().map(std::path::Path::to_path_buf))
        }).unwrap_or_else(|| self.cwd.clone());
        self.open_dir(&dir);
    }

    fn revert_cmd(&mut self) {
        if self.buf().path.is_some() {
            let i = self.cur;
            self.reload_buffer(i);
            self.say("Reverted");
        }
    }

    fn extended_command(&mut self) {
        if self.command_history.is_empty() {
            self.command_history = std::fs::read_to_string(crate::editor::ow_config_dir().join("command-history"))
                .map(|s| s.lines().map(|line| line.to_string()).collect()).unwrap_or_default();
        }
        let mut names = Vec::new();
        for name in self
            .command_history
            .iter()
            .map(String::as_str)
            .chain(COMMANDS.iter().map(|(name, _)| *name))
        {
            if is_m_x_command(name) && !names.iter().any(|item| item == name) {
                names.push(name.to_string());
            }
        }
        self.start_prompt(Prompt::new("M-x ", PKind::Command, Some(names)));
    }

    fn run_cmd(&mut self) {
        if self.run_rx.is_some() {
            self.say("A command is already running");
            return;
        }
        self.start_prompt(
            Prompt::new("Run command: ", PKind::Run, None).with_input(&self.run_command),
        );
    }

    fn focus_run_window(&mut self) {
        let run_window = self
            .windows
            .iter()
            .find(|window| self.bufs.get(window.buf_idx).is_some_and(|buffer| buffer.kind == BufKind::Run))
            .map(|window| window.id);
        if let Some(window) = run_window {
            self.set_active_window(window);
        } else if self.buf().kind != BufKind::Run {
            self.split_window_below();
            self.set_active_window(self.next_win_id - 1);
        }
    }

    fn run_now(&mut self, command: &str) {
        let command = command.trim();
        if command.is_empty() {
            self.say("No command to run");
            return;
        }
        if self.run_rx.is_some() {
            self.say("A command is already running");
            return;
        }

        self.run_command = command.to_string();
        let root = if let Some(root) = self.active_workspace_root() {
            root.to_path_buf()
        } else if self.buf().kind == BufKind::Dired {
            self.buf().path.clone().unwrap_or_else(|| self.cwd.clone())
        } else {
            self.proj_root
                .clone()
                .or_else(|| self.buf().path.as_ref().and_then(|path| path.parent()).map(Path::to_path_buf))
                .unwrap_or_else(|| self.cwd.clone())
        };
        let command = self.run_command.clone();
        let working_dir = root.clone();
        self.focus_run_window();
        let initial_text = format!(
            "$ {command}\nDirectory: {}\nCommand running... (0.0s)\n",
            root.display()
        );
        self.open_special(
            "*run*",
            BufKind::Run,
            &initial_text,
            vec![LineMeta::None, LineMeta::None, LineMeta::None],
            false,
        );
        self.run_started = Some(Instant::now());
        self.run_elapsed_tenths = 0;
        self.run_output.clear();
        self.grep_fresh = false;

        let (sender, receiver) = mpsc::channel();
        let (stop_sender, stop_receiver) = mpsc::channel();
        self.run_rx = Some(receiver);
        self.run_stop_tx = Some(stop_sender);
        self.run_stopping = false;
        self.run_dir = Some(root);
        std::thread::spawn(move || {
            let mut process = std::process::Command::new("sh");
            process
                .arg("-c")
                .arg(command)
                .current_dir(working_dir)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                process.process_group(0);
            }
            let result = process.spawn().map_err(|error| error.to_string());
            match result {
                Err(error) => {
                    let _ = sender.send(RunEvent::Finished(Err(error), false));
                }
                Ok(mut child) => {
                    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
                        let _ = child.kill();
                        let _ = sender.send(RunEvent::Finished(
                            Err("could not capture command output".to_string()),
                            false,
                        ));
                        return;
                    };
                    let stdout_sender = sender.clone();
                    let stdout_reader = std::thread::spawn(move || {
                        forward_command_output(stdout, stdout_sender);
                    });
                    let stderr_sender = sender.clone();
                    let stderr_reader = std::thread::spawn(move || {
                        forward_command_output(stderr, stderr_sender);
                    });
                    let (result, stopped) = wait_for_run_command(&mut child, &stop_receiver);
                    let stdout_result = stdout_reader.join();
                    let stderr_result = stderr_reader.join();
                    if stdout_result.is_err() || stderr_result.is_err() {
                        let _ = sender.send(RunEvent::Output(
                            "Command output reader stopped unexpectedly".to_string(),
                        ));
                    }
                    let _ = sender.send(RunEvent::Finished(result, stopped));
                }
            }
        });
        self.say(format!("Running: {}", self.run_command));
    }

    fn stop_run(&mut self) {
        if self.run_rx.is_none() {
            self.say("No command is running");
            return;
        }
        if self.run_stopping {
            self.say("Command is already stopping");
            return;
        }
        if self.run_stop_tx.as_ref().is_some_and(|sender| sender.send(()).is_ok()) {
            self.run_stopping = true;
            self.say("Stopping command...");
        } else {
            self.say("Could not stop command");
        }
    }

    fn finish_run(
        &mut self,
        result: Result<std::process::ExitStatus, String>,
        output: &[String],
        root: &Path,
        command: &str,
        elapsed: Duration,
        stopped: bool,
    ) {
        let status = if stopped {
            match result {
                Ok(_) => "Process stopped by user".to_string(),
                Err(error) => format!("Could not stop command: {error}"),
            }
        } else {
            match result {
                Ok(status) => status
                    .code()
                    .map(|code| format!("Process exited with code {code}"))
                    .unwrap_or_else(|| "Process terminated by signal".to_string()),
                Err(error) => format!("Could not start command: {error}"),
            }
        };
        let elapsed_text = format!("Command finished in {:.1}s", elapsed.as_secs_f64());
        let mut text = format!("$ {command}\nDirectory: {}\n\n", root.display());
        let mut meta = vec![LineMeta::None, LineMeta::None, LineMeta::None];
        for line in output {
            text.push_str(line);
            text.push('\n');
            meta.push(command_location(line, root));
        }
        text.push('\n');
        meta.push(LineMeta::None);
        text.push_str(&status);
        text.push('\n');
        meta.push(LineMeta::None);
        text.push_str(&elapsed_text);
        text.push('\n');
        meta.push(LineMeta::None);

        if let Some(index) = self.bufs.iter().position(|buffer| {
            buffer.name == "*run*" && buffer.kind == BufKind::Run
        }) {
            self.bufs[index].set_special(&text, meta);
            let line = self.bufs[index].meta.iter().position(|item| matches!(item, LineMeta::Grep { .. }));
            let cursor = Pos::new(line.unwrap_or(0), 0);
            self.bufs[index].cursor = cursor;
            let top = self.bufs[index].top;
            for window in self.windows.iter_mut().filter(|window| window.buf_idx == index) {
                window.cursor = cursor;
                window.top = top;
            }
            self.grep_fresh = line.is_some();
        } else {
            self.say(format!("Command finished in {:.1}s ({status})", elapsed.as_secs_f64()));
            return;
        }
        self.say(format!("Command finished in {:.1}s ({status})", elapsed.as_secs_f64()));
    }

    fn universal_argument(&mut self) {
        self.arg = Some(self.arg.map(|a| a * 4).unwrap_or(4));
        self.arg_typing = true;
        self.arg_digits = false;
        let a = self.arg.unwrap_or(4);
        self.say(format!("C-u {a}"));
    }

    fn describe_bindings(&mut self) {
        let mut by_cmd: Vec<(&str, Vec<&str>)> = Vec::new();
        for (k, c) in BINDINGS {
            match by_cmd.iter_mut().find(|e| e.0 == *c) {
                Some(e) => e.1.push(k),
                None => by_cmd.push((c, vec![k])),
            }
        }
        by_cmd.sort_by(|a, b| a.0.cmp(b.0));

        let mut t = String::from("OW Editor — Key bindings\n");
        t.push_str("C- = Ctrl | M- = Alt | SPC = Space leader\n\n");

        t.push_str("VIM — NORMAL MODE\n");
        t.push_str("  h / j / k / l       left / down / up / right\n");
        t.push_str("  w / b / e           next word / previous word / word end\n");
        t.push_str("  W / E / B / ge / gE big-word and backward word-end motions\n");
        t.push_str("  gj / gk             move by wrapped screen line\n");
        t.push_str("  gd / gD             LSP definition / current-file text fallback\n");
        t.push_str("  g_ / { / }          last nonblank / previous or next paragraph\n");
        t.push_str("  K / gK              LSP hover / signature help\n");
        t.push_str("  {count}{motion}     repeat a motion (3j, 2w, 5G)\n");
        t.push_str("  0 / ^ / $           line start / first nonblank / line end\n");
        t.push_str("  gg / G              buffer start / buffer end\n");
        t.push_str("  M / zz / zt / zb    cursor to middle / center, top, or bottom of screen\n");
        t.push_str("  C-f / C-b           scroll forward / backward by half a page\n");
        t.push_str("  i / I               insert at cursor / first nonblank\n");
        t.push_str("  a / A               append after cursor / end of line\n");
        t.push_str("  o / O               open line below / above\n");
        t.push_str("  v / V / C-v         visual / visual-line / visual-block mode\n");
        t.push_str("  d/c/y{motion}       delete / change / yank (dd, 3dw, d$, dgg)\n");
        t.push_str("  d/c/y i{object}     inner object (ciw, diw, yi\")\n");
        t.push_str("  d/c/y a{object}     around object (daw, da\", ca(), ya[)\n");
        t.push_str("  ={motion} / ==      reindent lines\n");
        t.push_str("  Objects: w, \", ', `, (), [], {}, <> (nested pairs may span lines)\n");
        t.push_str("  x / D / Y           delete char / to line end / yank line\n");
        t.push_str("  p / P               paste after / before cursor\n");
        t.push_str("  r{char} / R / ~     replace char / replace mode / toggle case\n");
        t.push_str("  gJ / gwip           join without space / reflow paragraph\n");
        t.push_str("  g~ / gu / gU{motion} toggle / lowercase / uppercase through motion\n");
        t.push_str("  U                   restore current line to its previous changed state\n");
        t.push_str("  f/F/t/T{char}       find forward/backward / till char; ; and , repeat\n");
        t.push_str("  m{a-z}, '{a-z}, `{a-z} set/jump to line/jump to exact mark\n");
        t.push_str("  %                   jump to matching (), [] or {} delimiter\n");
        t.push_str("  / ? n N             search forward/backward; repeat / reverse repeat\n");
        t.push_str("  * / #               search word under cursor forward / backward\n");
        t.push_str("  \"{register}        select named register for next yank/delete/paste\n");
        t.push_str("  .                   repeat last Insert-mode change (i/a/o/O/R)\n");
        t.push_str("  C-n                 edit all whole-word occurrences under cursor (multi-cursor)\n");
        t.push_str("  u / C-r             undo / redo\n");
        t.push_str("  C-a                 select whole buffer (VisualLine)\n");
        t.push_str("  C-e                 switch to buffer (same as C-x b)\n");
        t.push_str("  q / @               no Vim macro recording/playback (intentionally unbound)\n");
        t.push_str("  Shift-Left/Right    previous / next buffer\n");
        t.push_str("  H / L               first nonblank / end of line\n\n");

        t.push_str("VIM — INSERT MODE\n");
        t.push_str("  ESC                 return to Normal mode\n");
        t.push_str("  M-a                 accept AI inline suggestion\n");
        t.push_str("  TAB / S-TAB         preview next / previous; otherwise indent / unindent\n");
        t.push_str("  RET                 insert newline with auto-indent\n");
        t.push_str("  ESC                 close suggestions and return to Normal mode\n");
        t.push_str("  Auto-pairs: parentheses, braces, brackets, quotes and angle brackets\n\n");

        t.push_str("VIM — VISUAL MODE\n");
        t.push_str("  h / j / k / l       extend selection by character/line\n");
        t.push_str("  w / b / e           extend by word motions\n");
        t.push_str("  d / x               delete selection\n");
        t.push_str("  c                   change selection and enter Insert\n");
        t.push_str("  y                   yank selection\n");
        t.push_str("  o / O               move active end / corner of selection\n");
        t.push_str("  u / U / ~           lowercase / uppercase / toggle selection case\n");
        t.push_str("  J / K               move selected lines down / up\n");
        t.push_str("  < / >               unindent / indent selection, keep it selected\n");
        t.push_str("  C-v                 enter Visual Block; d/x delete rectangle, y yank rectangle, c change\n");
        t.push_str("  v / V / ESC         exit or switch visual mode\n\n");

        t.push_str("LEADER — SPC\n");
        t.push_str("  SPC f               find file in project\n");
        t.push_str("  SPC r f / SPC r s   recent files / search history\n");
        t.push_str("  SPC a / SPC A       add current file / open quick-file list (d deletes selected)\n");
        t.push_str("  SPC 1-4             jump to quick file 1-4\n");
        t.push_str("  SPC b m / SPC b b   bookmark current file / open bookmarks\n");
        t.push_str("  SPC b d             remove current file from bookmarks\n");
        t.push_str("  SPC SPC             grep in project\n");
        t.push_str("  SPC e               file explorer (Dired)\n");
        t.push_str("  SPC z               toggle left project-tree sidebar (RET expands; files open in new windows)\n");
        t.push_str("  SPC t               open an embedded terminal below\n");
        t.push_str("  C-x o               switch between terminal and editor panes\n");
        t.push_str("  C-x 0               close the terminal pane\n");
        t.push_str("  SPC s               search forward in buffer\n");
        t.push_str("  SPC x               select directory\n");
        t.push_str("  SPC X               select directory from home and set workspace root\n");
        t.push_str("  SPC q               close current buffer\n");
        t.push_str("  SPC l w             toggle line wrap\n");
        t.push_str("  SPC TAB / SPC S-TAB next / previous buffer\n");
        t.push_str("  SPC w w             save buffer\n");
        t.push_str("  SPC w q             close window (or quit if last)\n");
        t.push_str("  SPC w v / SPC w s   vertical / horizontal split\n");
        t.push_str("  SPC w h/j/k/l       switch window\n");
        t.push_str("  SPC w c h/j/k/l     move window left/down/up/right\n");
        t.push_str("  SPC <arrows>        resize window\n");
        t.push_str("  SPC r r             replace word under cursor\n\n");
        t.push_str("  SPC v d             show diagnostics for the current line\n");
        t.push_str("  M-x lsp             activate / deactivate LSP for the current file\n");
        t.push_str("  M-x lsp-servers     install / update a language server\n");
        t.push_str("  M-x lsp-diagnostics list workspace diagnostics\n\n");

        t.push_str("LEADER — GIT (SPC g)\n");
        t.push_str("  SPC g s             repository status\n");
        t.push_str("  SPC g d / SPC g D   file diff / repository diff\n");
        t.push_str("  SPC g l / SPC g L   repository log / file log\n");
        t.push_str("  SPC g b / SPC g B   file blame / line blame\n");
        t.push_str("  SPC g a / SPC g u   stage / unstage file\n");
        t.push_str("  SPC g c / SPC g A   commit / amend commit\n");
        t.push_str("  SPC g o             checkout branch (use -b name to create)\n");
        t.push_str("  SPC g r             restore file from HEAD (confirmation)\n");
        t.push_str("  SPC g n / SPC g p   next / previous hunk\n");
        t.push_str("  SPC g F / SPC g P   pull (fast-forward) / push\n");
        t.push_str("  SPC g z / SPC g S   create stash / list stashes\n");
        t.push_str("  SPC g Z / SPC g X   apply latest stash / drop latest stash\n");
        t.push_str("  SPC g m             open 3-pane merge conflict resolver\n");
        t.push_str("  ]c / [c             next / previous merge-conflict marker\n");
        t.push_str("  SPC g C / SPC g T   resolve current conflict: keep ours / theirs\n");
        t.push_str("Merge resolver: 1 = ours, 2 = incoming, edit result below, Enter = apply, q = cancel.\n\n");

        t.push_str("SQL QUERY BUFFER\n");
        t.push_str("  TAB / S-TAB         cycle SQL keyword and database-table completions\n");
        t.push_str("  M-RET / C-c C-r     execute statement under cursor / selected SQL\n");
        t.push_str("  M-x sql-command     open a database query buffer\n");
        t.push_str("  M-x sql-refresh-schema reload table-name completions\n");
        t.push_str("  M-x sql-stop        cancel the active query\n\n");

        t.push_str("HTTP REQUEST BUFFER\n");
        t.push_str("  M-RET / C-c C-r     send the current request\n");
        t.push_str("  M-x http-command    open a request buffer\n");
        t.push_str("  M-x http-send       send the current request\n");
        t.push_str("  M-x http-stop       cancel the active request\n");
        t.push_str("  M-x http-set-token  set a masked, in-memory Bearer token (empty clears)\n\n");

        t.push_str("EMACS-STYLE COMMANDS (non-navigation)\n");
        t.push_str("  These Ctrl/Alt bindings remain available outside Vim motions.\n\n");
        for (c, ks) in &by_cmd {
            t.push_str(&format!("  {:<30} {}\n", ks.join(", "), c));
        }
        t.push_str("\nOther commands (M-x name):\n\n");
        for (c, _) in COMMANDS {
            if is_m_x_command(c) && !by_cmd.iter().any(|e| e.0 == *c) {
                t.push_str(&format!("  {c}\n"));
            }
        }

        t.push_str("\nDired buffer (C-x d or SPC e; file operations also work in SPC z tree):\n");
        t.push_str("  Navigation: j/k/down/up next/previous line; h/left parent; l/RET/right open\n");
        t.push_str("  gg / G              top / bottom of listing\n");
        t.push_str("  C-f / C-d           page down; C-b / C-u page up\n");
        t.push_str("  %                  create file or directory\n");
        t.push_str("  r / d              rename / delete entry\n");
        t.push_str("  c / x / p          copy / cut / paste entry\n");
        t.push_str("  R / q              refresh / close Dired\n");
        t.push_str("  mouse click        select entry (double-click opens)\n");
        t.push_str("  Copy is repeatable; cut moves the entry on paste.\n\n");

        t.push_str("Git status buffer (C-x g):\n");
        t.push_str("  s / u              stage / unstage entry\n");
        t.push_str("  RET                visit file\n");
        t.push_str("  d / D              diff file / diff all\n");
        t.push_str("  c / C              commit / amend\n");
        t.push_str("  l / b              log / checkout branch\n");
        t.push_str("  x                  discard changes\n");
        t.push_str("  P / F              push / pull\n");
        t.push_str("  g / q              refresh / quit\n");
        t.push_str("Git log buffer: RET show commit. Diff buffers: n/p next/previous hunk.\n\n");

        t.push_str("ISearch (C-s / C-r):\n");
        t.push_str("  C-s / C-r          search forward / backward (repeat to advance)\n");
        t.push_str("  DEL                remove last char from query\n");
        t.push_str("  C-w                append word at point to query\n");
        t.push_str("  RET                finish search; C-g cancel\n\n");

        t.push_str("Query-replace (M-%): y/SPC replace; n/DEL skip; ! replace all; ./stop; q/RET/C-g quit\n\n");
        t.push_str("Minibuffer / Prompt:\n");
        t.push_str("  TAB / S-TAB        next / previous completion\n");
        t.push_str("  C-n / down         next candidate; up previous candidate\n");
        t.push_str("  C-a / home         beginning of input; C-e / end end of input\n");
        t.push_str("  C-b / left         backward char; C-f / right forward char\n");
        t.push_str("  DEL / C-d          delete backward / forward\n");
        t.push_str("  C-k / C-u          kill to end / clear input\n");
        t.push_str("  C-w / M-DEL        kill word backward; C-y yank\n");
        t.push_str("  RET                confirm; C-g / ESC cancel\n");

        self.open_special("*Help*", BufKind::Help, &t, Vec::new(), false);
    }

    fn set_language_cmd(&mut self) {
        self.start_prompt(Prompt::new("Language: ", PKind::SetLang, Some(Highlighter::list_names())));
    }

    fn set_theme_cmd(&mut self) {
        self.start_prompt(Prompt::new("Theme: ", PKind::SetTheme, Some(crate::syntax::theme_names())));
    }

    fn toggle_format_on_save(&mut self) {
        match crate::formatting::format_on_save_enabled() {
            Ok(enabled) => {
                let new_value = !enabled;
                match crate::formatting::set_format_on_save_enabled(new_value) {
                    Ok(()) => self.say(format!(
                        "Automatic formatting on save {}",
                        if new_value { "enabled" } else { "disabled" }
                    )),
                    Err(error) => self.say(format!("Could not update format-on-save: {error}")),
                }
            }
            Err(error) => self.say(format!("Could not read format-on-save: {error}")),
        }
    }
}

const M_X_HIDDEN: &[&str] = &[
    "self-insert-command",
    "forward-char",
    "backward-char",
    "next-line",
    "previous-line",
    "beginning-of-line",
    "end-of-line",
    "forward-word",
    "backward-word",
    "beginning-of-buffer",
    "end-of-buffer",
    "scroll-up-command",
    "scroll-down-command",
    "back-to-indentation",
    "forward-paragraph",
    "backward-paragraph",
    "execute-extended-command",
    "universal-argument",
];

fn is_m_x_command(name: &str) -> bool {
    !M_X_HIDDEN.contains(&name) && COMMANDS.iter().any(|(command, _)| *command == name)
}

fn command_location(line: &str, root: &Path) -> LineMeta {
    static LOCATION: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let location = LOCATION.get_or_init(|| {
        regex::Regex::new(r"^\s*(?:-->\s*)?(.+?):(\d+)(?::\d+)?(?::|$)")
            .expect("valid compilation location pattern")
    });
    let Some(captures) = location.captures(line) else { return LineMeta::None };
    let Some(path) = captures.get(1).map(|capture| PathBuf::from(capture.as_str())) else {
        return LineMeta::None;
    };
    let Some(line_number) = captures.get(2).and_then(|capture| capture.as_str().parse::<usize>().ok()) else {
        return LineMeta::None;
    };
    let path = if path.is_absolute() { path } else { root.join(path) };
    if !path.is_file() {
        return LineMeta::None;
    }

    LineMeta::Grep {
        path: path.to_string_lossy().into_owned(),
        line: line_number,
        match_start: 0,
        match_end: 0,
    }
}

fn forward_command_output<R: std::io::Read + Send + 'static>(
    reader: R,
    sender: std::sync::mpsc::Sender<RunEvent>,
) {
    let mut reader = BufReader::new(reader);
    loop {
        let mut line = Vec::new();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => return,
            Ok(_) => {
                if line.last() == Some(&b'\n') {
                    line.pop();
                }
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                let line = String::from_utf8_lossy(&line).into_owned();
                if sender.send(RunEvent::Output(line)).is_err() {
                    return;
                }
            }
            Err(error) => {
                let _ = sender.send(RunEvent::Output(format!("Command output read error: {error}")));
                return;
            }
        }
    }
}

fn wait_for_run_command(
    child: &mut std::process::Child,
    stop: &Receiver<()>,
) -> (Result<std::process::ExitStatus, String>, bool) {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return (Ok(status), false),
            Err(error) => return (Err(error.to_string()), false),
            Ok(None) => {}
        }

        match stop.recv_timeout(Duration::from_millis(50)) {
            Ok(()) => return (terminate_run_process(child), true),
            Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => {}
        }
    }
}

fn terminate_run_process(
    child: &mut std::process::Child,
) -> Result<std::process::ExitStatus, String> {
    #[cfg(unix)]
    {
        let process_group = child.id() as libc::pid_t;
        let term_result = unsafe { libc::kill(-process_group, libc::SIGTERM) };
        let term_error = if term_result == -1 {
            let error = std::io::Error::last_os_error();
            (error.raw_os_error() != Some(libc::ESRCH)).then(|| error.to_string())
        } else {
            None
        };
        std::thread::sleep(Duration::from_millis(250));

        let kill_result = unsafe { libc::kill(-process_group, libc::SIGKILL) };
        let kill_error = if kill_result == -1 {
            let error = std::io::Error::last_os_error();
            (error.raw_os_error() != Some(libc::ESRCH)).then(|| error.to_string())
        } else {
            None
        };
        if kill_error.is_some() {
            child.kill().map_err(|error| error.to_string())?;
        }
        let status = child.wait().map_err(|error| error.to_string())?;
        if let Some(error) = kill_error.or(term_error) {
            return Err(error);
        }
        Ok(status)
    }
    #[cfg(not(unix))]
    {
        child.kill().map_err(|error| error.to_string())?;
        child.wait().map_err(|error| error.to_string())
    }
}

type Cmd = fn(&mut Editor);

pub static COMMANDS: &[(&str, Cmd)] = &[
    ("self-insert-command", |e| e.self_insert()),
    ("forward-char", |e| e.forward_char()),
    ("backward-char", |e| e.backward_char()),
    ("next-line", |e| e.next_line()),
    ("previous-line", |e| e.previous_line()),
    ("beginning-of-line", |e| e.bol()),
    ("end-of-line", |e| e.eol()),
    ("forward-word", |e| e.fwd_word()),
    ("backward-word", |e| e.bwd_word()),
    ("beginning-of-buffer", |e| e.bob()),
    ("end-of-buffer", |e| e.eob()),
    ("scroll-up-command", |e| e.scroll_up()),
    ("scroll-down-command", |e| e.scroll_down()),
    ("back-to-indentation", |e| e.back_to_indentation()),
    ("forward-paragraph", |e| e.forward_paragraph()),
    ("backward-paragraph", |e| e.backward_paragraph()),
    ("newline", |e| e.newline()),
    ("newline-and-indent", |e| e.newline_indent()),
    ("open-line", |e| e.open_line()),
    ("delete-char", |e| e.delete_char()),
    ("delete-backward-char", |e| e.delete_backward()),
    ("kill-line", |e| e.kill_line()),
    ("kill-word", |e| e.kill_word()),
    ("backward-kill-word", |e| e.backward_kill_word()),
    ("kill-region", |e| e.kill_region()),
    ("kill-ring-save", |e| e.copy_region()),
    ("yank", |e| e.yank()),
    ("yank-pop", |e| e.yank_pop()),
    ("set-mark-command", |e| e.set_mark()),
    ("exchange-point-and-mark", |e| e.exchange_mark()),
    ("mark-whole-buffer", |e| e.mark_whole()),
    ("transpose-chars", |e| e.transpose_chars()),
    ("upcase-word", |e| e.case_word(0)),
    ("downcase-word", |e| e.case_word(1)),
    ("capitalize-word", |e| e.case_word(2)),
    ("delete-horizontal-space", |e| e.delete_horizontal_space()),
    ("just-one-space", |e| e.just_one_space()),
    ("delete-indentation", |e| e.delete_indentation()),
    ("indent-for-tab-command", |e| e.indent_tab()),
    ("unindent", |e| e.unindent()),
    ("comment-dwim", |e| e.comment_dwim()),
    ("delete-trailing-whitespace", |e| e.delete_trailing_ws()),
    ("undo", |e| e.undo_cmd()),
    ("redo", |e| e.redo_cmd()),
    ("quoted-insert", |e| {
        e.quote_next = true;
        e.say("C-q-");
    }),
    ("keyboard-quit", |e| {
        e.buf_mut().mark_active = false;
        e.say("Quit");
    }),
    ("isearch-forward", |e| e.isearch_start(true)),
    ("isearch-backward", |e| e.isearch_start(false)),
    ("query-replace", |e| e.start_prompt(Prompt::new("Query replace: ", PKind::QrFrom, None))),
    ("find-file", |e| e.find_file_cmd()),
    ("run", |e| e.run_cmd()),
    ("stop-run", |e| e.stop_run()),
    ("save-buffer", |e| e.save_cmd()),
    ("write-file", |e| e.write_file_cmd()),
    ("save-some-buffers", |e| e.save_some()),
    ("switch-to-buffer", |e| e.switch_buffer_cmd()),
    ("kill-buffer", |e| e.kill_buffer_cmd()),
    ("list-buffers", |e| e.list_buffers()),
    ("next-buffer", |e| e.next_buffer()),
    ("previous-buffer", |e| e.prev_buffer()),
    ("revert-buffer", |e| e.revert_cmd()),
    ("dired", |e| e.dired_cmd()),
    ("save-buffers-kill-terminal", |e| e.quit_cmd()),
    ("execute-extended-command", |e| e.extended_command()),
    ("universal-argument", |e| e.universal_argument()),
    ("describe-bindings", |e| e.describe_bindings()),
    ("set-language", |e| e.set_language_cmd()),
    ("set-theme", |e| e.set_theme_cmd()),
    ("ai-select-provider", |e| e.ai_select_provider_cmd()),
    ("ai-select-model", |e| e.ai_select_model_cmd()),
    ("ai-set-api-key", |e| e.ai_set_api_key_cmd()),
    ("toggle-ai-completion", |e| e.toggle_ai_completion_cmd()),
    ("sql-command", |e| e.sql_command()),
    ("sql-execute", |e| e.execute_sql_query()),
    ("sql-refresh-schema", |e| e.sql_refresh_schema_cmd()),
    ("sql-stop", |e| e.sql_stop_cmd()),
    ("http-command", |e| e.http_command()),
    ("http-send", |e| e.http_send_cmd()),
    ("http-stop", |e| e.http_stop_cmd()),
    ("http-set-token", |e| e.http_set_token_cmd()),
    ("toggle-format-on-save", |e| e.toggle_format_on_save()),
    ("lsp", |e| e.lsp_toggle()),
    ("lsp-servers", |e| e.lsp_manager_cmd()),
    ("lsp-diagnostics", |e| e.lsp_diagnostics_cmd()),
    ("lsp-diagnostic-float", |e| e.lsp_diagnostic_float()),
    ("toggle-line-numbers", |e| e.toggle_line_numbers_cmd()),
    ("auto-indent-mode", |e| {
        e.auto_indent = !e.auto_indent;
        let s = if e.auto_indent { "on" } else { "off" };
        e.say(format!("Auto indent {s}"));
    }),
    ("set-tab-width", |e| e.start_prompt(Prompt::new("Tab width: ", PKind::TabWidth, None))),
    ("toggle-indent-tabs-mode", |e| {
        let b = e.buf_mut();
        b.use_tabs = !b.use_tabs;
        let s = if b.use_tabs { "tabs" } else { "spaces" };
        e.say(format!("Indenting with {s}"));
    }),
    // git
    ("git-status", |e| e.git_status()),
    ("git-diff", |e| e.git_diff_repo()),
    ("git-diff-staged", |e| e.git_diff_staged()),
    ("git-diff-file", |e| e.git_diff_file()),
    ("git-log", |e| e.git_log(false)),
    ("git-log-file", |e| e.git_log(true)),
    ("git-blame", |e| e.git_blame()),
    ("git-blame-line", |e| e.git_blame_line()),
    ("git-stage-file", |e| e.git_stage_file(true)),
    ("git-unstage-file", |e| e.git_stage_file(false)),
    ("git-stage-all", |e| e.git_stage_all()),
    ("git-commit", |e| e.git_commit_cmd(false)),
    ("git-commit-amend", |e| e.git_commit_cmd(true)),
    ("git-checkout", |e| e.git_checkout_cmd()),
    ("git-restore-file", |e| e.git_restore_cmd()),
    ("git-next-hunk", |e| e.git_hunk(true)),
    ("git-previous-hunk", |e| e.git_hunk(false)),
    ("git-pull", |e| e.git_pull()),
    ("git-push", |e| e.git_push()),
    ("git-merge-resolve", |e| e.git_merge_resolve()),
    ("git-init", |e| e.git_init()),
    ("project-find-file", |e| e.project_find_file()),
    ("project-grep", |e| e.project_grep_cmd()),
    ("next-error", |e| e.next_error(true)),
    ("previous-error", |e| e.next_error(false)),
    ("split-window-below", |e| e.split_window_below()),
    ("split-window-right", |e| e.split_window_right()),
    ("delete-other-windows", |e| e.delete_other_windows()),
    ("delete-window", |e| e.delete_window()),
    ("other-window", |e| e.other_window()),
    ("balance-windows", |e| e.balance_windows()),
];

pub static REPEATABLE: &[&str] = &[
    "other-window",
    "delete-char",
    "delete-backward-char",
    "kill-word",
    "backward-kill-word",
    "self-insert-command",
    "undo",
    "redo",
    "transpose-chars",
    "newline",
    "open-line",
    "kill-line",
    "yank",
    "upcase-word",
    "downcase-word",
    "capitalize-word",
];

pub static BINDINGS: &[(&str, &str)] = &[
    ("C-f", "forward-char"),
    ("C-b", "backward-char"),
    ("C-n", "next-line"),
    ("C-p", "previous-line"),
    ("C-a", "beginning-of-line"),
    ("C-e", "switch-to-buffer"),
    ("M-f", "forward-word"),
    ("M-b", "backward-word"),
    ("M-<", "beginning-of-buffer"),
    ("M->", "end-of-buffer"),
    ("C-v", "scroll-down-command"),
    ("M-v", "scroll-up-command"),
    ("M-m", "back-to-indentation"),
    ("M-{", "backward-paragraph"),
    ("M-}", "forward-paragraph"),
    ("C-<left>", "backward-word"),
    ("C-<right>", "forward-word"),
    ("C-<home>", "beginning-of-buffer"),
    ("C-<end>", "end-of-buffer"),
    ("<pageup>", "scroll-up-command"),
    ("<pagedown>", "scroll-down-command"),
    ("C-l", "recenter"),
    ("M-g g", "goto-line"),
    ("M-g M-g", "goto-line"),
    ("M-g n", "next-error"),
    ("M-g p", "previous-error"),
    ("<delete>", "delete-char"),
    ("DEL", "delete-backward-char"),
    ("C-k", "kill-line"),
    ("M-d", "kill-word"),
    ("M-DEL", "backward-kill-word"),
    ("C-DEL", "backward-kill-word"),
    ("M-w", "kill-ring-save"),
    ("C-y", "yank"),
    ("M-y", "yank-pop"),
    ("C-SPC", "set-mark-command"),
    ("C-x C-x", "exchange-point-and-mark"),
    ("C-x h", "mark-whole-buffer"),
    ("RET", "newline"),
    ("C-j", "newline-and-indent"),
    ("C-o", "open-line"),
    ("C-t", "transpose-chars"),
    ("M-u", "upcase-word"),
    ("M-l", "downcase-word"),
    ("M-c", "capitalize-word"),
    ("M-\\", "delete-horizontal-space"),
    ("M-SPC", "just-one-space"),
    ("M-^", "delete-indentation"),
    ("TAB", "indent-for-tab-command"),
    ("S-TAB", "unindent"),
    ("M-;", "comment-dwim"),
    ("C-q", "quoted-insert"),
    ("C-_", "undo"),
    ("C-/", "undo"),
    ("C-x u", "undo"),
    ("M-_", "redo"),
    ("C-s", "isearch-forward"),
    ("C-r", "isearch-backward"),
    ("M-%", "query-replace"),
    ("C-x C-f", "find-file"),
    ("C-x C-s", "save-buffer"),
    ("C-x C-w", "write-file"),
    ("C-x s", "save-some-buffers"),
    ("C-x b", "switch-to-buffer"),
    ("C-x k", "kill-buffer"),
    ("C-x C-b", "list-buffers"),
    ("C-x <right>", "next-buffer"),
    ("C-x <left>", "previous-buffer"),
    ("C-x d", "dired"),
    ("C-x C-c", "save-buffers-kill-terminal"),
    ("M-q", "save-buffers-kill-terminal"),
    ("M-x", "execute-extended-command"),
    ("C-c C-c", "stop-run"),
    ("C-c C-r", "sql-execute"),
    ("C-h b", "describe-bindings"),
    ("C-x g", "git-status"),
    ("C-x v d", "git-status"),
    ("C-x v =", "git-diff-file"),
    ("C-x v D", "git-diff"),
    ("C-x v l", "git-log"),
    ("C-x v L", "git-log-file"),
    ("C-x v g", "git-blame"),
    ("C-x v b", "git-blame-line"),
    ("C-x v a", "git-stage-file"),
    ("C-x v u", "git-unstage-file"),
    ("C-x v c", "git-commit"),
    ("C-x v A", "git-commit-amend"),
    ("C-x v o", "git-checkout"),
    ("C-x v r", "git-restore-file"),
    ("C-x v n", "git-next-hunk"),
    ("C-x v p", "git-previous-hunk"),
    ("C-x v F", "git-pull"),
    ("C-x v P", "git-push"),
    ("C-x p f", "project-find-file"),
    ("C-x p g", "project-grep"),
    ("C-x 0", "delete-window"),
    ("C-x 1", "delete-other-windows"),
    ("C-x 2", "split-window-below"),
    ("C-x 3", "split-window-right"),
    ("C-x o", "other-window"),
];

include!("gitcmds.rs");

fn char_column_from_utf16(text: &str, target: usize) -> usize {
    let mut units = 0;
    for (index, character) in text.chars().enumerate() {
        let next = units + character.len_utf16();
        if next > target {
            return index;
        }
        units = next;
    }
    text.chars().count()
}

fn hover_contents(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(items) => items.iter().map(hover_contents).collect::<Vec<_>>().join("\n\n"),
        serde_json::Value::Object(object) => object.get("value").and_then(serde_json::Value::as_str)
            .unwrap_or_default().to_string(),
        _ => String::new(),
    }
}

fn hover_code_meta(contents: &str, source: &Path) -> Vec<LineMeta> {
    let lines: Vec<&str> = contents.split('\n').collect();
    let fallback_language = source
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_string();
    let mut meta = vec![LineMeta::None; lines.len()];
    let mut fence: Option<(char, usize, String, usize)> = None;

    for (line_index, line) in lines.iter().enumerate() {
        if let Some((marker, fence_len, language, start)) = fence.as_ref() {
            if is_closing_code_fence(line, *marker, *fence_len) {
                fence = None;
            } else {
                meta[line_index] = LineMeta::LspCode {
                    language: language.clone(),
                    start: *start,
                };
            }
        } else if let Some((marker, fence_len, language)) = parse_code_fence(line) {
            let language = if language.is_empty() {
                fallback_language.clone()
            } else {
                language
            };
            fence = Some((marker, fence_len, language, line_index + 1));
        }
    }

    meta
}

fn parse_code_fence(line: &str) -> Option<(char, usize, String)> {
    let line = line.trim_start();
    let marker = line.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let fence_len = line.chars().take_while(|character| *character == marker).count();
    if fence_len < 3 {
        return None;
    }
    let language = line[fence_len..]
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    Some((marker, fence_len, language))
}

fn is_closing_code_fence(line: &str, marker: char, fence_len: usize) -> bool {
    let line = line.trim_start();
    let count = line.chars().take_while(|character| *character == marker).count();
    count >= fence_len && line[count..].trim().is_empty()
}

#[cfg(test)]
mod lsp_hover_tests {
    use super::*;

    #[test]
    fn hover_buffer_uses_markdown_syntax_highlighting() {
        let mut editor = Editor::new();
        editor.lsp_handle_response(
            LspRequestKind::Hover,
            &PathBuf::from("src/main.ts"),
            serde_json::json!({
                "result": {
                    "contents": {
                        "kind": "markdown",
                        "value": "# API docs\n\n```typescript\nconst message: string = \"hello\";\n```"
                    }
                }
            }),
        );

        assert_eq!(editor.buf().name, "*LSP Hover*");
        assert_eq!(editor.buf().hl.name, "Markdown");
        assert!(matches!(
            editor.buf().meta.get(3),
            Some(LineMeta::LspCode { language, start: 3 }) if language == "typescript"
        ));
    }
}

