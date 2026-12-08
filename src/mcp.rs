use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_DISPLAY_ROWS: usize = 200;
const MAX_DISPLAY_COLUMNS: usize = 20;
const MAX_COLUMN_WIDTH: usize = 40;
const TABLE_DISCOVERY_SQL: &str = "SELECT table_name FROM information_schema.tables WHERE table_schema NOT IN ('pg_catalog', 'information_schema') ORDER BY table_name";

static MCP_CLIENTS: OnceLock<Mutex<HashMap<Vec<String>, McpClient>>> = OnceLock::new();

#[derive(Clone, Debug, Default, Deserialize, serde::Serialize)]
#[serde(default)]
pub struct McpServerConfig {
    #[serde(rename = "type")]
    pub transport_type: String,
    pub command: Vec<String>,
    pub enabled: bool,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

pub fn load_servers() -> Result<BTreeMap<String, McpServerConfig>, String> {
    crate::ai::load_config().map(|config| config.mcp)
}

pub fn enabled_local_servers(servers: &BTreeMap<String, McpServerConfig>) -> Vec<String> {
    servers
        .iter()
        .filter(|(_, server)| server.enabled && server.transport_type == "local")
        .map(|(name, _)| name.clone())
        .collect()
}

pub fn referenced_tables(sql: &str) -> Vec<String> {
    let tokens = sql_tokens(sql);
    let ctes = cte_names(&tokens);
    let mut tables = Vec::new();
    let mut seen = HashSet::new();

    for (index, token) in tokens.iter().enumerate() {
        let SqlToken::Word(keyword) = token else {
            continue;
        };
        if !matches!(
            keyword.to_ascii_lowercase().as_str(),
            "from" | "join" | "update" | "into"
        ) {
            continue;
        }

        let mut next = index + 1;
        while matches!(
            tokens.get(next),
            Some(SqlToken::Word(modifier)) if matches!(modifier.to_ascii_lowercase().as_str(), "only" | "lateral")
        ) {
            next += 1;
        }
        let Some(first) = tokens.get(next).and_then(sql_identifier) else {
            continue;
        };
        let mut table = first;
        let mut after = next + 1;
        while matches!(tokens.get(after), Some(SqlToken::Dot)) {
            let Some(part) = tokens.get(after + 1).and_then(sql_identifier) else {
                break;
            };
            table.push('.');
            table.push_str(&part);
            after += 2;
        }

        if !table.contains('.') && ctes.iter().any(|cte| cte.eq_ignore_ascii_case(&table)) {
            continue;
        }
        if seen.insert(table.to_ascii_lowercase()) {
            tables.push(table);
        }
    }

    tables
}

#[derive(Debug)]
enum SqlToken {
    Word(String),
    QuotedIdentifier(String),
    Dot,
    OpenParen,
    CloseParen,
    Other,
}

fn sql_tokens(sql: &str) -> Vec<SqlToken> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index].is_ascii_whitespace() {
            index += 1;
        } else if bytes[index..].starts_with(b"--") {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += next_char_len(sql, index);
            }
        } else if bytes[index..].starts_with(b"/*") {
            index += 2;
            let mut depth = 1;
            while index < bytes.len() && depth > 0 {
                if bytes[index..].starts_with(b"/*") {
                    depth += 1;
                    index += 2;
                } else if bytes[index..].starts_with(b"*/") {
                    depth -= 1;
                    index += 2;
                } else {
                    index += next_char_len(sql, index);
                }
            }
        } else if bytes[index] == b'\'' {
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index += 1 + bytes
                        .get(index + 1)
                        .map_or(0, |_| next_char_len(sql, index + 1));
                } else if bytes[index] == b'\'' && bytes.get(index + 1) == Some(&b'\'') {
                    index += 2;
                } else if bytes[index] == b'\'' {
                    index += 1;
                    break;
                } else {
                    index += next_char_len(sql, index);
                }
            }
        } else if let Some((delimiter, length)) = dollar_quote_start(sql, index) {
            index += length;
            if let Some(end) = sql[index..].find(&delimiter) {
                index += end + delimiter.len();
            } else {
                break;
            }
        } else if matches!(bytes[index], b'"' | b'`' | b'[') {
            let close = if bytes[index] == b'[' {
                b']'
            } else {
                bytes[index]
            };
            index += 1;
            let mut identifier = String::new();
            while index < bytes.len() {
                if bytes[index] == close && bytes.get(index + 1) == Some(&close) {
                    identifier.push(close as char);
                    index += 2;
                } else if bytes[index] == close {
                    index += 1;
                    break;
                } else {
                    let length = next_char_len(sql, index);
                    identifier.push_str(&sql[index..index + length]);
                    index += length;
                }
            }
            tokens.push(SqlToken::QuotedIdentifier(identifier));
        } else if bytes[index] == b'.' {
            tokens.push(SqlToken::Dot);
            index += 1;
        } else if bytes[index] == b'(' {
            tokens.push(SqlToken::OpenParen);
            index += 1;
        } else if bytes[index] == b')' {
            tokens.push(SqlToken::CloseParen);
            index += 1;
        } else {
            let character = sql[index..].chars().next().unwrap();
            if character.is_alphanumeric() || matches!(character, '_' | '$') {
                let start = index;
                while index < bytes.len() {
                    let current = sql[index..].chars().next().unwrap();
                    if !current.is_alphanumeric() && !matches!(current, '_' | '$') {
                        break;
                    }
                    index += current.len_utf8();
                }
                tokens.push(SqlToken::Word(sql[start..index].to_string()));
            } else {
                tokens.push(SqlToken::Other);
                index += character.len_utf8();
            }
        }
    }
    tokens
}

