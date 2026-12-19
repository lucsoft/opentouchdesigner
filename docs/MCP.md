# otd-mcp

The assistant's knowledge and checks, as an [MCP](https://modelcontextprotocol.io) server. Instead of a model behind
the `Cmd/Ctrl+K` bar, an agent you already use (Claude Code, Codex, any MCP client) writes the plan; this serves it what
the bar used to be told and runs the same checks before anything is written.

```
otd-mcp        stdio, JSON-RPC 2.0, one message per line
```

It is built with the `mcp` feature of `otd-cli` (on by default) and needs the `otd` binary next to it or on `PATH`
(or set `OTD_BIN`). The editor's own assistant is the `assistant` feature of `otd-app`, also on by default:

```
cargo run -p otd-app --no-default-features     # the editor without the assistant bar
cargo build -p otd-cli --no-default-features   # no otd-mcp
```

## Tools

| Tool | What it does |
|---|---|
| `brief` | The plan schema, every operator with its parameters, and the rules. Read it before writing a plan. |
| `recipes` | The tested ready-made patches, with what each needs. |
| `operator_docs` | The operator list, or one operator's section (`operator: "noiseTOP"`). |
| `build_patch` | Build a plan object, or a recipe by name, into a `.otd` file with the assistant's checks (unknown operators and parameters, shaders that do not compile, starving loops, nodes wired to nothing). `extend: true` builds onto the existing file. The file is written even when problems are reported. |
| `describe_project` | The nodes of a project: path, type, inputs, flags, parameters. |
| `render` | Cook headless and return a node's output as a PNG, so the agent can look at it. |
| `stats` | Cook for N frames and report timings and shader errors. |

## Use it

Claude Code:

```
claude mcp add otd -- otd-mcp
# or straight from Nix, without installing anything:
claude mcp add otd -- nix shell github:Ar9av/opentouchdesigner#otd --command otd-mcp
```

Any client that takes a command:

```json
{"mcpServers": {"otd": {"command": "otd-mcp"}}}
```

The server only reads and writes the project files it is given and runs `otd`; it does not drive a running editor.
Open the `.otd` it wrote in the editor (File → Open) to see and turn the result.
