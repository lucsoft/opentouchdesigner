//! `otd-mcp` — the assistant, as an MCP server.
//!
//! The editor's assistant sent a request to a model and applied the plan that came
//! back. With an MCP client the model is the client already, so what is left to
//! serve is the part that was never the model: what it is told about the operators,
//! the recipes, and the checks a plan goes through before it reaches a project. Those
//! are the same functions the `otd` command line uses, so building, rendering and
//! measuring go through the `otd` binary rather than a copy of it.
//!
//! Protocol: JSON-RPC 2.0, one message per line on stdin/stdout. Nothing is ever
//! written to stdout except responses; diagnostics go to stderr.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

const PROTOCOL: &str = "2025-03-26";

fn main() {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            let _ = send(&mut out, &error(Value::Null, -32700, "parse error"));
            continue;
        };
        if let Some(reply) = handle(&msg) {
            if send(&mut out, &reply).is_err() {
                break;
            }
        }
    }
}

fn send(out: &mut impl Write, value: &Value) -> std::io::Result<()> {
    writeln!(out, "{value}")?;
    out.flush()
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// One incoming message. Notifications (no `id`) get no reply.
fn handle(msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let id = match id {
        Some(id) => id,
        None => return None,
    };
    let result = match method {
        "initialize" => json!({
            "protocolVersion": params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "otd-mcp", "version": env!("CARGO_PKG_VERSION")},
            "instructions": INSTRUCTIONS,
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => call(&params),
        _ => return Some(error(id, -32601, &format!("unknown method `{method}`"))),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

const INSTRUCTIONS: &str = "OpenTouchDesigner patches are built from a plan: call `brief` once \
for the reply schema, every operator and the rules, then `build_patch` with a plan or a recipe name, \
`render` to look at the result and `stats` to time it. Plans are checked against the real operator \
registry; problems come back in the reply and the project is written anyway, so fix and build again \
with extend=true. Use `describe_project` to see what a project contains.";

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {"type": "object", "properties": properties, "required": required},
    })
}

fn tools() -> Value {
    json!([
        tool(
            "brief",
            "What the editor's assistant used to be told: the plan JSON schema, every operator with its \
             parameters, and the rules for building a patch. Read this before writing a plan.",
            json!({}),
            &[],
        ),
        tool(
            "recipes",
            "Tested, ready-made patches (looks, video, 3D, audio). Pass a name to build_patch to build one, \
             or reference them from a plan with {\"use\": [{\"recipe\": \"crt\"}]}.",
            json!({}),
            &[],
        ),
        tool(
            "operator_docs",
            "The operator reference. Without `operator` it lists every operator with a one-line summary; \
             with one (for example \"noiseTOP\") it returns that operator's section with its parameters.",
            json!({"operator": {"type": "string", "description": "Operator type, e.g. audiospectrumCHOP"}}),
            &[],
        ),
        tool(
            "build_patch",
            "Build a patch into a project file with the assistant's own checks: unknown operators and \
             parameters, shaders that do not compile, loops that starve, nodes wired to nothing. The file is \
             written even when problems are reported, so read them and fix them with extend=true.",
            json!({
                "plan": {
                    "description": "A plan object (see brief), or the name of a recipe.",
                    "oneOf": [{"type": "object"}, {"type": "string"}],
                },
                "project": {"type": "string", "description": "Path of the .otd file to write."},
                "extend": {
                    "type": "boolean",
                    "description": "Build on the existing file at `project` instead of starting empty.",
                },
            }),
            &["plan", "project"],
        ),
        tool(
            "describe_project",
            "List the nodes of a project: path, operator type, wired inputs, flags and parameters.",
            json!({"project": {"type": "string", "description": "Path of a .otd file."}}),
            &["project"],
        ),
        tool(
            "render",
            "Cook a project headless and return one node's output as a PNG, so the result can be looked at. \
             Several frames are cooked first so feedback and animation have something to show.",
            json!({
                "project": {"type": "string"},
                "node": {"type": "string", "description": "Node path, e.g. /out1."},
                "frames": {"type": "integer", "description": "Frames to cook; the last is returned. Default 30."},
                "fps": {"type": "number"},
            }),
            &["project", "node"],
        ),
        tool(
            "stats",
            "Cook a project for a number of frames and report the timings, and any shader errors.",
            json!({
                "project": {"type": "string"},
                "frames": {"type": "integer", "description": "Default 120."},
                "node": {"type": "string"},
                "fps": {"type": "number"},
            }),
            &["project"],
        ),
    ])
}

fn text(s: impl Into<String>) -> Value {
    json!({"type": "text", "text": s.into()})
}

fn reply(content: Vec<Value>, is_error: bool) -> Value {
    json!({"content": content, "isError": is_error})
}

fn fail(message: impl Into<String>) -> Value {
    reply(vec![text(message)], true)
}

fn call(params: &Value) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or(json!({}));
    let outcome = match name {
        "brief" => Ok(reply(
            vec![text(otd_ai::patch::system_prompt(&otd_engine::registry()))],
            false,
        )),
        "recipes" => Ok(reply(vec![text(list_recipes())], false)),
        "operator_docs" => operator_docs(&args),
        "build_patch" => build_patch(&args),
        "describe_project" => describe_project(&args),
        "render" => render(&args),
        "stats" => stats(&args),
        other => Err(format!("unknown tool `{other}`")),
    };
    outcome.unwrap_or_else(fail)
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("`{key}` is required"))
}