fn sql_identifier(token: &SqlToken) -> Option<String> {
    match token {
        SqlToken::Word(identifier) | SqlToken::QuotedIdentifier(identifier) => {
            Some(identifier.clone())
        }
        _ => None,
    }
}

fn cte_names(tokens: &[SqlToken]) -> Vec<String> {
    let Some(SqlToken::Word(with)) = tokens.first() else {
        return Vec::new();
    };
    if !with.eq_ignore_ascii_case("with") {
        return Vec::new();
    }

    let mut names = Vec::new();
    let mut index = 1;
    if matches!(tokens.get(index), Some(SqlToken::Word(word)) if word.eq_ignore_ascii_case("recursive"))
    {
        index += 1;
    }
    loop {
        let Some(name) = tokens.get(index).and_then(sql_identifier) else {
            break;
        };
        names.push(name);
        index += 1;
        if matches!(tokens.get(index), Some(SqlToken::OpenParen)) {
            index = after_balanced_parens(tokens, index);
        }
        if !matches!(tokens.get(index), Some(SqlToken::Word(word)) if word.eq_ignore_ascii_case("as"))
        {
            break;
        }
        index += 1;
        if matches!(tokens.get(index), Some(SqlToken::Word(word)) if word.eq_ignore_ascii_case("not"))
        {
            index += 1;
        }
        if matches!(tokens.get(index), Some(SqlToken::Word(word)) if word.eq_ignore_ascii_case("materialized"))
        {
            index += 1;
        }
        if !matches!(tokens.get(index), Some(SqlToken::OpenParen)) {
            break;
        }
        index = after_balanced_parens(tokens, index);
        if !matches!(tokens.get(index), Some(SqlToken::Other)) {
            break;
        }
        index += 1;
    }
    names
}

fn after_balanced_parens(tokens: &[SqlToken], open: usize) -> usize {
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        match token {
            SqlToken::OpenParen => depth += 1,
            SqlToken::CloseParen => {
                depth -= 1;
                if depth == 0 {
                    return index + 1;
                }
            }
            _ => {}
        }
    }
    tokens.len()
}

pub fn execute_sql_cancellable(
    server: &McpServerConfig,
    sql: &str,
    cancellation: &Receiver<()>,
) -> Result<String, String> {
    format_tool_result(&execute_sql_tool(server, sql, Some(cancellation))?)
}

