use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AiConfig {
    #[serde(rename = "provider")]
    pub providers: BTreeMap<String, AiProvider>,
    #[serde(
        rename = "aiCompletionEnabled",
        default,
        skip_serializing_if = "is_false"
    )]
    pub completion_enabled: bool,
    #[serde(rename = "activeProvider", skip_serializing_if = "Option::is_none")]
    pub active_provider: Option<String>,
    #[serde(rename = "activeModel", skip_serializing_if = "Option::is_none")]
    pub active_model: Option<String>,
    #[serde(rename = "mcp")]
    pub mcp: BTreeMap<String, crate::mcp::McpServerConfig>,
    #[serde(skip_serializing_if = "EditorSettings::is_empty")]
    pub editor: EditorSettings,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Clone, Copy, Debug)]
pub enum EditorBooleanSetting {
    LineNumbers,
    RelativeLineNumbers,
    FormatOnSave,
    LspEnabled,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct EditorSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(rename = "lineNumbers", skip_serializing_if = "Option::is_none")]
    pub line_numbers: Option<bool>,
    #[serde(
        rename = "relativeLineNumbers",
        skip_serializing_if = "Option::is_none"
    )]
    pub relative_line_numbers: Option<bool>,
    #[serde(rename = "formatOnSave", skip_serializing_if = "Option::is_none")]
    pub format_on_save: Option<bool>,
    #[serde(rename = "lspEnabled", skip_serializing_if = "Option::is_none")]
    pub lsp_enabled: Option<bool>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl EditorSettings {
    fn is_empty(&self) -> bool {
        self.theme.is_none()
            && self.line_numbers.is_none()
            && self.relative_line_numbers.is_none()
            && self.format_on_save.is_none()
            && self.lsp_enabled.is_none()
            && self.extra.is_empty()
    }

    fn get(&self, setting: EditorBooleanSetting) -> Option<bool> {
        match setting {
            EditorBooleanSetting::LineNumbers => self.line_numbers,
            EditorBooleanSetting::RelativeLineNumbers => self.relative_line_numbers,
            EditorBooleanSetting::FormatOnSave => self.format_on_save,
            EditorBooleanSetting::LspEnabled => self.lsp_enabled,
        }
    }

    pub(crate) fn set(&mut self, setting: EditorBooleanSetting, value: bool) {
        match setting {
            EditorBooleanSetting::LineNumbers => self.line_numbers = Some(value),
            EditorBooleanSetting::RelativeLineNumbers => self.relative_line_numbers = Some(value),
            EditorBooleanSetting::FormatOnSave => self.format_on_save = Some(value),
            EditorBooleanSetting::LspEnabled => self.lsp_enabled = Some(value),
        }
    }

    pub(crate) fn set_theme(&mut self, theme: String) {
        self.theme = Some(theme);
    }
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AiProvider {
    pub name: String,
    pub npm: Option<String>,
    pub options: AiProviderOptions,
    pub models: BTreeMap<String, AiModel>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AiProviderOptions {
    #[serde(rename = "baseURL")]
    pub base_url: String,
    #[serde(rename = "caCert", skip_serializing_if = "Option::is_none")]
    pub ca_cert: Option<String>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AiModel {
    pub name: String,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

pub fn config_path() -> PathBuf {
    crate::editor::ow_config_dir().join("ow.json")
}

pub fn prompt_path() -> PathBuf {
    crate::editor::ow_config_dir().join("prompt")
}

pub fn load_custom_prompt() -> Result<Option<String>, String> {
    read_custom_prompt(&prompt_path())
}

fn read_custom_prompt(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(prompt) if prompt.trim().is_empty() => Ok(None),
        Ok(prompt) => Ok(Some(prompt)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Could not read {}: {error}", path.display())),
    }
}

pub fn load_config() -> Result<AiConfig, String> {
    load_config_from_dir(&crate::editor::ow_config_dir())
}

fn load_config_from_dir(directory: &Path) -> Result<AiConfig, String> {
    let path = directory.join("ow.json");
    let mut config = match fs::read_to_string(&path) {
        Ok(contents) => serde_json::from_str(&contents)
            .map_err(|error| format!("Could not parse {}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let legacy_path = directory.join("ai.json");
            match fs::read_to_string(&legacy_path) {
                Ok(contents) => serde_json::from_str(&contents)
                    .map_err(|error| format!("Could not parse {}: {error}", legacy_path.display())),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    Ok(AiConfig::default())
                }
                Err(error) => Err(format!("Could not read {}: {error}", legacy_path.display())),
            }
        }
        Err(error) => Err(format!("Could not read {}: {error}", path.display())),
    }?;
    migrate_legacy_editor_settings(&mut config, directory, &path)?;
    Ok(config)
}

pub fn save_config(config: &AiConfig) -> Result<(), String> {
    save_config_at(config, &config_path())
}

fn save_config_at(config: &AiConfig, path: &Path) -> Result<(), String> {
    let directory = path
        .parent()
        .ok_or("AI config path has no parent directory")?;
    fs::create_dir_all(directory)
        .map_err(|error| format!("Could not create {}: {error}", directory.display()))?;
    let contents = serde_json::to_string_pretty(config)
        .map_err(|error| format!("Could not serialize AI configuration: {error}"))?;
    fs::write(path, format!("{contents}\n"))
        .map_err(|error| format!("Could not write {}: {error}", path.display()))
}

pub fn boolean_setting(setting: EditorBooleanSetting) -> Result<bool, String> {
    Ok(load_config()?.editor.get(setting).unwrap_or(false))
}

pub fn set_editor_theme(theme: &str) -> Result<(), String> {
    let mut config = load_config()?;
    config.editor.set_theme(theme.to_string());
    save_config(&config)
}

fn migrate_legacy_editor_settings(
    config: &mut AiConfig,
    directory: &Path,
    config_path: &Path,
) -> Result<(), String> {
    let legacy_settings = [
        ("line-numbers", EditorBooleanSetting::LineNumbers),
        (
            "relative-line-numbers",
            EditorBooleanSetting::RelativeLineNumbers,
        ),
        ("format-on-save", EditorBooleanSetting::FormatOnSave),
        ("lsp", EditorBooleanSetting::LspEnabled),
    ];
    let mut legacy_paths = Vec::new();
    let mut changed = false;

    for (filename, setting) in legacy_settings {
        let path = directory.join(filename);
        let contents = match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("Could not read {}: {error}", path.display())),
        };
        if config.editor.get(setting).is_none() {
            let value = match contents.trim() {
                "true" => true,
                "false" => false,
                _ => {
                    return Err(format!("{} must contain `true` or `false`", path.display()));
                }
            };
            config.editor.set(setting, value);
            changed = true;
        }
        legacy_paths.push(path);
    }

    let legacy_theme = directory.join("theme");
    match fs::read_to_string(&legacy_theme) {
        Ok(theme) => {
            if config.editor.theme.is_none() {
                config.editor.set_theme(theme.trim().to_string());
                changed = true;
            }
            legacy_paths.push(legacy_theme);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Could not read {}: {error}",
                legacy_theme.display()
            ));
        }
    }

    if changed {
        save_config_at(config, config_path)?;
    }
    for path in legacy_paths {
        fs::remove_file(&path).map_err(|error| {
            format!(
                "Could not remove migrated setting {}: {error}",
                path.display()
            )
        })?;
    }
    Ok(())
}

