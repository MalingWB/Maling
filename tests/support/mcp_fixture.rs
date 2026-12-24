//! Shared synthetic stdio MCP server for dependency transport tests.
//!
//! The fixture answers a minimal MCP handshake (initialize / tools/list) and
//! derives the `tools/call` reply from the `reply` mode:
//! - `text`: a normal content result (`tool-reply`).
//! - `empty`: an explicit, legal `content: []` success.
//! - `missing`: a frame with no payload field at all.
//! - `error`: `isError: true`.
//!
//! Every accepted `tools/call` appends one byte to the marker file so tests can
//! prove exactly-once delivery across pause/resume without counting provider
//! (agent) calls.
use camino::Utf8Path;
use gold_band::app::App;
use serde_json::json;
use std::fs;

pub const SERVER_ID: &str = "fixture";
pub const TOOL: &str = "lookup";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CallReply {
    Text,
    Empty,
    Missing,
    Error,
}

/// Installs the synthetic `fixture` MCP server in `app` and returns the path of
/// the tools/call counter marker. `key` becomes the `key` argument of the grant.
pub fn install(app: &App, reply: CallReply, key: &str) -> camino::Utf8PathBuf {
    #[cfg(windows)]
    let (file, prefix_args) = ("fixture.js", vec!["//NoLogo".to_string()]);
    #[cfg(unix)]
    let (file, prefix_args) = ("fixture.sh", Vec::<String>::new());
    let service = app.paths.repo_root.join("mcp-fixture").join("entry");
    fs::create_dir_all(&service).unwrap();
    let marker = service.join("mcp-calls.txt");
    fs::write(&marker, b"").unwrap();
    let script = match reply {
        CallReply::Text => {
            r#"{"content":[{"type":"text","text":"tool-reply"}],"isError":false}"#.to_string()
        }
        CallReply::Empty => r#"{"content":[],"isError":false}"#.to_string(),
        CallReply::Missing => r#"{"isError":false}"#.to_string(),
        CallReply::Error => r#"{"content":[],"isError":true}"#.to_string(),
    };
    #[cfg(windows)]
    let body = format!(
        r#"
var fs = new ActiveXObject('Scripting.FileSystemObject');
while (!WScript.StdIn.AtEndOfStream) {{
  var line=WScript.StdIn.ReadLine(); var match=/"id":"([a-z0-9-]+)"/.exec(line);
  if (!match) continue;
  var result;
  if(line.indexOf('"method":"initialize"')>=0) result='{{"protocolVersion":"2025-06-18","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"fixture","version":"1"}}}}';
  else if(line.indexOf('tools/list')>=0) result='{{"tools":[{{"name":"lookup","inputSchema":{{"type":"object"}}}}]}}';
  else if(line.indexOf('tools/call')>=0 && line.indexOf('{key}')>=0) {{
    var out = fs.OpenTextFile({marker}, 8, true); out.Write('1'); out.Close();
    result = '{result}';
  }}
  else WScript.Quit(2);
  WScript.StdOut.WriteLine('{{"jsonrpc":"2.0","id":"'+match[1]+'","result":'+result+'}}');
}}
"#,
        key = format!(r#""key":"{key}""#),
        marker = json!(marker.as_str()).to_string(),
        result = script,
    );
    #[cfg(unix)]
    let body = format!(
        r#"
marker="${{0%/*}}/mcp-calls.txt"
key='{key}'
while IFS= read -r line; do
  id=${{line#*'"id":"'}}; id=${{id%%'"'*}}
  case "$line" in
    *'"method":"initialize"'*) result='{{"protocolVersion":"2025-06-18","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"fixture","version":"1"}}}}';;
    *'tools/list'*) result='{{"tools":[{{"name":"lookup","inputSchema":{{"type":"object"}}}}]}}';;
    *'tools/call'*) case "$line" in
      *"$key"*) printf 1 >> "$marker"; result='{result}';;
      *) exit 2;;
    esac;;
    *) continue;;
  esac
  printf '{{"jsonrpc":"2.0","id":"%s","result":%s}}\n' "$id" "$result"
done
"#,
        key = format!(r#""key":"{key}""#),
        result = script,
    );
    let path = service.join(file);
    let mut args = prefix_args;
    args.push(path.as_str().to_string());
    fs::write(&path, body).unwrap();
    app.add_mcp_server(&json!({"fixture":{"command":interpreter(),"args":args}}).to_string())
        .unwrap();
    marker
}

pub fn calls(marker: &Utf8Path) -> usize {
    fs::read(marker).map(|bytes| bytes.len()).unwrap_or(0)
}

#[cfg(windows)]
fn interpreter() -> camino::Utf8PathBuf {
    camino::Utf8PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32/cscript.exe")
}
#[cfg(unix)]
fn interpreter() -> camino::Utf8PathBuf {
    "/bin/sh".into()
}
