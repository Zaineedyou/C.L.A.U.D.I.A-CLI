use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::env;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::task::JoinSet;
use tokio::time::timeout;

const PROTOCOL_VERSION: &str = "2025-03-26";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_SERVERS: usize = 16;
const MAX_TOOLS: usize = 128;
const MAX_DESCRIPTION_CHARS: usize = 2_048;
const MAX_SCHEMA_BYTES: usize = 16 * 1024;
const MAX_OUTPUT_BYTES: usize = 60_000;

#[derive(Clone, Debug)]
struct ServerConfig {
    name: String,
    command: String,
    args: Vec<String>,
    env: HashMap<String, String>,
}

#[derive(Clone, Debug)]
struct Tool {
    name: String,
    description: String,
    schema: Value,
}

struct RegisteredServer {
    config: ServerConfig,
    tools: Vec<Tool>,
    session: Mutex<McpSession>,
}

/// A snapshot of the MCP stdio servers and tools available in the local config.
#[derive(Default)]
pub struct Registry {
    servers: Vec<RegisteredServer>,
    warnings: Vec<String>,
}

impl Registry {
    /// Load local MCP configuration and discover tools from each configured server.
    pub async fn discover() -> Result<Self> {
        let Some(path) = config_path() else {
            return Ok(Self {
                servers: Vec::new(),
                warnings: Vec::new(),
            });
        };
        let config_text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    servers: Vec::new(),
                    warnings: Vec::new(),
                });
            }
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        };
        let document: Value = serde_json::from_str(&config_text)
            .with_context(|| format!("parsing {}", path.display()))?;
        let configs = parse_config(&document)?;
        let mut pending = JoinSet::new();
        for config in configs.into_iter().take(MAX_SERVERS) {
            pending.spawn(async move {
                let result = discover_one(&config).await;
                (config, result)
            });
        }
        let mut servers = Vec::new();
        let mut warnings = Vec::new();
        let mut total_tools = 0usize;
        while let Some(joined) = pending.join_next().await {
            let (config, result) = match joined {
                Ok(value) => value,
                Err(error) => {
                    warnings.push(format!("MCP server task gagal: {error}"));
                    continue;
                }
            };
            let (session, mut tools) = match result {
                Ok(value) => value,
                Err(error) => {
                    warnings.push(format!("{}: {error:#}", config.name));
                    continue;
                }
            };
            if total_tools >= MAX_TOOLS {
                break;
            }
            let remaining = MAX_TOOLS - total_tools;
            tools.truncate(remaining);
            total_tools += tools.len();
            servers.push(RegisteredServer {
                config,
                tools,
                session: Mutex::new(session),
            });
        }
        Ok(Self { servers, warnings })
    }

    /// Return tools in OpenAI function-calling format.
    pub fn definitions(&self) -> Vec<Value> {
        self.servers
            .iter()
            .flat_map(|server| {
                server.tools.iter().map(move |tool| {
                    let mut description = truncate_chars(&tool.description, MAX_DESCRIPTION_CHARS);
                    if tool.description.chars().count() > MAX_DESCRIPTION_CHARS {
                        description.push_str("…");
                    }
                    json!({
                        "type": "function",
                        "function": {
                            "name": tool_qualified_name(&server.config.name, &tool.name),
                            "description": description,
                            "parameters": bounded_schema(&tool.schema),
                        }
                    })
                })
            })
            .collect()
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Invoke a discovered tool by its `mcp__<server>__<tool>` name.
    pub async fn call(&self, qualified_name: &str, args: Value) -> Result<String> {
        let server = self.servers.iter().find(|server| {
            server
                .tools
                .iter()
                .any(|tool| tool_qualified_name(&server.config.name, &tool.name) == qualified_name)
        });
        let server = server.ok_or_else(|| anyhow!("unknown MCP tool '{qualified_name}'"))?;
        let tool = server
            .tools
            .iter()
            .find(|tool| tool_qualified_name(&server.config.name, &tool.name) == qualified_name)
            .ok_or_else(|| anyhow!("unknown MCP tool '{qualified_name}'"))?;
        let mut session = server.session.lock().await;
        let response = session
            .request(
                "tools/call",
                json!({ "name": tool.name, "arguments": args }),
            )
            .await?;
        if response.get("isError").and_then(Value::as_bool) == Some(true) {
            bail!("MCP tool call failed: {}", result_text_or_json(&response));
        }
        Ok(result_text_or_json(&response))
    }
}

async fn discover_one(config: &ServerConfig) -> Result<(McpSession, Vec<Tool>)> {
    let mut session = McpSession::start(config).await?;
    let response = session.request("tools/list", json!({})).await?;
    let tools = response
        .get("tools")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("tools/list result has no tools array"))?
        .iter()
        .filter_map(parse_tool)
        .filter(|tool| valid_function_name(&tool_qualified_name(&config.name, &tool.name)))
        .collect();
    Ok((session, tools))
}