fn provider_key_path(provider_id: &str) -> PathBuf {
    let encoded_id = provider_id
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    crate::editor::ow_config_dir()
        .join("ai-keys")
        .join(encoded_id)
}

pub fn save_api_key(provider_id: &str, key: &str) -> Result<(), String> {
    let path = provider_key_path(provider_id);
    let directory = path.parent().ok_or("AI key path has no parent directory")?;
    fs::create_dir_all(directory)
        .map_err(|error| format!("Could not create {}: {error}", directory.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("Could not protect {}: {error}", directory.display()))?;
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|error| format!("Could not store API key: {error}"))?;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("Could not protect API key file: {error}"))?;
        file.write_all(key.trim().as_bytes())
            .map_err(|error| format!("Could not store API key: {error}"))?;
    }
    #[cfg(not(unix))]
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .map_err(|error| format!("Could not store API key: {error}"))?;
        file.write_all(key.trim().as_bytes())
            .map_err(|error| format!("Could not store API key: {error}"))?;
    }
    Ok(())
}

pub fn load_api_key(provider_id: &str) -> Result<String, String> {
    let path = provider_key_path(provider_id);
    let key = fs::read_to_string(&path)
        .map_err(|error| format!("No API key stored for provider {provider_id}: {error}"))?;
    let key = key.trim().to_string();
    if key.is_empty() {
        return Err(format!("API key for provider {provider_id} is empty"));
    }
    Ok(key)
}

