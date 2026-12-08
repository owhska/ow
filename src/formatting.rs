use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const FORMAT_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Debug)]
struct FormatterRule {
    formatters: Vec<String>,
    stop_after_first: bool,
}

pub struct FormatResult {
    pub text: String,
}

fn parse_enabled(value: &str) -> Result<bool, String> {
    match value.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err("expected `true` or `false`".to_string()),
    }
}

fn read_enabled(path: &Path) -> Result<bool, String> {
    match std::fs::read_to_string(path) {
        Ok(value) => parse_enabled(&value)
            .map_err(|_| format!("{} must contain `true` or `false`", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("could not read {}: {error}", path.display())),
    }
}

fn write_enabled(path: &Path, enabled: bool) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "invalid format-on-save path".to_string())?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    std::fs::write(path, enabled.to_string())
        .map_err(|error| format!("could not save {}: {error}", path.display()))
}

pub fn format_on_save_enabled() -> Result<bool, String> {
    let path = crate::editor::ow_config_dir().join("format-on-save");
    read_enabled(&path)
}

pub fn set_format_on_save_enabled(enabled: bool) -> Result<(), String> {
    let path = crate::editor::ow_config_dir().join("format-on-save");
    write_enabled(&path, enabled)
}

fn parse_config(contents: &str) -> Result<HashMap<String, FormatterRule>, String> {
    let mut rules = HashMap::new();
    for (index, line) in contents.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("--") {
            continue;
        }
        let (filetype, value) = line
            .split_once('=')
            .ok_or_else(|| format!("formater:{}: expected `filetype = formatter`", index + 1))?;
        let filetype = filetype.trim().to_ascii_lowercase();
        if filetype.is_empty()
            || !filetype.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
            })
        {
            return Err(format!("formater:{}: invalid filetype", index + 1));
        }

        let value = value
            .trim()
            .strip_suffix(',')
            .unwrap_or(value.trim())
            .trim();
        let value = if value.starts_with('{') && value.ends_with('}') {
            &value[1..value.len() - 1]
        } else if value.starts_with('{') || value.ends_with('}') {
            return Err(format!("formater:{}: unmatched braces", index + 1));
        } else {
            value
        };

        let mut formatters = Vec::new();
        let mut stop_after_first = true;
        for field in value.split(',').map(str::trim) {
            if field.is_empty() {
                continue;
            }
            if let Some((key, value)) = field.split_once('=') {
                if key.trim() != "stop_after_first" || !matches!(value.trim(), "true" | "false") {
                    return Err(format!("formater:{}: invalid option `{field}`", index + 1));
                }
                stop_after_first = value.trim() == "true";
            } else {
                let formatter = field.trim_matches(|character| matches!(character, '\'' | '"'));
                if formatter.is_empty() || formatter.chars().any(char::is_whitespace) {
                    return Err(format!("formater:{}: invalid formatter name", index + 1));
                }
                formatters.push(formatter.to_string());
            }
        }
        if formatters.is_empty() {
            return Err(format!(
                "formater:{}: formatter list cannot be empty",
                index + 1
            ));
        }
        if rules
            .insert(
                filetype.clone(),
                FormatterRule {
                    formatters,
                    stop_after_first,
                },
            )
            .is_some()
        {
            return Err(format!(
                "formater:{}: duplicate filetype `{filetype}`",
                index + 1
            ));
        }
    }
    Ok(rules)
}