fn config_path() -> Option<PathBuf> {
    if let Some(config_home) = env::var_os("XDG_CONFIG_HOME") {
        if !config_home.is_empty() {
            return Some(PathBuf::from(config_home).join("claudia").join("mcp.json"));
        }
    }
    env::var_os("HOME").map(|home| {
        PathBuf::from(home)
            .join(".config")
            .join("claudia")
            .join("mcp.json")
    })
}

fn parse_config(document: &Value) -> Result<Vec<ServerConfig>> {
    let mut parsed = Vec::new();
    let mut seen = std::collections::HashSet::new();

    if let Some(servers) = document.get("mcpServers").and_then(Value::as_object) {
        for (name, entry) in servers {
            if parsed.len() >= MAX_SERVERS {
                break;
            }
            if let Some(config) = parse_standard_server(name, entry)? {
                seen.insert(name.clone());
                parsed.push(config);
            }
        }
    }

    if let Some(servers) = document.get("mcp").and_then(Value::as_object) {
        for (name, entry) in servers {
            if parsed.len() >= MAX_SERVERS {
                break;
            }
            if seen.contains(name) {
                continue;
            }
            if let Some(config) = parse_opencode_server(name, entry)? {
                parsed.push(config);
            }
        }
    }
    Ok(parsed)
}

fn parse_standard_server(name: &str, value: &Value) -> Result<Option<ServerConfig>> {
    let Some(object) = value.as_object() else {
        return Ok(None);
    };
    let Some(command) = object.get("command").and_then(Value::as_str) else {
        return Ok(None);
    };
    if command.trim().is_empty() {
        return Ok(None);
    }
    let args = string_array(object.get("args"));
    let env = string_map(object.get("env"));
    Ok(Some(ServerConfig {
        name: name.to_owned(),
        command: command.to_owned(),
        args,
        env,
    }))
}

fn parse_opencode_server(name: &str, value: &Value) -> Result<Option<ServerConfig>> {
    let Some(object) = value.as_object() else {
        return Ok(None);
    };
    if object.get("type").and_then(Value::as_str) != Some("local")
        || object.get("enabled").and_then(Value::as_bool) == Some(false)
    {
        return Ok(None);
    }
    let Some(command_parts) = object.get("command").and_then(Value::as_array) else {
        return Ok(None);
    };
    let parts: Vec<String> = command_parts
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let Some(command) = parts.first().filter(|command| !command.trim().is_empty()) else {
        return Ok(None);
    };
    Ok(Some(ServerConfig {
        name: name.to_owned(),
        command: command.clone(),
        args: parts.into_iter().skip(1).collect(),
        env: string_map(object.get("environment")),
    }))
}

fn string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn string_map(value: Option<&Value>) -> HashMap<String, String> {
    value
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|map| map.iter())
        .filter_map(|(key, value)| value.as_str().map(|value| (key.clone(), value.to_owned())))
        .collect()
}

fn parse_tool(value: &Value) -> Option<Tool> {
    let name = value.get("name")?.as_str()?.to_owned();
    if name.is_empty() {
        return None;
    }
    let description = value
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let schema = value
        .get("inputSchema")
        .cloned()
        .unwrap_or_else(empty_schema);
    Some(Tool {
        name,
        description,
        schema,
    })
}

fn result_text_or_json(result: &Value) -> String {
    let text = if let Some(content) = result.get("content").and_then(Value::as_array) {
        let texts: Vec<&str> = content
            .iter()
            .filter_map(|item| {
                (item.get("type").and_then(Value::as_str) == Some("text"))
                    .then(|| item.get("text").and_then(Value::as_str))
                    .flatten()
            })
            .collect();
        if !texts.is_empty() {
            texts.join("\n")
        } else {
            serde_json::to_string(result).unwrap_or_else(|_| "null".to_owned())
        }
    } else {
        serde_json::to_string(result).unwrap_or_else(|_| "null".to_owned())
    };
    if text.len() <= MAX_OUTPUT_BYTES {
        text
    } else {
        let mut end = MAX_OUTPUT_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}\n... (MCP output truncated)", &text[..end])
    }
}

struct McpSession {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpSession {
    async fn start(config: &ServerConfig) -> Result<Self> {
        let mut command = Command::new(&config.command);
        command
            .args(&config.args)
            .envs(&config.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .with_context(|| format!("starting command '{}'", config.command))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("MCP child stdin was not piped"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("MCP child stdout was not piped"))?;
        let mut session = Self {
            _child: child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        };
        let response = session
            .request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "claudia-cli", "version": env!("CARGO_PKG_VERSION") }
                }),
            )
            .await?;
        if !response.is_object() {
            bail!("initialize result must be a JSON object");
        }
        session
            .notify("notifications/initialized", json!({}))
            .await?;
        Ok(session)
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        match timeout(
            REQUEST_TIMEOUT,
            send_request(&mut self.stdin, &mut self.stdout, id, method, params),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => bail!(
                "MCP request timed out after {} seconds",
                REQUEST_TIMEOUT.as_secs()
            ),
        }
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        send_notification(&mut self.stdin, method, params).await
    }
}

