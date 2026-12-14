use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};
use url::Url;

const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_MESSAGE_SIZE: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy)]
pub struct Server {
    pub id: &'static str,
    pub label: &'static str,
    pub language: &'static str,
    pub extensions: &'static [&'static str],
    pub program: &'static str,
    pub args: &'static [&'static str],
}

pub const SERVERS: &[Server] = &[
    Server {
        id: "rust-analyzer",
        label: "rust-analyzer",
        language: "rust",
        extensions: &["rs"],
        program: "rust-analyzer",
        args: &[],
    },
    Server {
        id: "gopls",
        label: "gopls",
        language: "go",
        extensions: &["go"],
        program: "gopls",
        args: &["serve"],
    },
    Server {
        id: "pyright",
        label: "Pyright",
        language: "python",
        extensions: &["py", "pyi"],
        program: "pyright-langserver",
        args: &["--stdio"],
    },
    Server {
        id: "vtsls",
        label: "vtsls",
        language: "typescript/javascript",
        extensions: &["ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs"],
        program: "vtsls",
        args: &["--stdio"],
    },
    Server {
        id: "typescript-language-server",
        label: "TypeScript Language Server",
        language: "typescript",
        extensions: &["ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs"],
        program: "typescript-language-server",
        args: &["--stdio"],
    },
    Server {
        id: "bash-language-server",
        label: "Bash Language Server",
        language: "shellscript",
        extensions: &["sh", "bash"],
        program: "bash-language-server",
        args: &["start"],
    },
    Server {
        id: "yaml-language-server",
        label: "YAML Language Server",
        language: "yaml",
        extensions: &["yaml", "yml"],
        program: "yaml-language-server",
        args: &["--stdio"],
    },
];

#[derive(Clone, Copy)]
pub struct InstallPlan {
    pub program: &'static str,
    pub args: &'static [&'static str],
    pub managed_program: Option<&'static str>,
}

pub fn install_plan(id: &str) -> Option<InstallPlan> {
    match id {
        "rust-analyzer" => Some(InstallPlan {
            program: "rustup",
            args: &[
                "toolchain",
                "install",
                "stable",
                "--component",
                "rust-analyzer",
            ],
            managed_program: None,
        }),
        "gopls" => Some(InstallPlan {
            program: "go",
            args: &["install", "golang.org/x/tools/gopls@latest"],
            managed_program: Some("gopls"),
        }),
        "pyright" => Some(npm_plan("pyright", "pyright-langserver")),
        "typescript-language-server" => Some(npm_plan(
            "typescript-language-server typescript",
            "typescript-language-server",
        )),
        "vtsls" => Some(npm_plan("@vtsls/language-server", "vtsls")),
        "bash-language-server" => Some(npm_plan("bash-language-server", "bash-language-server")),
        "yaml-language-server" => Some(npm_plan("yaml-language-server", "yaml-language-server")),
        _ => None,
    }
}

fn npm_plan(packages: &'static str, program: &'static str) -> InstallPlan {
    let package_args: &'static [&'static str] = match packages {
        "typescript-language-server typescript" => &[
            "install",
            "--prefix",
            "__OW_LSP_DIR__",
            "--no-audit",
            "--no-fund",
            "typescript-language-server@latest",
            "typescript@latest",
        ],
        "@vtsls/language-server" => &[
            "install",
            "--prefix",
            "__OW_LSP_DIR__",
            "--no-audit",
            "--no-fund",
            "@vtsls/language-server@latest",
        ],
        "bash-language-server" => &[
            "install",
            "--prefix",
            "__OW_LSP_DIR__",
            "--no-audit",
            "--no-fund",
            "bash-language-server@latest",
        ],
        "yaml-language-server" => &[
            "install",
            "--prefix",
            "__OW_LSP_DIR__",
            "--no-audit",
            "--no-fund",
            "yaml-language-server@latest",
        ],
        _ => &[
            "install",
            "--prefix",
            "__OW_LSP_DIR__",
            "--no-audit",
            "--no-fund",
            "pyright@latest",
        ],
    };
    InstallPlan {
        program: "npm",
        args: package_args,
        managed_program: Some(program),
    }
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ow/lsp")
}