fn filetype_for_path(path: &Path) -> String {
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    match filename.to_ascii_lowercase().as_str() {
        "dockerfile" => return "dockerfile".to_string(),
        "makefile" => return "makefile".to_string(),
        _ => {}
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or(filename)
        .to_ascii_lowercase();
    match extension.as_str() {
        "py" => "python".to_string(),
        "js" | "mjs" | "cjs" => "javascript".to_string(),
        "jsx" => "javascriptreact".to_string(),
        "ts" | "mts" | "cts" => "typescript".to_string(),
        "tsx" => "typescriptreact".to_string(),
        "json" | "jsonc" => "json".to_string(),
        _ => extension,
    }
}

fn formatter_command(formatter: &str, filename: &Path) -> (OsString, Vec<OsString>) {
    let path = filename.as_os_str().to_os_string();
    match formatter {
        "ruff_format" => (
            OsString::from("ruff"),
            ["format".into(), "--stdin-filename".into(), path, "-".into()].into(),
        ),
        "prettierd" => (OsString::from("prettierd"), vec![path]),
        "prettier" => (
            OsString::from("prettier"),
            ["--stdin-filepath".into(), path].into(),
        ),
        "stylua" => (
            OsString::from("stylua"),
            [
                "--search-parent-directories".into(),
                "--stdin-filepath".into(),
                path,
                "-".into(),
            ]
            .into(),
        ),
        command => (OsString::from(command), Vec::new()),
    }
}

fn local_formatter_executable(formatter: &str, filename: &Path) -> Option<std::path::PathBuf> {
    let binary = match formatter {
        "ruff_format" => "ruff",
        "prettierd" => "prettierd",
        "prettier" => "prettier",
        "stylua" => "stylua",
        command => command,
    };
    if Path::new(binary).components().count() > 1 {
        return None;
    }

    for directory in filename.parent()?.ancestors() {
        let candidates = [
            directory.join("node_modules").join(".bin").join(binary),
            directory.join(".venv").join("bin").join(binary),
            directory.join("venv").join("bin").join(binary),
            directory.join("env").join("bin").join(binary),
        ];
        if let Some(executable) = candidates.into_iter().find(|candidate| candidate.is_file()) {
            return Some(executable);
        }
    }
    None
}

fn assignment_indent(line: &str) -> Option<usize> {
    let indent = line.bytes().take_while(|byte| *byte == b' ').count();
    let statement = line[indent..].trim_end_matches('\r');
    let (name, value) = statement.split_once('=')?;
    let name = name.trim();
    if name.is_empty()
        || value.trim_start().starts_with('=')
        || !name.chars().enumerate().all(|(index, character)| {
            if index == 0 {
                character == '_' || character.is_ascii_alphabetic()
            } else {
                character == '_' || character.is_ascii_alphanumeric()
            }
        })
    {
        return None;
    }
    Some(indent)
}

fn repair_python_indentation(input: &str) -> Option<String> {
    let mut lines: Vec<String> = input.split('\n').map(str::to_string).collect();
    let mut repair = None;

    for (index, line) in lines.iter().enumerate() {
        let Some(indent) = assignment_indent(line) else {
            continue;
        };
        if indent % 4 == 0 {
            continue;
        }
        let target = match indent % 4 {
            1 => indent - 1,
            3 => indent + 1,
            _ => continue,
        };
        let has_sibling = [
            index.checked_sub(1),
            (index + 1 < lines.len()).then_some(index + 1),
        ]
        .into_iter()
        .flatten()
        .any(|neighbor| assignment_indent(&lines[neighbor]) == Some(target));
        if !has_sibling {
            continue;
        }
        if repair.replace((index, target)).is_some() {
            return None;
        }
    }

    let (index, target) = repair?;
    let line = &lines[index];
    let indent = line.bytes().take_while(|byte| *byte == b' ').count();
    lines[index] = format!("{}{}", " ".repeat(target), &line[indent..]);
    Some(lines.join("\n"))
}

fn run_formatter(
    formatter: &str,
    filename: &Path,
    input: &str,
    working_directory: &Path,
) -> Result<Option<String>, String> {
    let (program, args) = formatter_command(formatter, filename);
    let program = local_formatter_executable(formatter, filename)
        .map(OsString::from)
        .unwrap_or(program);
    let mut child = match Command::new(&program)
        .args(args)
        .current_dir(working_directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not start `{formatter}`: {error}")),
    };

    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        return Err(format!("could not open stdin for `{formatter}`"));
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        return Err(format!("could not capture stdout from `{formatter}`"));
    };
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill();
        return Err(format!("could not capture stderr from `{formatter}`"));
    };

    let input = input.as_bytes().to_vec();
    let writer = thread::spawn(move || stdin.write_all(&input));
    let stdout_reader = thread::spawn(move || {
        let mut output = Vec::new();
        let result = stdout.take(64 * 1024 * 1024).read_to_end(&mut output);
        result.map(|_| output)
    });
    let stderr_reader = thread::spawn(move || {
        let mut output = Vec::new();
        let result = stderr.take(1024 * 1024).read_to_end(&mut output);
        result.map(|_| output)
    });

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < FORMAT_TIMEOUT => {
                thread::sleep(Duration::from_millis(10))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = writer.join();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(format!(
                    "`{formatter}` timed out after {} ms",
                    FORMAT_TIMEOUT.as_millis()
                ));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = writer.join();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(format!("could not wait for `{formatter}`: {error}"));
            }
        }
    };

    writer
        .join()
        .map_err(|_| format!("stdin writer for `{formatter}` stopped unexpectedly"))?
        .map_err(|error| format!("could not send buffer to `{formatter}`: {error}"))?;
    let stdout = stdout_reader
        .join()
        .map_err(|_| format!("stdout reader for `{formatter}` stopped unexpectedly"))?
        .map_err(|error| format!("could not read `{formatter}` output: {error}"))?;
    let stderr = stderr_reader
        .join()
        .map_err(|_| format!("stderr reader for `{formatter}` stopped unexpectedly"))?
        .map_err(|error| format!("could not read `{formatter}` error output: {error}"))?;

    if !status.success() {
        let details = String::from_utf8_lossy(&stderr).trim().to_string();
        return Err(if details.is_empty() {
            format!("`{formatter}` exited with {status}")
        } else {
            format!("`{formatter}` failed: {details}")
        });
    }
    String::from_utf8(stdout)
        .map(Some)
        .map_err(|error| format!("`{formatter}` returned invalid UTF-8: {error}"))
}