fn list_recipes() -> String {
    let mut out = String::new();
    for r in otd_ai::recipes::all() {
        let needs = match r.needs {
            otd_ai::recipes::Needs::Video => "needs a TOP named source1",
            otd_ai::recipes::Needs::None => "stands alone",
        };
        out.push_str(&format!(
            "{} [{}, {}]\n  {}\n  {}\n",
            r.name, r.group, needs, r.prompt, r.notes
        ));
    }
    out
}

// ------------------------------------------------------------ the otd binary

/// `otd` next to this executable, else on PATH; `OTD_BIN` wins.
fn otd_binary() -> PathBuf {
    if let Some(p) = std::env::var_os("OTD_BIN") {
        return PathBuf::from(p);
    }
    if let Ok(me) = std::env::current_exe() {
        if let Some(dir) = me.parent() {
            let sibling = dir.join("otd");
            if sibling.exists() {
                return sibling;
            }
        }
    }
    PathBuf::from("otd")
}

struct Ran {
    ok: bool,
    stdout: String,
    stderr: String,
}

fn run_otd(args: &[&str]) -> Result<Ran, String> {
    let bin = otd_binary();
    let output = Command::new(&bin)
        .args(args)
        .output()
        .map_err(|e| format!("could not run {}: {e} (set OTD_BIN)", bin.display()))?;
    Ok(Ran {
        ok: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn scratch(label: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "otd-mcp-{}-{}-{label}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ))
}

fn join_output(ran: &Ran) -> String {
    let mut s = ran.stderr.trim().to_string();
    let out = ran.stdout.trim();
    if !out.is_empty() {
        if !s.is_empty() {
            s.push('\n');
        }
        s.push_str(out);
    }
    s
}

// --------------------------------------------------------------------- tools

fn operator_docs(args: &Value) -> Result<Value, String> {
    let file = scratch("docs.md");
    let ran = run_otd(&["docs", "--out", &file.to_string_lossy()])?;
    if !ran.ok {
        return Err(join_output(&ran));
    }
    let docs = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&file);

    let Some(op) = args.get("operator").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        let index: Vec<&str> = docs.lines().filter(|l| l.starts_with("- [")).collect();
        return Ok(reply(vec![text(index.join("\n"))], false));
    };
    let marker = format!("— \x60{op}\x60");
    let mut section = String::new();
    let mut inside = false;
    for line in docs.lines() {
        if line.starts_with("### ") {
            if inside {
                break;
            }
            inside = line.contains(&marker);
        }
        if inside {
            section.push_str(line);
            section.push('\n');
        }
    }
    if section.is_empty() {
        return Err(format!("no operator called `{op}`; call operator_docs without an argument for the list"));
    }
    Ok(reply(vec![text(section)], false))
}

fn build_patch(args: &Value) -> Result<Value, String> {
    let project = arg_str(args, "project")?;
    let extend = args.get("extend").and_then(Value::as_bool).unwrap_or(false);
    let plan = args.get("plan").ok_or("`plan` is required")?;

    let mut cleanup = None;
    let source = match plan {
        Value::String(name) => name.clone(),
        Value::Object(_) => {
            let file = scratch("plan.json");
            std::fs::write(&file, plan.to_string()).map_err(|e| e.to_string())?;
            let s = file.to_string_lossy().into_owned();
            cleanup = Some(file);
            s
        }
        _ => return Err("`plan` must be a plan object or a recipe name".into()),
    };
    let mut argv = vec!["plan", source.as_str(), "--out", project];
    if extend {
        if !Path::new(project).exists() {
            return Err(format!("extend=true but {project} does not exist"));
        }
        argv.extend(["--on", project]);
    }
    let ran = run_otd(&argv);
    if let Some(file) = cleanup {
        let _ = std::fs::remove_file(file);
    }
    let ran = ran?;
    let mut message = join_output(&ran);
    if message.is_empty() {
        message = "done".into();
    }
    // `otd plan` exits non-zero when checks fired, but writes the project anyway.
    Ok(reply(vec![text(message)], !ran.ok))
}

fn describe_project(args: &Value) -> Result<Value, String> {
    let path = arg_str(args, "project")?;
    let registry = otd_engine::registry();
    let graph = otd_core::Project::open(path, &registry).map_err(|e| format!("{path}: {e}"))?;
    let mut nodes = Vec::new();
    let mut stack = vec![graph.root()];
    while let Some(id) = stack.pop() {
        for child in graph.children(id).iter().rev() {
            stack.push(*child);
        }
        if id == graph.root() {
            continue;
        }
        let n = graph.node(id);
        let inputs: Vec<Value> = n
            .inputs
            .iter()
            .map(|i| i.map_or(Value::Null, |i| json!(graph.path(i))))
            .collect();
        nodes.push(json!({
            "path": graph.path(id),
            "type": n.op_type,
            "inputs": inputs,
            "flags": {"display": n.flags.display, "render": n.flags.render, "bypass": n.flags.bypass},
            "params": n.params,
        }));
    }
    nodes.reverse();
    let body = serde_json::to_string_pretty(&json!({"nodes": nodes})).map_err(|e| e.to_string())?;
    Ok(reply(vec![text(body)], false))
}

fn render(args: &Value) -> Result<Value, String> {
    let project = arg_str(args, "project")?;
    let node = arg_str(args, "node")?;
    let frames = args.get("frames").and_then(Value::as_u64).unwrap_or(30).max(1);
    let dir = scratch("frames");
    let (frames_s, dir_s) = (frames.to_string(), dir.to_string_lossy().into_owned());
    let mut argv = vec!["render", project, "--node", node, "--frames", &frames_s, "--out", &dir_s];
    let fps = args.get("fps").and_then(Value::as_f64).map(|f| f.to_string());
    if let Some(fps) = &fps {
        argv.extend(["--fps", fps]);
    }
    let ran = run_otd(&argv)?;
    if !ran.ok {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(join_output(&ran));
    }
    let last = dir.join(format!("{:05}.png", frames - 1));
    let png = std::fs::read(&last).map_err(|e| format!("{}: {e}", last.display()));
    let _ = std::fs::remove_dir_all(&dir);
    let png = png?;
    Ok(reply(
        vec![
            json!({"type": "image", "data": base64(&png), "mimeType": "image/png"}),
            text(format!("frame {} of {frames}\n{}", frames - 1, join_output(&ran))),
        ],
        false,
    ))
}

fn stats(args: &Value) -> Result<Value, String> {
    let project = arg_str(args, "project")?;
    let frames = args.get("frames").and_then(Value::as_u64).unwrap_or(120).to_string();
    let mut argv = vec!["stats", project, "--frames", &frames];
    let node = args.get("node").and_then(Value::as_str);
    if let Some(node) = node {
        argv.extend(["--node", node]);
    }
    let fps = args.get("fps").and_then(Value::as_f64).map(|f| f.to_string());
    if let Some(fps) = &fps {
        argv.extend(["--fps", fps]);
    }
    let ran = run_otd(&argv)?;
    Ok(reply(vec![text(join_output(&ran))], !ran.ok))
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn notifications_get_no_reply() {
        let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        assert!(handle(&note).is_none());
    }

    #[test]
    fn every_tool_has_a_schema_and_is_dispatched() {
        let list = tools();
        let names: Vec<&str> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["brief", "recipes", "operator_docs", "build_patch", "describe_project", "render", "stats"]
        );
        for name in names {
            let r = call(&json!({"name": name, "arguments": {}}));
            let msg = r["content"][0]["text"].as_str().unwrap_or("");
            assert!(!msg.contains("unknown tool"), "{name} is listed but not dispatched");
        }
    }
}