pub fn load_table_names(server: &McpServerConfig) -> Result<Vec<String>, String> {
    let result = execute_sql_tool(server, TABLE_DISCOVERY_SQL, None)?;
    let rows = result_rows(&result)?;
    let mut seen = HashSet::new();
    Ok(rows
        .iter()
        .filter_map(|row| row.get("table_name").and_then(Value::as_str))
        .filter(|name| !name.is_empty() && seen.insert((*name).to_string()))
        .map(str::to_string)
        .collect())
}

pub fn statement_at_cursor(text: &str, cursor_byte: usize) -> String {
    let cursor = (0..=cursor_byte.min(text.len()))
        .rev()
        .find(|index| text.is_char_boundary(*index))
        .unwrap_or(0);
    let bytes = text.as_bytes();
    let mut separators = Vec::new();
    let mut quote = None;
    let mut dollar_quote: Option<String> = None;
    let mut line_comment = false;
    let mut block_depth = 0usize;
    let mut index = 0usize;

    while index < bytes.len() {
        if line_comment {
            if bytes[index] == b'\n' {
                line_comment = false;
            }
            index += 1;
            continue;
        }
        if block_depth > 0 {
            if bytes[index..].starts_with(b"/*") {
                block_depth += 1;
                index += 2;
            } else if bytes[index..].starts_with(b"*/") {
                block_depth -= 1;
                index += 2;
            } else {
                index += next_char_len(text, index);
            }
            continue;
        }
        if let Some(delimiter) = &dollar_quote {
            if text[index..].starts_with(delimiter) {
                index += delimiter.len();
                dollar_quote = None;
            } else {
                index += next_char_len(text, index);
            }
            continue;
        }
        if let Some(end_quote) = quote {
            if bytes[index] == end_quote {
                if bytes.get(index + 1) == Some(&end_quote) {
                    index += 2;
                } else {
                    quote = None;
                    index += 1;
                }
            } else if end_quote == b'\'' && bytes[index] == b'\\' {
                index += 1 + bytes
                    .get(index + 1)
                    .map_or(0, |_| next_char_len(text, index + 1));
            } else {
                index += next_char_len(text, index);
            }
            continue;
        }
        if bytes[index..].starts_with(b"--") {
            line_comment = true;
            index += 2;
        } else if bytes[index..].starts_with(b"/*") {
            block_depth = 1;
            index += 2;
        } else if let Some((delimiter, length)) = dollar_quote_start(text, index) {
            dollar_quote = Some(delimiter);
            index += length;
        } else if matches!(bytes[index], b'\'' | b'"' | b'`') {
            quote = Some(bytes[index]);
            index += 1;
        } else if bytes[index] == b'[' {
            quote = Some(b']');
            index += 1;
        } else if bytes[index] == b';' {
            separators.push(index);
            index += 1;
        } else {
            index += next_char_len(text, index);
        }
    }

    let start = separators
        .iter()
        .copied()
        .take_while(|separator| *separator < cursor)
        .last()
        .map_or(0, |separator| separator + 1);
    let end = separators
        .iter()
        .copied()
        .find(|separator| *separator >= cursor)
        .unwrap_or(text.len());
    text[start..end].trim().to_string()
}

fn next_char_len(text: &str, byte_index: usize) -> usize {
    text[byte_index..].chars().next().map_or(1, char::len_utf8)
}

fn dollar_quote_start(text: &str, byte_index: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(byte_index) != Some(&b'$') {
        return None;
    }
    if text[..byte_index]
        .chars()
        .next_back()
        .is_some_and(|character| character.is_alphanumeric() || character == '_')
    {
        return None;
    }
    let mut end = byte_index + 1;
    if bytes.get(end) != Some(&b'$') {
        if !bytes
            .get(end)
            .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
        {
            return None;
        }
        end += 1;
        while bytes
            .get(end)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        {
            end += 1;
        }
    }
    if bytes.get(end) != Some(&b'$') {
        return None;
    }
    let end = end + 1;
    Some((text[byte_index..end].to_string(), end - byte_index))
}