pub fn active_provider(config: &AiConfig) -> Option<(&str, &str, &AiProvider, &AiModel)> {
    let provider_id = config.active_provider.as_deref()?;
    let model_id = config.active_model.as_deref()?;
    let provider = config.providers.get(provider_id)?;
    let model = provider.models.get(model_id)?;
    Some((provider_id, model_id, provider, model))
}

pub fn completion_endpoint(base_url: &str) -> Result<String, String> {
    let base_url = base_url.trim().trim_end_matches('/');
    if !(base_url.starts_with("https://") || base_url.starts_with("http://")) {
        return Err("AI provider baseURL must start with http:// or https://".into());
    }
    if base_url.ends_with("/chat/completions") {
        Ok(base_url.to_string())
    } else {
        Ok(format!("{base_url}/chat/completions"))
    }
}

pub fn resolve_ca_cert_path(path: &str) -> PathBuf {
    if path == "~" {
        return std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(path));
    }
    if let Some(path) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(path);
        }
    }
    PathBuf::from(path)
}

fn build_agent(ca_cert: Option<&Path>) -> Result<ureq::Agent, String> {
    let builder = ureq::AgentBuilder::new().timeout(Duration::from_secs(8));
    let Some(ca_cert) = ca_cert else {
        return Ok(builder.build());
    };
    let file = File::open(ca_cert).map_err(|error| {
        format!(
            "Could not open AI CA certificate {}: {error}",
            ca_cert.display()
        )
    })?;
    let mut certificates = rustls_pemfile::certs(&mut BufReader::new(file))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            format!(
                "Could not parse AI CA certificate {}: {error}",
                ca_cert.display()
            )
        })?;
    if certificates.is_empty() {
        return Err(format!(
            "No PEM certificates found in {}",
            ca_cert.display()
        ));
    }

    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for certificate in certificates.drain(..) {
        roots
            .add(certificate)
            .map_err(|error| format!("Invalid AI CA certificate {}: {error}", ca_cert.display()))?;
    }
    let tls_config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(builder.tls_config(Arc::new(tls_config)).build())
}

pub fn request_completion(
    provider_id: &str,
    model_id: &str,
    base_url: &str,
    ca_cert: Option<&Path>,
    api_key: &str,
    context: &str,
    custom_prompt: Option<&str>,
) -> Result<String, String> {
    let endpoint = completion_endpoint(base_url)?;
    let mut system_prompt = "You are an inline code completion engine. Return only the exact code to insert at the cursor. Do not include markdown, explanations, or text already present after the cursor. Keep the completion concise. For natural-language text such as comments, documentation, and user-facing strings, use Brazilian Portuguese or English, never Spanish. Follow the language used nearby when it is Brazilian Portuguese or English; otherwise prefer English. Do not translate identifiers or change the surrounding code style.".to_string();
    if let Some(custom_prompt) = custom_prompt {
        system_prompt.push_str("\n\nAdditional user rules (apply when relevant, but do not override the output and language requirements above):\n");
        system_prompt.push_str(custom_prompt);
    }
    let body = json!({
        "model": model_id,
        "stream": false,
        "temperature": 0.1,
        "max_tokens": 160,
        "messages": [
            {
                "role": "system",
                "content": system_prompt
            },
            { "role": "user", "content": context }
        ]
    });
    let agent = build_agent(ca_cert)?;
    let response = agent
        .post(&endpoint)
        .set("Authorization", &format!("Bearer {api_key}"))
        .set("Content-Type", "application/json")
        .send_string(&body.to_string())
        .map_err(|error| format!("AI request to provider {provider_id} failed: {error}"))?;
    let response_body = response
        .into_string()
        .map_err(|error| format!("Could not read response from provider {provider_id}: {error}"))?;
    let response: Value = serde_json::from_str(&response_body)
        .map_err(|error| format!("Invalid response from provider {provider_id}: {error}"))?;
    let completion = response
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Provider {provider_id} returned no completion text"))?
        .trim_end()
        .to_string();
    if completion.trim().is_empty() {
        return Err(format!(
            "Provider {provider_id} returned an empty completion"
        ));
    }
    Ok(completion)
}

