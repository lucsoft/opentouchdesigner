//! The editor, driven from outside.
//!
//! A unix socket speaking one JSON object per line. Another program — `otd-mcp` — sends a
//! command and gets one reply, so an agent can read what the running editor is doing and edit
//! the network on screen as a single undoable step, the way the assistant bar used to.
//!
//! Everything here runs on the UI thread, once per frame, after the cook: the socket threads
//! only carry messages. That keeps the graph single-threaded and means a reply describes the
//! frame it was asked in.
//!
//! The socket is private to the user (0600, inside a 0700 directory) and local; there is no
//! network listener.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use otd_core::NodeId;
use serde_json::{Value, json};

use crate::app::OtdApp;

/// Where the editor listens: `OTD_SOCKET`, else `$XDG_RUNTIME_DIR/otd/editor.sock`.
pub fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("OTD_SOCKET") {
        return PathBuf::from(p);
    }
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) => PathBuf::from(dir).join("otd").join("editor.sock"),
        None => {
            let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
            std::env::temp_dir().join(format!("otd-editor-{user}.sock"))
        }
    }
}

struct Job {
    request: Value,
    reply: Sender<Value>,
}

pub struct Remote {
    rx: Receiver<Job>,
    path: PathBuf,
}

impl Remote {
    /// Start listening. A second editor takes the socket over from the first.
    pub fn start(ctx: egui::Context) -> Option<Remote> {
        let path = socket_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
            // Only tighten a directory we made for this: not /tmp, not the runtime dir itself.
            if dir.file_name().is_some_and(|n| n == "otd") {
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            }
        }
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                log::warn!("remote control off: cannot bind {}: {e}", path.display());
                return None;
            }
        };
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        log::info!("remote control on {}", path.display());

        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (tx, ctx) = (tx.clone(), ctx.clone());
                std::thread::spawn(move || serve(stream, tx, ctx));
            }
        });
        Some(Remote { rx, path })
    }

    fn drain(&self) -> Vec<Job> {
        self.rx.try_iter().collect()
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn serve(stream: UnixStream, tx: Sender<Job>, ctx: egui::Context) {
    let Ok(read) = stream.try_clone() else { return };
    let mut write = stream;
    for line in BufReader::new(read).lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Err(e) => fail(format!("not JSON: {e}")),
            Ok(request) => {
                let (reply, wait) = mpsc::channel();
                if tx.send(Job { request, reply }).is_err() {
                    break;
                }
                ctx.request_repaint();
                wait.recv_timeout(Duration::from_secs(20))
                    .unwrap_or_else(|_| fail("the editor did not answer within 20 s"))
            }
        };
        if writeln!(write, "{reply}").is_err() {
            break;
        }
    }
}

fn fail(message: impl Into<String>) -> Value {
    json!({"ok": false, "error": message.into()})
}

impl OtdApp {
    pub fn poll_remote(&mut self) {
        let jobs = match &self.remote {
            Some(remote) => remote.drain(),
            None => return,
        };
        for job in jobs {
            let reply = match self.run_remote(&job.request) {
                Ok(mut v) => {
                    v["ok"] = json!(true);
                    v
                }
                Err(e) => fail(e),
            };
            let _ = job.reply.send(reply);
        }
    }

    fn node_by_path(&self, path: &str) -> Result<NodeId, String> {
        self.graph
            .find_from(self.graph.root(), path)
            .or_else(|| self.graph.find_from(self.current, path))
            .ok_or_else(|| format!("no node at `{path}`"))
    }