fn execute_sql_tool(
    server: &McpServerConfig,
    sql: &str,
    cancellation: Option<&Receiver<()>>,
) -> Result<Value, String> {
    if !server.enabled {
        return Err("The selected MCP database server is disabled".into());
    }
    if server.transport_type != "local" {
        return Err(format!(
            "Unsupported MCP transport type: {}",
            server.transport_type
        ));
    }
    let Some(program) = server.command.first() else {
        return Err("The selected MCP server has an empty command".into());
    };
    let key = server.command.clone();
    let cache = MCP_CLIENTS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut clients = cache
        .lock()
        .map_err(|_| "MCP client cache lock was poisoned".to_string())?;
    if !clients.contains_key(&key) {
        clients.insert(
            key.clone(),
            McpClient::start(server, program, cancellation)?,
        );
    }
    let result = clients
        .get_mut(&key)
        .expect("MCP client inserted above")
        .query(sql, cancellation);
    if result.is_err() {
        clients.remove(&key);
    }
    let result = result?;
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return Err(format_tool_error(&result));
    }
    Ok(result)
}

struct McpClient {
    child: ChildCleanup,
    stdin: ChildStdin,
    responses: Receiver<Result<Value, String>>,
    reader: Option<thread::JoinHandle<()>>,
    next_request_id: u64,
}

impl McpClient {
    fn start(
        server: &McpServerConfig,
        program: &str,
        cancellation: Option<&Receiver<()>>,
    ) -> Result<Self, String> {
        let child = Command::new(program)
            .args(&server.command[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("Could not start MCP server {program}: {error}"))?;
        let mut child = ChildCleanup(child);
        let stdin = child
            .0
            .stdin
            .take()
            .ok_or("Could not open MCP server input")?;
        let stdout = child
            .0
            .stdout
            .take()
            .ok_or("Could not open MCP server output")?;
        let (sender, responses) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        let parsed = serde_json::from_str::<Value>(line.trim_end())
                            .map_err(|error| format!("Invalid MCP response: {error}"));
                        if sender.send(parsed).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = sender.send(Err(format!("Could not read MCP response: {error}")));
                        break;
                    }
                }
            }
        });
        let mut client = Self {
            child,
            stdin,
            responses,
            reader: Some(reader),
            next_request_id: 1,
        };
        client.initialize(cancellation)?;
        Ok(client)
    }

    fn initialize(&mut self, cancellation: Option<&Receiver<()>>) -> Result<(), String> {
        self.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "ow", "version": env!("CARGO_PKG_VERSION")}
            }),
            cancellation,
        )?;
        send_notification(&mut self.stdin, "notifications/initialized", json!({}))?;

        let tools_result = self.request("tools/list", json!({}), cancellation)?;
        let tools = tools_result
            .pointer("/tools")
            .and_then(Value::as_array)
            .ok_or("MCP server returned no tool list")?;
        if !tools
            .iter()
            .any(|tool| tool.get("name").and_then(Value::as_str) == Some("query"))
        {
            return Err("MCP server does not provide a `query` tool".into());
        }
        Ok(())
    }

    fn query(&mut self, sql: &str, cancellation: Option<&Receiver<()>>) -> Result<Value, String> {
        self.request(
            "tools/call",
            json!({"name": "query", "arguments": {"sql": sql}}),
            cancellation,
        )
    }

    fn request(
        &mut self,
        method: &str,
        params: Value,
        cancellation: Option<&Receiver<()>>,
    ) -> Result<Value, String> {
        if cancellation.is_some_and(|receiver| matches!(receiver.try_recv(), Ok(()))) {
            return Err("SQL query cancelled".into());
        }
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.wrapping_add(1);
        send_request(&mut self.stdin, id, method, params)?;
        let response = receive_response(&self.responses, id, cancellation);
        if matches!(response, Err(ref error) if error == "SQL query cancelled") {
            let _ = self.child.0.kill();
        }
        response
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.0.kill();
        let _ = self.child.0.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn send_request(
    stdin: &mut ChildStdin,
    id: u64,
    method: &str,
    params: Value,
) -> Result<(), String> {
    write_message(
        stdin,
        &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
    )
}

fn send_notification(stdin: &mut ChildStdin, method: &str, params: Value) -> Result<(), String> {
    write_message(
        stdin,
        &json!({"jsonrpc": "2.0", "method": method, "params": params}),
    )
}

fn write_message(stdin: &mut ChildStdin, message: &Value) -> Result<(), String> {
    serde_json::to_writer(&mut *stdin, message)
        .map_err(|error| format!("Could not encode MCP request: {error}"))?;
    stdin
        .write_all(b"\n")
        .and_then(|()| stdin.flush())
        .map_err(|error| format!("Could not send MCP request: {error}"))
}

fn receive_response(
    responses: &Receiver<Result<Value, String>>,
    id: u64,
    cancellation: Option<&Receiver<()>>,
) -> Result<Value, String> {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    loop {
        if cancellation.is_some_and(|receiver| matches!(receiver.try_recv(), Ok(()))) {
            return Err("SQL query cancelled".into());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("Timed out waiting for the MCP server".into());
        }
        let response = match responses.recv_timeout(remaining.min(Duration::from_millis(100))) {
            Ok(response) => response?,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err("MCP server closed its output before responding".into());
            }
        };
        if response.get("id").and_then(Value::as_u64) != Some(id) {
            continue;
        }
        if let Some(error) = response.get("error") {
            return Err(format!(
                "MCP request failed: {}",
                sanitize_text(
                    error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown server error")
                )
            ));
        }
        return response
            .get("result")
            .cloned()
            .ok_or_else(|| "MCP server response has no result".into());
    }
}