pub fn select_provider(config: &mut AiConfig, provider_id: &str) -> Result<(), String> {
    let provider = config
        .providers
        .get(provider_id)
        .ok_or_else(|| format!("Unknown AI provider: {provider_id}"))?;
    let model_id = provider
        .models
        .keys()
        .next()
        .ok_or_else(|| format!("Provider {provider_id} has no models"))?
        .clone();
    config.active_provider = Some(provider_id.to_string());
    config.active_model = Some(model_id);
    Ok(())
}

pub fn select_model(config: &mut AiConfig, model_id: &str) -> Result<(), String> {
    let provider_id = config
        .active_provider
        .as_deref()
        .ok_or("Select an AI provider first")?;
    let provider = config
        .providers
        .get(provider_id)
        .ok_or_else(|| format!("Unknown AI provider: {provider_id}"))?;
    if !provider.models.contains_key(model_id) {
        return Err(format!(
            "Unknown model for provider {provider_id}: {model_id}"
        ));
    }
    config.active_model = Some(model_id.to_string());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    const EXAMPLE: &str = r#"{
      "provider": {
        "example-provider": {
          "npm": "@ai-sdk/openai-compatible",
          "name": "Example provider",
          "options": {
            "baseURL": "https://api.example.com/v1",
            "caCert": "/path/to/custom-ca.pem"
          },
          "models": { "example-model": { "name": "Example model" } }
        }
      }
    }"#;

    #[test]
    fn migrates_editor_preferences_into_ow_json_without_moving_lists() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "ow-settings-migration-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("ow.json"),
            r#"{
              "provider": {},
              "mcp": {},
              "customList": ["kept"],
              "editor": {"lspEnabled": true, "futureOption": "kept"}
            }"#,
        )
        .unwrap();
        fs::write(directory.join("line-numbers"), "true\n").unwrap();
        fs::write(directory.join("relative-line-numbers"), "false\n").unwrap();
        fs::write(directory.join("format-on-save"), "true\n").unwrap();
        fs::write(directory.join("lsp"), "false\n").unwrap();
        fs::write(directory.join("theme"), "solar\n").unwrap();
        fs::write(directory.join("bookmarks"), "/tmp/example.rs\n").unwrap();

        let mut config = load_config_from_dir(&directory).unwrap();
        assert_eq!(config.editor.theme.as_deref(), Some("solar"));
        assert_eq!(config.editor.line_numbers, Some(true));
        assert_eq!(config.editor.relative_line_numbers, Some(false));
        assert_eq!(config.editor.format_on_save, Some(true));
        assert_eq!(config.editor.lsp_enabled, Some(true));

        let saved: Value =
            serde_json::from_str(&fs::read_to_string(directory.join("ow.json")).unwrap()).unwrap();
        assert_eq!(saved["customList"], json!(["kept"]));
        assert_eq!(saved["editor"]["futureOption"], "kept");
        assert_eq!(saved["editor"]["theme"], "solar");
        assert_eq!(saved["editor"]["lineNumbers"], true);
        assert_eq!(
            fs::read_to_string(directory.join("bookmarks")).unwrap(),
            "/tmp/example.rs\n"
        );
        for old_setting in [
            "line-numbers",
            "relative-line-numbers",
            "format-on-save",
            "lsp",
            "theme",
        ] {
            assert!(!directory.join(old_setting).exists());
        }

        config.editor.set(EditorBooleanSetting::FormatOnSave, false);
        save_config_at(&config, &directory.join("ow.json")).unwrap();
        let saved: Value =
            serde_json::from_str(&fs::read_to_string(directory.join("ow.json")).unwrap()).unwrap();
        assert_eq!(saved["editor"]["formatOnSave"], false);

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn reads_openai_compatible_provider_config_and_preserves_provider_fields() {
        let mut config: AiConfig = serde_json::from_str(EXAMPLE).unwrap();
        select_provider(&mut config, "example-provider").unwrap();

        let (provider_id, model_id, provider, model) = active_provider(&config).unwrap();
        assert_eq!(provider_id, "example-provider");
        assert_eq!(model_id, "example-model");
        assert_eq!(provider.name, "Example provider");
        assert_eq!(provider.npm.as_deref(), Some("@ai-sdk/openai-compatible"));
        assert_eq!(model.name, "Example model");

        let saved = serde_json::to_value(config).unwrap();
        assert_eq!(
            saved
                .pointer("/provider/example-provider/options/baseURL")
                .and_then(Value::as_str),
            Some("https://api.example.com/v1")
        );
        assert_eq!(
            saved
                .pointer("/provider/example-provider/options/caCert")
                .and_then(Value::as_str),
            Some("/path/to/custom-ca.pem")
        );
        assert_eq!(
            saved.get("activeProvider").and_then(Value::as_str),
            Some("example-provider")
        );
    }

    #[test]
    fn builds_openai_compatible_completion_url() {
        assert_eq!(
            completion_endpoint("https://example.test/v1/").unwrap(),
            "https://example.test/v1/chat/completions"
        );
        assert_eq!(
            completion_endpoint("https://example.test/v1/chat/completions").unwrap(),
            "https://example.test/v1/chat/completions"
        );
        assert!(completion_endpoint("example.test/v1").is_err());
    }

    #[test]
    fn reports_invalid_custom_ca_file() {
        let path =
            std::env::temp_dir().join(format!("ow-invalid-ai-ca-{}.pem", std::process::id()));
        fs::write(&path, "not a PEM certificate").unwrap();

        assert!(build_agent(Some(&path)).is_err());

        fs::remove_file(path).unwrap();
    }

    #[test]
    fn sends_openai_compatible_request_and_reads_completion() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut headers = Vec::new();
            let mut content_length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        content_length = value.trim().parse::<usize>().unwrap();
                    }
                }
                headers.push(line);
            }
            let mut body = vec![0; content_length];
            reader.read_exact(&mut body).unwrap();
            drop(reader);
            let response = r#"{"choices":[{"message":{"content":"  println!(\"hello\");"}}]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.len(),
                response,
            )
            .unwrap();
            (headers.join(""), String::from_utf8(body).unwrap())
        });

        let completion = request_completion(
            "local",
            "test-model",
            &format!("http://{address}/v1"),
            None,
            "test-secret",
            "fn main() {",
            Some("Use descriptive variable names."),
        )
        .unwrap();
        let (headers, body) = server.join().unwrap();
        let request: Value = serde_json::from_str(&body).unwrap();

        assert_eq!(completion, "  println!(\"hello\");");
        assert!(headers.contains("Authorization: Bearer test-secret"));
        assert_eq!(request["model"], "test-model");
        let system_prompt = request["messages"][0]["content"].as_str().unwrap();
        assert!(system_prompt.contains("Brazilian Portuguese or English, never Spanish"));
        assert!(system_prompt.contains("Use descriptive variable names."));
        assert_eq!(request["messages"][1]["content"], "fn main() {");
    }

    #[test]
    fn reads_optional_custom_prompt_file() {
        let path = std::env::temp_dir().join(format!("ow-ai-prompt-{}.txt", std::process::id()));
        fs::write(&path, "Prefer clear names.\n").unwrap();

        assert_eq!(
            read_custom_prompt(&path).unwrap().as_deref(),
            Some("Prefer clear names.\n")
        );

        fs::remove_file(&path).unwrap();
        assert_eq!(read_custom_prompt(&path).unwrap(), None);
    }
}