pub fn format_for_save(path: &Path, input: &str) -> Result<Option<FormatResult>, String> {
    let config_path = crate::editor::ow_config_dir().join("formater");
    format_for_save_with_config(path, input, &config_path)
}

fn format_for_save_with_config(
    path: &Path,
    input: &str,
    config_path: &Path,
) -> Result<Option<FormatResult>, String> {
    let config = match std::fs::read_to_string(&config_path) {
        Ok(contents) => parse_config(&contents)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not read {}: {error}", config_path.display())),
    };
    let filetype = filetype_for_path(path);
    let Some(rule) = config.get(&filetype) else {
        return Ok(None);
    };

    let filename = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("could not resolve file path: {error}"))?
            .join(path)
    };
    let working_directory = filename.parent().unwrap_or_else(|| Path::new("."));
    let mut output = input.to_string();
    let mut found = false;
    for formatter in &rule.formatters {
        let formatted = match run_formatter(formatter, &filename, &output, working_directory) {
            Err(error)
                if filetype == "python"
                    && formatter == "ruff_format"
                    && error.contains("unindent does not match any outer indentation level") =>
            {
                let Some(repaired) = repair_python_indentation(&output) else {
                    return Err(error);
                };
                match run_formatter(formatter, &filename, &repaired, working_directory) {
                    Ok(Some(formatted)) => Some(formatted),
                    Ok(None) => return Err(error),
                    Err(retry_error) => return Err(retry_error),
                }
            }
            result => result?,
        };
        let Some(formatted) = formatted else {
            continue;
        };
        output = formatted;
        found = true;
        if rule.stop_after_first {
            break;
        }
    }
    if !found {
        return Ok(None);
    }
    Ok(Some(FormatResult { text: output }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_simple_formatter_lists_and_legacy_lua_style() {
        let config =
            parse_config("python = ruff_format\njavascript = prettierd, prettier").unwrap();
        assert_eq!(config["python"].formatters, ["ruff_format"]);
        assert!(config["python"].stop_after_first);
        assert_eq!(config["javascript"].formatters, ["prettierd", "prettier"]);
        assert!(config["javascript"].stop_after_first);

        let legacy =
            parse_config("javascript = { 'prettierd', 'prettier', stop_after_first = true },")
                .unwrap();
        assert_eq!(legacy["javascript"].formatters, ["prettierd", "prettier"]);
    }

    #[test]
    fn repairs_one_space_indentation_outlier_between_assignments() {
        let source = "class Filters:\n     first = 1\n    second = 2\n";
        assert_eq!(
            repair_python_indentation(source).as_deref(),
            Some("class Filters:\n    first = 1\n    second = 2\n")
        );
    }

    #[test]
    fn does_not_guess_when_python_indentation_is_ambiguous() {
        let source = "first = 1\n second = 2\nthird = 3\n fourth = 4\nfifth = 5\n";
        assert!(repair_python_indentation(source).is_none());
    }

    #[test]
    fn skips_silently_when_no_configured_formatter_is_installed() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "ow-missing-formatter-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&directory).unwrap();
        let config_path = directory.join("formater");
        let filename = directory.join("main.js");
        let formatter = format!("ow-missing-formatter-{unique}");
        std::fs::write(&config_path, format!("javascript = {formatter}")).unwrap();

        assert!(
            format_for_save_with_config(&filename, "const x=1;", &config_path)
                .unwrap()
                .is_none()
        );

        std::fs::remove_file(config_path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn maps_extensions_to_config_filetypes() {
        assert_eq!(
            filetype_for_path(Path::new("component.jsx")),
            "javascriptreact"
        );
        assert_eq!(
            filetype_for_path(Path::new("component.tsx")),
            "typescriptreact"
        );
        assert_eq!(filetype_for_path(Path::new("script.py")), "python");
        assert_eq!(filetype_for_path(Path::new("Dockerfile")), "dockerfile");
    }

    #[test]
    fn format_on_save_preference_accepts_only_boolean_values() {
        assert!(parse_enabled("true\n").unwrap());
        assert!(!parse_enabled("false").unwrap());
        assert!(parse_enabled("yes").is_err());
    }

    #[test]
    fn format_on_save_preference_is_persisted() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("ow-format-pref-{}-{unique}", std::process::id()));
        let path = directory.join("format-on-save");
        assert!(!read_enabled(&path).unwrap());
        write_enabled(&path, true).unwrap();
        assert!(read_enabled(&path).unwrap());
        write_enabled(&path, false).unwrap();
        assert!(!read_enabled(&path).unwrap());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn passes_buffer_contents_to_formatter_stdin() {
        let output = run_formatter(
            "cat",
            Path::new("example.txt"),
            "some content",
            &std::env::temp_dir(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(output, "some content");
    }

    #[test]
    fn configured_formatter_is_selected_by_filetype() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("ow-format-config-{}-{unique}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let config_path = directory.join("formater");
        std::fs::write(&config_path, "python = { 'cat' },").unwrap();

        let formatted =
            format_for_save_with_config(Path::new("script.py"), "print('ok')\n", &config_path)
                .unwrap()
                .unwrap();
        assert_eq!(formatted.text, "print('ok')\n");

        std::fs::remove_file(config_path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn finds_formatters_in_project_node_and_python_environments() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ow-local-formatters-{}-{unique}",
            std::process::id()
        ));
        let frontend_file = root.join("frontend/src/App.jsx");
        let prettier = root.join("frontend/node_modules/.bin/prettier");
        let backend_file = root.join("backend/src/main.py");
        let ruff = root.join("backend/.venv/bin/ruff");
        std::fs::create_dir_all(frontend_file.parent().unwrap()).unwrap();
        std::fs::create_dir_all(prettier.parent().unwrap()).unwrap();
        std::fs::create_dir_all(backend_file.parent().unwrap()).unwrap();
        std::fs::create_dir_all(ruff.parent().unwrap()).unwrap();
        std::fs::write(&prettier, "").unwrap();
        std::fs::write(&ruff, "").unwrap();

        assert_eq!(
            local_formatter_executable("prettier", &frontend_file).as_deref(),
            Some(prettier.as_path())
        );
        assert_eq!(
            local_formatter_executable("ruff_format", &backend_file).as_deref(),
            Some(ruff.as_path())
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