pub fn server_for_path(path: &Path) -> Option<&'static Server> {
    SERVERS
        .iter()
        .find(|server| server_supports_path(server, path))
}

pub fn server_for_path_with_id(path: &Path, id: &str) -> Option<&'static Server> {
    SERVERS
        .iter()
        .find(|server| server.id == id && server_supports_path(server, path))
}

pub fn server_supports_path(server: &Server, path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            server
                .extensions
                .contains(&extension.to_ascii_lowercase().as_str())
        })
}

pub fn language_id(server: &Server, path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    match (server.id, extension) {
        ("typescript-language-server" | "vtsls", "js" | "mjs" | "cjs") => "javascript",
        ("typescript-language-server" | "vtsls", "jsx") => "javascriptreact",
        ("typescript-language-server" | "vtsls", "tsx") => "typescriptreact",
        _ => server.language,
    }
}

pub fn executable(server: &Server) -> Option<PathBuf> {
    if server.id == "rust-analyzer" {
        if let Ok(output) = Command::new("rustup")
            .args(["which", "rust-analyzer", "--toolchain", "stable"])
            .output()
        {
            if output.status.success() {
                let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    if let Some(plan) = install_plan(server.id) {
        if let Some(program) = plan.managed_program {
            let path = if server.id == "gopls" {
                data_dir().join("bin").join(program)
            } else {
                data_dir().join("node_modules").join(".bin").join(program)
            };
            #[cfg(windows)]
            let path = path.with_extension(if server.id == "gopls" { "exe" } else { "cmd" });
            if path.is_file() {
                return Some(path);
            }
        }
    }
    find_on_path(server.program)
}

pub fn find_on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        for extension in ["exe", "cmd", "bat"] {
            let candidate = directory.join(format!("{program}.{extension}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn install_server(id: &str) -> Receiver<Result<String, String>> {
    let (sender, receiver) = mpsc::channel();
    let id = id.to_string();
    thread::spawn(move || {
        let result = install_server_now(&id);
        let _ = sender.send(result);
    });
    receiver
}

fn install_server_now(id: &str) -> Result<String, String> {
    let server = SERVERS
        .iter()
        .find(|server| server.id == id)
        .ok_or("Unknown language server")?;
    let plan = install_plan(id).ok_or("No installer is available for this language server")?;
    let data_dir = data_dir();
    std::fs::create_dir_all(&data_dir)
        .map_err(|error| format!("Could not create {}: {error}", data_dir.display()))?;
    if id == "rust-analyzer" {
        return run_install_command(plan.program, plan.args, None);
    }
    let args: Vec<String> = plan
        .args
        .iter()
        .map(|arg| {
            if *arg == "__OW_LSP_DIR__" {
                data_dir.to_string_lossy().into_owned()
            } else {
                (*arg).to_string()
            }
        })
        .collect();
    let mut command = install_command(plan.program, &[]);
    command.args(&args);
    let mut environment = None;
    if id == "gopls" {
        let bin_dir = data_dir.join("bin");
        std::fs::create_dir_all(&bin_dir)
            .map_err(|error| format!("Could not create {}: {error}", bin_dir.display()))?;
        environment = Some(("GOBIN".to_string(), bin_dir.to_string_lossy().into_owned()));
        command.env("GOBIN", bin_dir);
    }
    let output = command
        .output()
        .map_err(|error| format!("Could not run {}: {error}", plan.program))?;
    if !output.status.success() {
        let details = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let details = if details.is_empty() {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        } else {
            details
        };
        return Err(format!(
            "{} failed with {}: {}",
            plan.program, output.status, details
        ));
    }
    let message = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let suffix = environment
        .map(|(key, value)| format!(" ({key}={value})"))
        .unwrap_or_default();
    Ok(if message.is_empty() {
        format!("{} installed{suffix}", server.label)
    } else {
        message
    })
}

fn run_install_command(
    program: &str,
    args: &[&str],
    env: Option<(&str, &Path)>,
) -> Result<String, String> {
    let mut command = install_command(program, args);
    if let Some((key, value)) = env {
        command.env(key, value);
    }
    let output = command
        .output()
        .map_err(|error| format!("Could not run {program}: {error}"))?;
    if output.status.success() {
        let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Ok(if text.is_empty() {
            format!("{program} completed")
        } else {
            text
        })
    } else {
        let details = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let details = if details.is_empty() {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        } else {
            details
        };
        Err(format!(
            "{program} failed with {}: {details}",
            output.status
        ))
    }
}

fn install_command(program: &str, args: &[&str]) -> Command {
    #[cfg(windows)]
    if matches!(program, "npm") {
        let mut command = Command::new("cmd");
        command.arg("/C").arg(program).args(args);
        return command;
    }
    let mut command = Command::new(program);
    command.args(args);
    command
}

#[derive(Debug)]
pub enum Event {
    Ready,
    Response { id: u64, result: Value },
    Diagnostics { uri: String, items: Vec<Value> },
    Failure(String),
    Stopped,
}

enum CommandMessage {
    Send(Value),
    Shutdown,
}

pub struct Session {
    pub server_id: String,
    commands: Sender<CommandMessage>,
    pub events: Receiver<Event>,
    next_id: u64,
}

impl Session {
    pub fn start(server: &Server, program: PathBuf, root: PathBuf) -> Self {
        let (command_tx, command_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let server_id = server.id.to_string();
        let server = *server;
        thread::spawn(move || run_server(server, program, root, command_rx, event_tx));
        Self {
            server_id,
            commands: command_tx,
            events: event_rx,
            next_id: 1,
        }
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.commands
            .send(CommandMessage::Send(
                json!({"jsonrpc":"2.0","method":method,"params":params}),
            ))
            .map_err(|_| "Language server process has stopped".to_string())
    }

    pub fn request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.commands
            .send(CommandMessage::Send(json!({
                "jsonrpc":"2.0","id":id,"method":method,"params":params
            })))
            .map_err(|_| "Language server process has stopped".to_string())?;
        Ok(id)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.commands.send(CommandMessage::Shutdown);
    }
}

fn run_server(
    server: Server,
    program: PathBuf,
    root: PathBuf,
    commands: Receiver<CommandMessage>,
    events: Sender<Event>,
) {
    let mut process = Command::new(&program);
    process
        .args(server.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    if program
        .extension()
        .is_some_and(|ext| ext == "cmd" || ext == "bat")
    {
        let mut wrapped = Command::new("cmd");
        wrapped
            .arg("/C")
            .arg(&program)
            .args(server.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        process = wrapped;
    }
    let child = match process.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = events.send(Event::Failure(format!(
                "Could not start {}: {error}",
                server.label
            )));
            return;
        }
    };
    run_server_child(child, root, commands, events);
}

fn run_server_child(
    mut child: Child,
    root: PathBuf,
    commands: Receiver<CommandMessage>,
    events: Sender<Event>,
) {
    let Some(mut stdin) = child.stdin.take() else {
        let _ = events.send(Event::Failure(
            "Could not open language-server input".into(),
        ));
        return;
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = events.send(Event::Failure(
            "Could not open language-server output".into(),
        ));
        return;
    };
    let (incoming_tx, incoming_rx) = mpsc::channel();
    let reader = thread::spawn(move || read_messages(stdout, incoming_tx));
    let root_uri = match Url::from_directory_path(&root) {
        Ok(uri) => uri.to_string(),
        Err(()) => {
            let _ = events.send(Event::Failure(format!(
                "Invalid workspace path: {}",
                root.display()
            )));
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return;
        }
    };
    let initialize = json!({
        "jsonrpc":"2.0", "id":0, "method":"initialize",
        "params":{
            "processId":std::process::id(),
            "rootUri":root_uri,
            "workspaceFolders":[{"uri":root_uri,"name":root.file_name().unwrap_or_default().to_string_lossy()}],
            "capabilities":{
                "textDocument":{
                    "synchronization":{"dynamicRegistration":false,"willSave":false,"didSave":true},
                    "hover":{"contentFormat":["markdown","plaintext"]},
                    "definition":{"linkSupport":true},
                    "references":{"dynamicRegistration":false},
                    "completion":{
                        "dynamicRegistration":false,
                        "completionItem":{
                            "snippetSupport":false,
                            "documentationFormat":["markdown","plaintext"],
                            "deprecatedSupport":true
                        }
                    },
                    "rename":{"dynamicRegistration":false,"prepareSupport":true},
                    "codeAction":{
                        "dynamicRegistration":false,
                        "codeActionLiteralSupport":{"codeActionKind":{"valueSet":["quickfix","refactor","refactor.extract","refactor.inline","refactor.rewrite","source","source.organizeImports"]}}
                    },
                    "signatureHelp":{"signatureInformation":{"documentationFormat":["markdown","plaintext"],"parameterInformation":{"labelOffsetSupport":true}}},
                    "publishDiagnostics":{"relatedInformation":true}
                },
                "workspace":{
                    "workspaceFolders":true,
                    "configuration":true,
                    "applyEdit":false,
                    "symbol":{"dynamicRegistration":false},
                    "workspaceEdit":{"documentChanges":true}
                }
            },
            "clientInfo":{"name":"ow","version":env!("CARGO_PKG_VERSION")}
        }
    });
    if let Err(error) = write_message(&mut stdin, &initialize) {
        let _ = events.send(Event::Failure(error));
        stop_child(&mut child, reader);
        return;
    }
    match wait_initialize(&incoming_rx, &mut stdin, &root_uri) {
        Ok(()) => {}
        Err(error) => {
            let _ = events.send(Event::Failure(error));
            stop_child(&mut child, reader);
            return;
        }
    }
    let initialized = json!({"jsonrpc":"2.0","method":"initialized","params":{}});
    if let Err(error) = write_message(&mut stdin, &initialized) {
        let _ = events.send(Event::Failure(error));
        stop_child(&mut child, reader);
        return;
    }
    let _ = events.send(Event::Ready);
    let mut awaiting: HashMap<u64, Instant> = HashMap::new();
    'outer: loop {
        match commands.recv_timeout(Duration::from_millis(20)) {
            Ok(CommandMessage::Send(message)) => {
                if let Some(id) = message.get("id").and_then(Value::as_u64) {
                    awaiting.insert(id, Instant::now());
                }
                if let Err(error) = write_message(&mut stdin, &message) {
                    let _ = events.send(Event::Failure(error));
                    break;
                }
            }
            Ok(CommandMessage::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                let _ = write_message(
                    &mut stdin,
                    &json!({"jsonrpc":"2.0","id":u64::MAX,"method":"shutdown","params":null}),
                );
                let deadline = Instant::now() + Duration::from_secs(1);
                while Instant::now() < deadline {
                    match incoming_rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(Ok(message))
                            if message.get("id").and_then(Value::as_u64) == Some(u64::MAX) =>
                        {
                            break;
                        }
                        Ok(Ok(message)) => dispatch_incoming(
                            message,
                            &mut stdin,
                            &events,
                            &mut awaiting,
                            &root_uri,
                        ),
                        Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                }
                let _ = write_message(
                    &mut stdin,
                    &json!({"jsonrpc":"2.0","method":"exit","params":null}),
                );
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        loop {
            match incoming_rx.try_recv() {
                Ok(Ok(message)) => {
                    dispatch_incoming(message, &mut stdin, &events, &mut awaiting, &root_uri)
                }
                Ok(Err(error)) => {
                    let _ = events.send(Event::Failure(error));
                    break 'outer;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let _ = events.send(Event::Failure("Language server closed its output".into()));
                    break 'outer;
                }
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let _ = events.send(Event::Failure(format!(
                    "Language server exited with {status}"
                )));
                break;
            }
            Err(error) => {
                let _ = events.send(Event::Failure(format!(
                    "Could not monitor language server: {error}"
                )));
                break;
            }
            Ok(None) => {}
        }
        let expired: Vec<u64> = awaiting
            .iter()
            .filter_map(|(id, at)| (at.elapsed() > Duration::from_secs(15)).then_some(*id))
            .collect();
        for id in expired {
            awaiting.remove(&id);
            let _ = events.send(Event::Response {
                id,
                result: json!({"error":"Language-server request timed out"}),
            });
        }
    }
    stop_child(&mut child, reader);
    let _ = events.send(Event::Stopped);
}

fn wait_initialize(
    incoming: &Receiver<Result<Value, String>>,
    stdin: &mut ChildStdin,
    root_uri: &str,
) -> Result<(), String> {
    let deadline = Instant::now() + INITIALIZE_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("Timed out initializing language server".into());
        }
        match incoming.recv_timeout(remaining.min(Duration::from_millis(100))) {
            Ok(Ok(message)) if message.get("id").and_then(Value::as_u64) == Some(0) => {
                if let Some(error) = message.get("error") {
                    return Err(format!("Language-server initialization failed: {error}"));
                }
                return Ok(());
            }
            Ok(Ok(message)) => respond_to_server_request(&message, stdin, root_uri)?,
            Ok(Err(error)) => return Err(error),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err("Language server closed during initialization".into());
            }
        }
    }
}

fn dispatch_incoming(
    message: Value,
    stdin: &mut ChildStdin,
    events: &Sender<Event>,
    awaiting: &mut HashMap<u64, Instant>,
    root_uri: &str,
) {
    if let Some(message_id) = message
        .get("id")
        .filter(|id| id.is_number() || id.is_string())
        .cloned()
    {
        if message.get("method").and_then(Value::as_str).is_some() {
            if let Some(error) = respond_to_server_request(&message, stdin, root_uri).err() {
                let _ = events.send(Event::Failure(error));
            }
            return;
        }
        let Some(id) = message_id.as_u64() else {
            return;
        };
        if awaiting.remove(&id).is_some() {
            let result = message.get("result").cloned().unwrap_or_else(
                || json!({"error":message.get("error").cloned().unwrap_or(Value::Null)}),
            );
            let _ = events.send(Event::Response { id, result });
        }
        return;
    }
    if message.get("method").and_then(Value::as_str) == Some("textDocument/publishDiagnostics") {
        if let Some(params) = message.get("params") {
            let uri = params
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let items = params
                .get("diagnostics")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let _ = events.send(Event::Diagnostics { uri, items });
        }
    }
}

fn respond_to_server_request(
    message: &Value,
    stdin: &mut ChildStdin,
    root_uri: &str,
) -> Result<(), String> {
    let Some(id) = message.get("id").cloned() else {
        return Ok(());
    };
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let result = match method {
        "workspace/configuration" => json!([]),
        "workspace/workspaceFolders" => {
            let name = Url::parse(root_uri)
                .ok()
                .and_then(|uri| {
                    uri.path_segments().and_then(|segments| {
                        segments
                            .filter(|segment| !segment.is_empty())
                            .next_back()
                            .map(str::to_string)
                    })
                })
                .unwrap_or_else(|| "workspace".to_string());
            json!([{"uri":root_uri,"name":name}])
        }
        "client/registerCapability"
        | "client/unregisterCapability"
        | "window/workDoneProgress/create" => Value::Null,
        "workspace/applyEdit" => {
            json!({"applied":false,"failureReason":"OW does not apply workspace edits yet"})
        }
        _ => Value::Null,
    };
    write_message(stdin, &json!({"jsonrpc":"2.0","id":id,"result":result}))
}

fn write_message(stdin: &mut ChildStdin, message: &Value) -> Result<(), String> {
    let body = serde_json::to_vec(message)
        .map_err(|error| format!("Could not encode LSP message: {error}"))?;
    write!(stdin, "Content-Length: {}\r\n\r\n", body.len())
        .and_then(|()| stdin.write_all(&body))
        .and_then(|()| stdin.flush())
        .map_err(|error| format!("Could not write to language server: {error}"))
}

fn read_messages<R: Read>(stdout: R, sender: Sender<Result<Value, String>>) {
    let mut reader = BufReader::new(stdout);
    loop {
        match read_message(&mut reader) {
            Ok(Some(message)) => {
                if sender.send(Ok(message)).is_err() {
                    break;
                }
            }
            Ok(None) => break,
            Err(error) => {
                let _ = sender.send(Err(error));
                break;
            }
        }
    }
}

fn read_message<R: BufRead>(reader: &mut R) -> Result<Option<Value>, String> {
    let mut content_length = None;
    loop {
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .map_err(|error| format!("Could not read LSP header: {error}"))?;
        if read == 0 {
            return Ok(None);
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((header, value)) = line.trim_end().split_once(':')
            && header.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse::<usize>().ok();
        }
    }
    let length = content_length.ok_or("LSP message has no valid Content-Length header")?;
    if length > MAX_MESSAGE_SIZE {
        return Err(format!("LSP message exceeds {MAX_MESSAGE_SIZE} bytes"));
    }
    let mut body = vec![0; length];
    reader
        .read_exact(&mut body)
        .map_err(|error| format!("Could not read LSP message body: {error}"))?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|error| format!("Invalid LSP JSON: {error}"))
}

fn stop_child(child: &mut Child, reader: thread::JoinHandle<()>) {
    let _ = child.kill();
    let _ = child.wait();
    let _ = reader.join();
}

pub fn file_uri(path: &Path) -> Result<String, String> {
    Url::from_file_path(path)
        .map(|url| url.to_string())
        .map_err(|()| format!("Invalid file path: {}", path.display()))
}

pub fn enabled_preference() -> Result<bool, String> {
    read_enabled_preference(&crate::editor::ow_config_dir().join("lsp"))
}

fn read_enabled_preference(path: &Path) -> Result<bool, String> {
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

pub fn set_enabled_preference(enabled: bool) -> Result<(), String> {
    let path = crate::editor::ow_config_dir().join("lsp");
    write_enabled_preference(&path, enabled)
}

fn write_enabled_preference(path: &Path, enabled: bool) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "invalid LSP preference path".to_string())?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    std::fs::write(&path, enabled.to_string())
        .map_err(|error| format!("could not save {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn parses_lsp_framing_with_utf8_byte_length() {
        let body = r#"{"jsonrpc":"2.0","method":"test","params":{"text":"á"}}"#;
        let frame = format!("Content-Length: {}\r\n\r\n{body}", body.len());
        let parsed = read_message(&mut Cursor::new(frame)).unwrap().unwrap();
        assert_eq!(parsed["params"]["text"], "á");
    }

    #[test]
    fn resolves_server_from_file_extension() {
        assert_eq!(
            server_for_path(Path::new("src/main.rs")).unwrap().id,
            "rust-analyzer"
        );
        assert_eq!(server_for_path(Path::new("app.tsx")).unwrap().id, "vtsls");
        let vtsls = server_for_path_with_id(Path::new("app.tsx"), "vtsls").unwrap();
        assert_eq!(vtsls.program, "vtsls");
        assert_eq!(
            install_plan("vtsls").unwrap().args.last(),
            Some(&"@vtsls/language-server@latest")
        );
        assert!(server_for_path(Path::new("notes.txt")).is_none());
        let server = server_for_path(Path::new("app.jsx")).unwrap();
        assert_eq!(language_id(server, Path::new("app.jsx")), "javascriptreact");
        let vtsls = server_for_path_with_id(Path::new("app.jsx"), "vtsls").unwrap();
        assert_eq!(language_id(vtsls, Path::new("app.jsx")), "javascriptreact");
    }

    #[test]
    fn persists_lsp_enabled_preference() {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "ow-lsp-preference-{}-{}",
            std::process::id(),
            timestamp
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("lsp");

        assert!(!read_enabled_preference(&path).unwrap());
        write_enabled_preference(&path, true).unwrap();
        assert!(read_enabled_preference(&path).unwrap());
        write_enabled_preference(&path, false).unwrap();
        assert!(!read_enabled_preference(&path).unwrap());
        std::fs::write(&path, "yes").unwrap();
        assert!(read_enabled_preference(&path).is_err());

        std::fs::remove_dir_all(directory).unwrap();
    }
}