fn format_tool_error(result: &Value) -> String {
    let detail = result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    if detail.is_empty() {
        "MCP query failed".into()
    } else {
        format!("MCP query failed: {}", sanitize_text(&detail))
    }
}

fn format_tool_result(result: &Value) -> Result<String, String> {
    if let Some(structured) = result.get("structuredContent") {
        return Ok(format_value_as_table(structured));
    }
    let texts = result
        .get("content")
        .and_then(Value::as_array)
        .ok_or("MCP query result has no content")?
        .iter()
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>();
    if texts.is_empty() {
        return Ok("(Query completed; no rows returned)".into());
    }
    let mut output = Vec::new();
    for text in texts {
        match serde_json::from_str::<Value>(text) {
            Ok(value) => output.push(format_value_as_table(&value)),
            Err(_) => output.push(sanitize_text(text)),
        }
    }
    Ok(output.join("\n"))
}

fn result_rows(result: &Value) -> Result<Vec<Value>, String> {
    if let Some(structured) = result.get("structuredContent") {
        return rows_from_value(structured);
    }
    let texts = result
        .get("content")
        .and_then(Value::as_array)
        .ok_or("MCP query result has no content")?;
    for text in texts
        .iter()
        .filter_map(|item| item.get("text").and_then(Value::as_str))
    {
        if let Ok(value) = serde_json::from_str::<Value>(text) {
            if let Ok(rows) = rows_from_value(&value) {
                return Ok(rows);
            }
        }
    }
    Err("MCP query did not return JSON rows for schema discovery".into())
}

fn rows_from_value(value: &Value) -> Result<Vec<Value>, String> {
    if let Some(rows) = value.as_array() {
        return Ok(rows.clone());
    }
    if let Some(rows) = value.get("rows").and_then(Value::as_array) {
        return Ok(rows.clone());
    }
    Err("MCP query result is not a row set".into())
}

fn format_value_as_table(value: &Value) -> String {
    if let Some(rows) = value.as_array() {
        return format_rows(rows);
    }
    if let Some(rows) = value.get("rows").and_then(Value::as_array) {
        return format_rows(rows);
    }
    value.to_string()
}