    fn arg_node(&self, req: &Value, key: &str) -> Result<NodeId, String> {
        let path = req
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("`{key}` is required"))?;
        self.node_by_path(path)
    }

    fn all_nodes(&self) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![self.graph.root()];
        while let Some(id) = stack.pop() {
            for child in self.graph.children(id).iter().rev() {
                stack.push(*child);
            }
            if id != self.graph.root() {
                out.push(id);
            }
        }
        out
    }

    fn run_remote(&mut self, req: &Value) -> Result<Value, String> {
        let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or("");
        match cmd {
            "state" => Ok(self.remote_state()),
            "describe" => Ok(self.remote_describe()),
            "stats" => Ok(self.remote_stats()),
            "channels" => self.remote_channels(req),
            "snapshot" => self.remote_snapshot(req),
            "apply" => self.remote_apply(req),
            "move" => self.remote_move(req),
            "view" => {
                let id = self.arg_node(req, "node")?;
                self.viewer = Some(id);
                Ok(json!({"viewer": self.graph.path(id)}))
            }
            "select" => {
                let paths: Vec<&str> = req
                    .get("nodes")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let mut ids = Vec::new();
                for p in paths {
                    ids.push(self.node_by_path(p)?);
                }
                self.clear_selection();
                if let Some((first, rest)) = ids.split_first() {
                    self.select_only(*first);
                    for id in rest {
                        self.select_toggle(*id);
                    }
                }
                Ok(json!({"selected": ids.len()}))
            }
            "play" => {
                self.playing = req.get("playing").and_then(Value::as_bool).unwrap_or(true);
                Ok(json!({"playing": self.playing}))
            }
            "undo" => {
                self.undo();
                Ok(json!({"status": self.status}))
            }
            "save" => {
                let path = req.get("path").and_then(Value::as_str).map(PathBuf::from);
                let saved = self.remote_save(path)?;
                Ok(json!({"project": saved, "status": self.status}))
            }
            other => Err(format!("unknown command `{other}`")),
        }
    }

    /// Write the project to `path`, or to its own path. Never asks: a file dialog would hang the
    /// editor on a question nobody at the keyboard knows is being asked.
    fn remote_save(&mut self, path: Option<PathBuf>) -> Result<String, String> {
        let target = path
            .or_else(|| self.project_path.clone())
            .ok_or("the project is untitled: pass a `path` to save it somewhere")?;
        self.save(Some(target.clone()));
        if self.status.starts_with("Save failed") {
            return Err(self.status.clone());
        }
        Ok(target.display().to_string())
    }

    /// Pairs of nodes in the component on screen whose boxes overlap, as `a overlaps b`.
    fn overlaps(&self) -> Vec<String> {
        use crate::canvas::{NODE_H, NODE_W};
        let ids: Vec<NodeId> = self.graph.children(self.current).to_vec();
        let mut out = Vec::new();
        for (i, a) in ids.iter().enumerate() {
            for b in &ids[i + 1..] {
                let (pa, pb) = (self.graph.node(*a).pos, self.graph.node(*b).pos);
                if (pa[0] - pb[0]).abs() < NODE_W && (pa[1] - pb[1]).abs() < NODE_H {
                    out.push(format!("{} overlaps {}", self.graph.path(*a), self.graph.path(*b)));
                }
            }
        }
        out
    }

    /// Move nodes: `{"nodes": {"/noise1": [x, y]}}`, canvas space, one undo step.
    fn remote_move(&mut self, req: &Value) -> Result<Value, String> {
        let nodes = req
            .get("nodes")
            .and_then(Value::as_object)
            .ok_or("`nodes` must map a path to [x, y]")?;
        let mut moves = Vec::new();
        for (path, to) in nodes {
            let id = self.node_by_path(path)?;
            let xy = to
                .as_array()
                .filter(|a| a.len() == 2)
                .and_then(|a| Some([a[0].as_f64()? as f32, a[1].as_f64()? as f32]))
                .ok_or_else(|| format!("{path}: position must be [x, y]"))?;
            moves.push((id, xy));
        }
        self.edit("remote move");
        for (id, xy) in &moves {
            self.graph.node_mut(*id).pos = *xy;
        }
        Ok(json!({"moved": moves.len(), "overlaps": self.overlaps(),
                  "node_size": [crate::canvas::NODE_W, crate::canvas::NODE_H]}))
    }

    fn remote_state(&self) -> Value {
        let paths = |ids: &mut dyn Iterator<Item = NodeId>| -> Vec<String> {
            ids.map(|id| self.graph.path(id)).collect()
        };
        json!({
            "project": self.project_path.as_ref().map(|p| p.display().to_string()),
            "current": self.graph.path(self.current),
            "viewer": self.viewer.filter(|id| self.graph.contains(*id)).map(|id| self.graph.path(id)),
            "selected": paths(&mut self.selection.iter().copied().filter(|id| self.graph.contains(*id))),
            "playing": self.playing,
            "time": self.time.time,
            "project_fps": self.time.fps,
            "measured_fps": self.smoothed_fps,
            "cook_ms": self.smoothed_cook_ms,
            "nodes": self.all_nodes().len(),
            "status": self.status,
            "cook_error": self.cook_error,
        })
    }

    fn remote_describe(&self) -> Value {
        let nodes: Vec<Value> = self
            .all_nodes()
            .into_iter()
            .map(|id| {
                let n = self.graph.node(id);
                let inputs: Vec<Value> = n
                    .inputs
                    .iter()
                    .map(|i| i.map_or(Value::Null, |i| json!(self.graph.path(i))))
                    .collect();
                json!({
                    "path": self.graph.path(id),
                    "type": n.op_type,
                    "pos": n.pos,
                    "inputs": inputs,
                    "flags": {"display": n.flags.display, "render": n.flags.render, "bypass": n.flags.bypass},
                    "params": n.params,
                    "status": self.engines.node_status(&self.graph, id),
                    "cook_ms": self.cook.avg_cook_ms(id),
                })
            })
            .collect();
        json!({"nodes": nodes})
    }

    fn remote_stats(&self) -> Value {
        let mut costs: Vec<(f64, String)> = self
            .all_nodes()
            .into_iter()
            .map(|id| (self.cook.avg_cook_ms(id), self.graph.path(id)))
            .collect();
        costs.sort_by(|a, b| b.0.total_cmp(&a.0));
        let errors: Vec<Value> = self
            .all_nodes()
            .into_iter()
            .filter_map(|id| {
                self.engines
                    .node_status(&self.graph, id)
                    .map(|s| json!({"node": self.graph.path(id), "message": s}))
            })
            .collect();
        json!({
            "measured_fps": self.smoothed_fps,
            "cook_ms": self.smoothed_cook_ms,
            "slowest": costs.iter().take(10).map(|(ms, p)| json!({"node": p, "ms": ms})).collect::<Vec<_>>(),
            "messages": errors,
        })
    }

    fn remote_channels(&self, req: &Value) -> Result<Value, String> {
        let id = self.arg_node(req, "node")?;
        let tail = req.get("samples").and_then(Value::as_u64).unwrap_or(0).min(512) as usize;
        let data = self
            .engines
            .chop_data(id)
            .ok_or_else(|| format!("{} has no channel data (not a CHOP, or not cooked yet)", self.graph.path(id)))?;
        let channels: Vec<Value> = data
            .channels
            .iter()
            .map(|c| {
                let min = c.samples.iter().copied().fold(f32::INFINITY, f32::min);
                let max = c.samples.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                let mut v = json!({
                    "name": c.name,
                    "samples": c.samples.len(),
                    "last": c.samples.last(),
                    "min": if min.is_finite() { json!(min) } else { Value::Null },
                    "max": if max.is_finite() { json!(max) } else { Value::Null },
                });
                if tail > 0 {
                    let from = c.samples.len().saturating_sub(tail);
                    v["recent"] = json!(&c.samples[from..]);
                }
                v
            })
            .collect();
        Ok(json!({"node": self.graph.path(id), "sample_rate": data.sample_rate, "channels": channels}))
    }

    /// Write a TOP's current output to a PNG and say where. The file is the caller's to read and delete.
    fn remote_snapshot(&self, req: &Value) -> Result<Value, String> {
        let id = match req.get("node").and_then(Value::as_str) {
            Some(p) => self.node_by_path(p)?,
            None => self
                .viewer
                .filter(|id| self.graph.contains(*id))
                .ok_or("no `node` given and nothing is in the viewer")?,
        };
        let tex = self
            .engines
            .top
            .output(&self.graph, id)
            .ok_or_else(|| format!("{} has no texture (not a TOP, or not cooked yet)", self.graph.path(id)))?;
        let (w, h, pixels) = otd_gpu::read_pixels_rgba8(self.engines.top.context(), tex)?;
        let mut img = image::RgbaImage::from_raw(w, h, pixels).ok_or("unexpected pixel buffer size")?;
        let max_width = req.get("max_width").and_then(Value::as_u64).unwrap_or(960).clamp(16, 4096) as u32;
        if w > max_width {
            let nh = ((h as u64 * max_width as u64) / w as u64).max(1) as u32;
            img = image::imageops::resize(&img, max_width, nh, image::imageops::FilterType::Triangle);
        }
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let file = std::env::temp_dir().join(format!(
            "otd-snapshot-{}-{}.png",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        img.save(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        Ok(json!({
            "node": self.graph.path(id),
            "file": file.display().to_string(),
            "width": img.width(),
            "height": img.height(),
            "source_width": w,
            "source_height": h,
        }))
    }

    /// The assistant's own path: parse, check, apply as one undo step to the network on screen.
    fn remote_apply(&mut self, req: &Value) -> Result<Value, String> {
        use otd_ai::{patch, recipes};
        let plan_json = req.get("plan").ok_or("`plan` is required")?;
        let mut plan = otd_ai::plan_from_reply(&plan_json.to_string(), &self.registry)?;

        let current = self.current;
        let wants_source = plan.connections.iter().any(|w| w.from == recipes::SOURCE);
        if wants_source && self.graph.find_from(current, recipes::SOURCE).is_none() {
            recipes::stand_in_source(&mut plan);
        }
        let mut problems: Vec<String> = patch::dangling(&plan)
            .into_iter()
            .map(|n| format!("wired to nothing: {n}"))
            .collect();

        self.edit("remote");
        let (applied, viewer) = patch::apply(&mut self.graph, current, &self.registry, &plan)?;
        if let Some(viewer) = viewer {
            self.viewer = Some(viewer);
        }
        // A plan may remove nodes, and ids held outside the graph go stale with them.
        self.selection.retain(|id| self.graph.contains(*id));
        self.selected = applied
            .created
            .first()
            .and_then(|name| self.graph.find_from(current, name))
            .or_else(|| self.selected.filter(|id| self.graph.contains(*id)));
        if let Some(id) = self.selected {
            self.select_only(id);
        }
        if !self.viewer.is_some_and(|id| self.graph.contains(id)) {
            self.viewer = None;
        }

        problems.extend(applied.warnings.iter().cloned());
        let overlaps = self.overlaps();
        if !overlaps.is_empty() {
            problems.push(format!(
                "nodes overlap ({}x{} each): {}. Reposition with editor_move.",
                crate::canvas::NODE_W,
                crate::canvas::NODE_H,
                overlaps.join("; ")
            ));
        }
        problems.extend(
            patch::unresolved_refs(&self.graph, current, &applied.created)
                .into_iter()
                .map(|r| format!("points at nothing: {r}")),
        );
        self.status = format!(
            "remote: {} node(s), {} wire(s), {} retuned, {} removed",
            applied.created.len(),
            applied.wired,
            applied.changed.len(),
            applied.removed.len()
        );
        // Saved by default, so what is on screen is what is on disk. `"save": false` opts out.
        let autosave = req.get("save").and_then(Value::as_bool).unwrap_or(true);
        let saved = if !autosave {
            json!("skipped (save=false)")
        } else {
            match self.remote_save(None) {
                Ok(path) => json!(path),
                Err(e) => json!(format!("not saved: {e}")),
            }
        };
        Ok(json!({
            "saved": saved,
            "created": applied.created,
            "changed": applied.changed,
            "removed": applied.removed,
            "wired": applied.wired,
            "problems": problems,
            "viewer": self.viewer.map(|id| self.graph.path(id)),
            "notes": plan.notes,
        }))
    }
}