async fn send_request(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value> {
    let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    write_message(stdin, &request).await?;
    read_response(stdout, id).await
}

async fn read_response(stdout: &mut BufReader<ChildStdout>, expected_id: u64) -> Result<Value> {
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = stdout
            .read_line(&mut line)
            .await
            .context("reading MCP stdio response")?;
        if bytes == 0 {
            bail!("MCP server closed stdout before responding");
        }
        let message: Value =
            serde_json::from_str(line.trim_end()).context("parsing MCP JSON-RPC response")?;
        if message.get("id").is_none() {
            // Ignore server notifications, which may be interleaved with responses.
            continue;
        }
        if message.get("id") != Some(&json!(expected_id)) {
            bail!(
                "MCP response id mismatch: expected {expected_id}, got {}",
                message["id"]
            );
        }
        if let Some(error) = message.get("error") {
            let code = error
                .get("code")
                .and_then(Value::as_i64)
                .unwrap_or_default();
            let text = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            bail!("MCP JSON-RPC error {code}: {text}");
        }
        return message
            .get("result")
            .cloned()
            .ok_or_else(|| anyhow!("MCP JSON-RPC response has neither result nor error"));
    }
}

async fn send_notification(stdin: &mut ChildStdin, method: &str, params: Value) -> Result<()> {
    write_message(
        stdin,
        &json!({ "jsonrpc": "2.0", "method": method, "params": params }),
    )
    .await
}

async fn write_message(stdin: &mut tokio::process::ChildStdin, message: &Value) -> Result<()> {
    let mut encoded = serde_json::to_vec(message)?;
    encoded.push(b'\n');
    stdin
        .write_all(&encoded)
        .await
        .context("writing MCP stdio message")?;
    stdin.flush().await.context("flushing MCP stdio message")?;
    Ok(())
}

fn tool_qualified_name(server: &str, tool: &str) -> String {
    format!("mcp__{server}__{tool}")
}

fn valid_function_name(name: &str) -> bool {
    name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn empty_schema() -> Value {
    json!({ "type": "object", "properties": {} })
}

fn bounded_schema(schema: &Value) -> Value {
    match serde_json::to_vec(schema) {
        Ok(encoded) if encoded.len() <= MAX_SCHEMA_BYTES => schema.clone(),
        _ => empty_schema(),
    }
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_mcp_servers() {
        let value = json!({
            "mcpServers": {
                "alpha": {
                    "command": "node",
                    "args": ["server.js", "--fast"],
                    "env": { "TOKEN": "secret" }
                }
            }
        });
        let parsed = parse_config(&value).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "alpha");
        assert_eq!(parsed[0].command, "node");
        assert_eq!(parsed[0].args, vec!["server.js", "--fast"]);
        assert_eq!(
            parsed[0].env.get("TOKEN").map(String::as_str),
            Some("secret")
        );
    }

    #[test]
    fn parses_opencode_local_server() {
        let value = json!({
            "mcp": {
                "local-one": {
                    "type": "local",
                    "command": ["python", "-m", "mcp_server"],
                    "environment": { "MODE": "test" },
                    "enabled": true
                }
            }
        });
        let parsed = parse_config(&value).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "local-one");
        assert_eq!(parsed[0].command, "python");
        assert_eq!(parsed[0].args, vec!["-m", "mcp_server"]);
        assert_eq!(parsed[0].env.get("MODE").map(String::as_str), Some("test"));
    }

    #[test]
    fn empty_configuration_is_successfully_empty() {
        assert!(parse_config(&json!({})).unwrap().is_empty());
        assert!(parse_config(&json!({ "mcpServers": {}, "mcp": {} }))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn uses_mcp_namespace_for_openai_definitions() {
        assert_eq!(
            tool_qualified_name("weather", "forecast"),
            "mcp__weather__forecast"
        );
        assert!(valid_function_name("mcp__weather__forecast"));
        assert!(!valid_function_name(&tool_qualified_name(
            "a-very-very-long-mcp-server-name-that-exceeds-the-provider-limit",
            "forecast"
        )));
        assert!(Registry::default().definitions().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdio_session_reuses_server_process_for_tool_calls() {
        let script = r#"
import json, sys
initialized = False
for line in sys.stdin:
    message = json.loads(line)
    method = message.get("method")
    if method == "initialize":
        initialized = True
        result = {"protocolVersion": "2025-03-26", "capabilities": {}}
    elif method == "tools/list":
        result = {"tools": [{"name": "ping", "inputSchema": {"type": "object"}}]}
    elif method == "tools/call":
        result = {"content": [{"type": "text", "text": "same-process" if initialized else "new-process"}]}
    else:
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"#;
        let config = ServerConfig {
            name: "test".to_owned(),
            command: "python3".to_owned(),
            args: vec!["-u".to_owned(), "-c".to_owned(), script.to_owned()],
            env: HashMap::new(),
        };
        let mut session = McpSession::start(&config).await.unwrap();
        let tools = session.request("tools/list", json!({})).await.unwrap();
        assert_eq!(tools["tools"][0]["name"], "ping");
        let result = session
            .request("tools/call", json!({ "name": "ping", "arguments": {} }))
            .await
            .unwrap();
        assert_eq!(result_text_or_json(&result), "same-process");
    }
}