fn format_rows(rows: &[Value]) -> String {
    if rows.is_empty() {
        return "(0 rows)".into();
    }
    let mut columns = Vec::new();
    for row in rows.iter().take(MAX_DISPLAY_ROWS) {
        if let Some(object) = row.as_object() {
            for name in object.keys() {
                if !columns.contains(name) && columns.len() < MAX_DISPLAY_COLUMNS {
                    columns.push(name.clone());
                }
            }
        }
    }
    let primitive_rows = columns.is_empty();
    if columns.is_empty() {
        columns.push("value".into());
    }
    let headers = columns
        .iter()
        .map(|column| clip_cell(&sanitize_text(column), MAX_COLUMN_WIDTH))
        .collect::<Vec<_>>();

    let values = rows
        .iter()
        .take(MAX_DISPLAY_ROWS)
        .map(|row| {
            columns
                .iter()
                .map(|column| {
                    let value = if primitive_rows {
                        row
                    } else {
                        row.get(column).unwrap_or(&Value::Null)
                    };
                    clip_cell(&cell_text(value), MAX_COLUMN_WIDTH)
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let widths = columns
        .iter()
        .enumerate()
        .map(|(index, _)| {
            UnicodeWidthStr::width(headers[index].as_str()).max(
                values
                    .iter()
                    .map(|row| UnicodeWidthStr::width(row[index].as_str()))
                    .max()
                    .unwrap_or(0),
            )
        })
        .collect::<Vec<_>>();

    let mut output = String::new();
    let border = table_border(&widths);
    output.push_str(&border);
    output.push('\n');
    output.push_str(&table_row(&headers, &widths));
    output.push('\n');
    output.push_str(&border);
    for row in &values {
        output.push('\n');
        output.push_str(&table_row(row, &widths));
    }
    output.push('\n');
    output.push_str(&border);
    if rows.len() > MAX_DISPLAY_ROWS {
        output.push_str(&format!(
            "\nShowing first {MAX_DISPLAY_ROWS} of {} rows",
            rows.len()
        ));
    } else {
        output.push_str(&format!("\n{} rows", rows.len()));
    }
    output
}

fn cell_text(value: &Value) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::String(value) => sanitize_text(value)
            .replace('\n', "\\n")
            .replace('\t', "\\t"),
        _ => value.to_string(),
    }
}

fn sanitize_text(value: &str) -> String {
    let mut output = String::new();
    for character in value.chars() {
        if character.is_control() && character != '\n' && character != '\t' {
            output.push_str(&format!("\\u{{{:04x}}}", character as u32));
        } else {
            output.push(character);
        }
    }
    output
}

fn clip_cell(value: &str, max_width: usize) -> String {
    let mut result = String::new();
    let mut width = 0;
    for character in value.chars() {
        let char_width = UnicodeWidthChar::width(character).unwrap_or(0);
        if width + char_width > max_width {
            if max_width > 0 {
                while width + 1 > max_width {
                    let Some(last) = result.pop() else { break };
                    width -= UnicodeWidthChar::width(last).unwrap_or(0);
                }
                result.push('…');
            }
            break;
        }
        result.push(character);
        width += char_width;
    }
    result
}

fn table_border(widths: &[usize]) -> String {
    let mut border = String::from("+");
    for width in widths {
        border.push_str(&"-".repeat(width + 2));
        border.push('+');
    }
    border
}

fn table_row(values: &[String], widths: &[usize]) -> String {
    let mut row = String::from("|");
    for (value, width) in values.iter().zip(widths) {
        row.push(' ');
        row.push_str(value);
        row.push_str(&" ".repeat(width.saturating_sub(UnicodeWidthStr::width(value.as_str()))));
        row.push_str(" |");
    }
    row
}

struct ChildCleanup(Child);

impl Drop for ChildCleanup {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
fn close_test_client(command: &[String]) {
    if let Some(cache) = MCP_CLIENTS.get() {
        if let Ok(mut clients) = cache.lock() {
            clients.remove(&command.to_vec());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_enabled_local_mcp_servers() {
        let config = json!({
            "mcp": {
                "db": {
                    "type": "local",
                    "command": ["npx", "-y", "server-postgres", "postgres://localhost/db"],
                    "enabled": true
                },
                "disabled": {
                    "type": "local",
                    "command": ["ignored"],
                    "enabled": false
                }
            }
        });
        let parsed: crate::ai::AiConfig = serde_json::from_value(config).unwrap();
        let serialized = serde_json::to_value(&parsed).unwrap();
        let servers = parsed.mcp;
        assert_eq!(enabled_local_servers(&servers), vec!["db"]);
        assert_eq!(serialized["mcp"]["db"]["command"][0].as_str(), Some("npx"));
    }

    #[test]
    fn formats_mcp_query_rows_as_a_table() {
        let result = json!({
            "content": [{
                "type": "text",
                "text": r#"[{"name":"Ada","active":true},{"name":"Lin","active":false}]"#
            }]
        });
        let output = format_tool_result(&result).unwrap();
        assert!(output.contains("name"));
        assert!(output.contains("active"));
        assert!(output.contains("Ada"));
        assert!(output.contains("2 rows"));
    }

    #[test]
    fn escapes_terminal_control_characters_in_results() {
        let result = json!({
            "content": [{
                "type": "text",
                "text": r#"[{"value":"\u001b[31m"}]"#
            }]
        });
        let output = format_tool_result(&result).unwrap();
        assert!(!output.contains('\u{1b}'));
        assert!(output.contains("\\u{001b}"));
    }

    #[test]
    fn cancellation_interrupts_waiting_for_mcp_response() {
        let (_response_sender, responses) = mpsc::channel();
        let (cancel_sender, cancellation) = mpsc::channel();
        cancel_sender.send(()).unwrap();

        assert_eq!(
            receive_response(&responses, 1, Some(&cancellation)).unwrap_err(),
            "SQL query cancelled"
        );
    }

    #[test]
    fn finds_statement_at_cursor_without_splitting_quoted_semicolons() {
        let text = "SELECT ';';\nSELECT 2;\nSELECT 3;";
        assert_eq!(
            statement_at_cursor(text, text.find("SELECT 2").unwrap()),
            "SELECT 2"
        );
    }

    #[test]
    fn finds_table_references_and_ignores_ctes_and_literals() {
        let query = "WITH active AS (SELECT * FROM public.accounts) \
            SELECT * FROM active JOIN \"audit\".\"events\" e ON e.id = active.id \
            WHERE note = 'FROM fake' -- JOIN ignored";
        assert_eq!(
            referenced_tables(query),
            vec!["public.accounts", "audit.events"]
        );
    }

    #[test]
    fn ignores_semicolons_in_comments_and_dollar_quotes() {
        let text = "DO $$ BEGIN PERFORM 1; END $$;\nSELECT 4; -- ;\nSELECT 5;";
        assert_eq!(
            statement_at_cursor(text, text.find("SELECT 4").unwrap()),
            "SELECT 4"
        );
        assert_eq!(
            statement_at_cursor(text, text.find("SELECT 5").unwrap()),
            "-- ;\nSELECT 5"
        );
    }

    #[cfg(unix)]
    #[test]
    fn reuses_local_mcp_server_and_calls_query_tool() {
        let script = std::env::temp_dir().join(format!("ow-mcp-test-{}.sh", std::process::id()));
        let init_log = std::env::temp_dir().join(format!("ow-mcp-init-{}.log", std::process::id()));
        std::fs::write(
            &script,
            r#"while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' started >> '__INIT_LOG__'; printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"test","version":"1"}}}' ;;
    *'"method":"tools/list"'*) printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"query"}]}}' ;;
    *'"method":"tools/call"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      case "$line" in
        *information_schema.tables*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"[{\"table_name\":\"api_requerimentos\"}]"}]}}\n' "$id" ;;
        *) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"[{\"answer\":42}]"}]}}\n' "$id" ;;
      esac ;;
  esac
done
"#
            .replace(
                "__INIT_LOG__",
                &init_log.to_string_lossy(),
            )
            .as_str(),
        )
        .unwrap();
        let server = McpServerConfig {
            transport_type: "local".into(),
            command: vec!["sh".into(), script.to_string_lossy().into_owned()],
            enabled: true,
            ..Default::default()
        };

        let (_cancel_sender, cancellation) = mpsc::channel();
        let output = execute_sql_cancellable(&server, "select 42", &cancellation).unwrap();
        let tables = load_table_names(&server).unwrap();
        close_test_client(&server.command);
        let starts = std::fs::read_to_string(&init_log).unwrap();

        std::fs::remove_file(script).unwrap();
        std::fs::remove_file(init_log).unwrap();
        assert!(output.contains("answer"));
        assert!(output.contains("42"));
        assert_eq!(tables, vec!["api_requerimentos"]);
        assert_eq!(starts.lines().count(), 1);
    }
}
