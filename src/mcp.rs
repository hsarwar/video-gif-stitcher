//! An MCP server over standard input and output, so an AI assistant can look
//! through a video and cut it. Serves both the stateless 2026-07-28 protocol
//! and older clients that begin with `initialize`.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine;
use serde_json::{Value, json};

use crate::commands::{self, Args, Command};

const MODERN: &str = "2026-07-28";
const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";

/// Pictures are large, so one reply holds a limited number.
const MAX_FRAMES: usize = 20;
const FRAME_WIDTH: &str = "640";

const INSTRUCTIONS: &str = "Works on video files on this computer. To find a moment, call \
    view_frames with count over the whole video, then again with range around the best match. \
    Then pass exact times to make_gif or make_video. For evenly spaced clips use auto; no \
    need to look or calculate times. To redo a result without some clips, repeat the call with \
    skip_clips and overwrite.";

struct Tool {
    name: &'static str,
    command: &'static Command,
    description: &'static str,
    /// Options that only make sense on the command line.
    hidden: &'static [&'static str],
}

const TOOLS: [Tool; 4] = [
    Tool {
        name: "video_info",
        command: &commands::INFO,
        description: "Get a video's length, size, frame rate, codec and whether it has sound.",
        hidden: &[],
    },
    Tool {
        name: "view_frames",
        command: &commands::FRAME,
        description: "Look at a video. Returns up to 20 pictures, each labelled with its exact \
            time. Use count for an overview, at for exact moments. Pictures are 640 pixels wide \
            unless width is given.",
        hidden: &["output", "overwrite"],
    },
    Tool {
        name: "make_gif",
        command: &commands::GIF,
        description: "Make a GIF from one or more parts of a video, played one after another or \
            side by side as a contact sheet. Needs clip or auto. Returns the saved file's path.",
        hidden: &[],
    },
    Tool {
        name: "make_video",
        command: &commands::VIDEO,
        description: "Join parts of a video into a new video file at original size and frame \
            rate, with sound. Needs clip or auto. Returns the saved file's path.",
        hidden: &[],
    },
];

impl Tool {
    fn describe(&self) -> Value {
        let mut properties = serde_json::Map::new();
        properties.insert(
            "video".into(),
            json!({"type": "string", "description": "Full path of the video file"}),
        );
        for option in self.options() {
            let mut schema = if option.value.is_empty() {
                json!({"type": "boolean"})
            } else if option.repeats {
                json!({"type": "array", "items": {"type": "string"}})
            } else {
                json!({"type": "string"})
            };
            schema["description"] = if option.value.is_empty() {
                json!(option.help)
            } else {
                json!(format!("{}. Format: {}", option.help, option.value))
            };
            properties.insert(option.name.replace('-', "_"), schema);
        }
        let read_only = matches!(self.command.name, "info" | "frame");
        json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": ["video"],
                "additionalProperties": false,
            },
            "annotations": {"readOnlyHint": read_only, "openWorldHint": false},
        })
    }

    fn options(&self) -> impl Iterator<Item = &'static commands::Opt> {
        let hidden = self.hidden;
        self.command
            .options
            .iter()
            .filter(move |o| !hidden.contains(&o.name))
    }

    fn parse(&self, input: &Value) -> Result<Args, String> {
        let mut video = None;
        let mut options = Vec::new();
        for (key, value) in input.as_object().into_iter().flatten() {
            if key == "video" {
                video = value.as_str().map(PathBuf::from);
                continue;
            }
            let name = key.replace('_', "-");
            if !self.options().any(|o| o.name == name) {
                return Err(format!("Unknown argument '{key}'"));
            }
            let values = match value {
                Value::Array(items) => items.as_slice(),
                other => std::slice::from_ref(other),
            };
            for value in values {
                let text = match value {
                    Value::Null | Value::Bool(false) => continue,
                    Value::String(text) => text.clone(),
                    Value::Bool(true) | Value::Number(_) => value.to_string(),
                    _ => return Err(format!("Invalid value for '{key}'")),
                };
                options.push((name.clone(), text));
            }
        }
        let video = video.ok_or("Give the path of a video")?;
        if self.command.name == "frame" && !options.iter().any(|(n, _)| n == "width") {
            options.push(("width".into(), FRAME_WIDTH.into()));
        }
        Args::new(self.command, video, options)
    }

    fn call(
        &self,
        input: &Value,
        cancel: &AtomicBool,
        progress: &dyn Fn(f32, String),
    ) -> Result<Vec<Value>, String> {
        let args = self.parse(input)?;
        let text = |text: String| json!({"type": "text", "text": text});
        let done = match self.command.name {
            "info" => commands::info(&args)?,
            "gif" => commands::gif(&args, cancel, progress)?,
            "video" => commands::video(&args, cancel)?,
            _ => {
                let mut content = Vec::new();
                commands::frames(&args, MAX_FRAMES, cancel, |frame| {
                    content.push(text(commands::timecode(frame.pts_sec)));
                    let jpeg = commands::encode(frame, image::ImageFormat::Jpeg)?;
                    let data = base64::engine::general_purpose::STANDARD.encode(jpeg);
                    content.push(json!({"type": "image", "data": data, "mimeType": "image/jpeg"}));
                    Ok(())
                })?;
                return Ok(content);
            }
        };
        Ok(vec![text(done)])
    }
}

pub fn run() -> Result<(), String> {
    crate::media::init_ffmpeg()?;
    serve(std::io::stdin().lock(), std::io::stdout())
}

type Running = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;

/// Answers one JSON message per line until the input closes.
fn serve(input: impl BufRead, output: impl Write + Send + 'static) -> Result<(), String> {
    let output = Arc::new(Mutex::new(output));
    let send = move |message: Value| {
        let mut output = output.lock().unwrap();
        // A client that went away also closes our input, which ends the loop.
        let _ = writeln!(output, "{message}").and_then(|()| output.flush());
    };
    let running = Running::default();
    let mut workers = Vec::new();
    for line in input.lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            send(failure(&Value::Null, -32700, "Parse error"));
            continue;
        };
        let params = &message["params"];
        let Some(method) = message["method"].as_str() else {
            send(failure(&message["id"], -32600, "Invalid request"));
            continue;
        };
        let Some(id) = message.get("id") else {
            if method == "notifications/cancelled"
                && let Some(flag) = running
                    .lock()
                    .unwrap()
                    .get(&params["requestId"].to_string())
            {
                flag.store(true, Ordering::SeqCst);
            }
            continue;
        };
        let version = &params["_meta"][VERSION_KEY];
        if !version.is_null() && version != MODERN {
            let mut reply = failure(id, -32022, "Unsupported protocol version");
            reply["error"]["data"] = json!({"supported": [MODERN], "requested": version});
            send(reply);
            continue;
        }
        if method != "tools/call" {
            send(match answer(method, params) {
                Some(result) => success(id, result),
                None => failure(id, -32601, &format!("Unknown method: {method}")),
            });
            continue;
        }
        let Some(tool) = TOOLS.iter().find(|t| params["name"] == t.name) else {
            send(failure(
                id,
                -32602,
                &format!("Unknown tool: {}", params["name"]),
            ));
            continue;
        };

        // Work in the background, so cancelling and other requests get through.
        let cancel = Arc::new(AtomicBool::new(false));
        let key = id.to_string();
        running
            .lock()
            .unwrap()
            .insert(key.clone(), Arc::clone(&cancel));
        let (id, params) = (id.clone(), params.clone());
        let (send, running) = (send.clone(), Arc::clone(&running));
        workers.retain(|w: &std::thread::JoinHandle<()>| !w.is_finished());
        workers.push(std::thread::spawn(move || {
            let result = call_tool(tool, &params, &cancel, &send);
            running.lock().unwrap().remove(&key);
            // A cancelled request gets no reply.
            if !cancel.load(Ordering::SeqCst) {
                send(success(&id, result));
            }
        }));
    }
    for flag in running.lock().unwrap().values() {
        flag.store(true, Ordering::SeqCst);
    }
    for worker in workers {
        let _ = worker.join(); // Let each one clean up its temporary files.
    }
    Ok(())
}

fn call_tool(tool: &Tool, params: &Value, cancel: &AtomicBool, send: &dyn Fn(Value)) -> Value {
    let token = &params["_meta"]["progressToken"];
    let last = std::cell::Cell::new(-1);
    let progress = |fraction: f32, status: String| {
        // Progress may only go up, although a retry for size starts over.
        let percent = (fraction * 100.0) as i32;
        if token.is_null() || percent <= last.get() || cancel.load(Ordering::SeqCst) {
            return;
        }
        last.set(percent);
        send(json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": {
                "progressToken": token, "progress": percent, "total": 100, "message": status,
            },
        }));
    };
    let work = AssertUnwindSafe(|| tool.call(&params["arguments"], cancel, &progress));
    match catch_unwind(work).unwrap_or_else(|_| Err("Internal error".into())) {
        Ok(content) => json!({"content": content}),
        // The assistant sees this and can correct its arguments.
        Err(e) => json!({"content": [{"type": "text", "text": e}], "isError": true}),
    }
}

fn answer(method: &str, params: &Value) -> Option<Value> {
    let server = json!({
        "name": "video-gif-stitcher",
        "title": "GIF Stitcher",
        "version": env!("CARGO_PKG_VERSION"),
    });
    Some(match method {
        "ping" => json!({}),
        "initialize" => {
            let asked = params["protocolVersion"].as_str();
            let version = LEGACY
                .into_iter()
                .find(|v| Some(*v) == asked)
                .unwrap_or(LEGACY[0]);
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": server,
                "instructions": INSTRUCTIONS,
            })
        }
        "server/discover" => json!({
            "supportedVersions": [MODERN],
            "capabilities": {"tools": {}},
            "instructions": INSTRUCTIONS,
            "ttlMs": 3_600_000,
            "cacheScope": "public",
            "_meta": {"io.modelcontextprotocol/serverInfo": server},
        }),
        "tools/list" => json!({
            "tools": TOOLS.iter().map(Tool::describe).collect::<Vec<_>>(),
            "ttlMs": 3_600_000,
            "cacheScope": "public",
        }),
        _ => return None,
    })
}

fn success(id: &Value, mut result: Value) -> Value {
    result["resultType"] = json!("complete");
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn failure(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Lines, PipeReader, PipeWriter};

    struct Client {
        to: Option<PipeWriter>,
        from: Lines<BufReader<PipeReader>>,
        server: Option<std::thread::JoinHandle<Result<(), String>>>,
    }

    impl Client {
        fn start() -> Self {
            let (server_in, to) = std::io::pipe().unwrap();
            let (from, server_out) = std::io::pipe().unwrap();
            let server = std::thread::spawn(|| serve(BufReader::new(server_in), server_out));
            Self {
                to: Some(to),
                from: BufReader::new(from).lines(),
                server: Some(server),
            }
        }

        fn send(&mut self, message: Value) {
            writeln!(self.to.as_mut().unwrap(), "{message}").unwrap();
        }

        fn read(&mut self) -> Value {
            serde_json::from_str(&self.from.next().unwrap().unwrap()).unwrap()
        }

        fn ask(&mut self, method: &str, params: Value) -> Value {
            self.send(json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
            self.read()
        }

        fn close(mut self) {
            drop(self.to.take());
            self.server.take().unwrap().join().unwrap().unwrap();
        }
    }

    #[test]
    fn old_and_new_clients_can_connect() {
        let mut c = Client::start();
        let hello = c.ask("initialize", json!({"protocolVersion": "2025-06-18"}));
        assert_eq!(hello["result"]["protocolVersion"], "2025-06-18");
        c.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

        let found = c.ask("server/discover", json!({"_meta": {VERSION_KEY: MODERN}}));
        assert_eq!(found["result"]["supportedVersions"], json!([MODERN]));
        assert_eq!(found["result"]["resultType"], "complete");
        let wrong = c.ask("tools/list", json!({"_meta": {VERSION_KEY: "1900-01-01"}}));
        assert_eq!(wrong["error"]["code"], -32022);

        let list = c.ask("tools/list", json!({}));
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 4);
        let gif = &tools[2]["inputSchema"]["properties"];
        assert_eq!(gif["clip"]["type"], "array");
        assert_eq!(gif["overwrite"]["type"], "boolean");
        assert!(gif.get("max_size").is_some());
        assert!(
            tools[1]["inputSchema"]["properties"]
                .get("output")
                .is_none()
        );

        assert_eq!(c.ask("nope", json!({}))["error"]["code"], -32601);
        let unknown = c.ask("tools/call", json!({"name": "nope"}));
        assert_eq!(unknown["error"]["code"], -32602);
        let missing = json!({"name": "video_info", "arguments": {"video": "missing.mp4"}});
        let missing = c.ask("tools/call", missing);
        assert_eq!(missing["result"]["isError"], true);
        writeln!(c.to.as_mut().unwrap(), "not json").unwrap();
        assert_eq!(c.read()["error"]["code"], -32700);
        c.close();
    }

    #[test]
    #[ignore = "Set VGS_TEST_VIDEO to a 12s, 30 fps test pattern"]
    fn tools_return_pictures_progress_and_files() {
        crate::media::init_ffmpeg().unwrap();
        let video = std::env::var("VGS_TEST_VIDEO").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let gif = dir.path().join("a.gif");
        let mut c = Client::start();

        let look = json!({"name": "view_frames", "arguments": {
            "video": video, "at": ["2", "0:06.5"], "width": 320,
        }});
        let look = c.ask("tools/call", look);
        let content = look["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 4);
        assert_eq!(content[2]["text"], "0:06.500");
        let data = content[3]["data"].as_str().unwrap();
        let jpeg = base64::engine::general_purpose::STANDARD
            .decode(data)
            .unwrap();
        let picture = image::load_from_memory(&jpeg).unwrap();
        assert_eq!((picture.width(), picture.height()), (320, 180));

        let make = json!({
            "_meta": {"progressToken": "p"},
            "name": "make_gif",
            "arguments": {"video": video, "auto": "4x0.5s", "sheet": "auto", "output": gif},
        });
        let mut reply = c.ask("tools/call", make);
        let mut last = -1;
        while reply["method"] == "notifications/progress" {
            let now = reply["params"]["progress"].as_i64().unwrap();
            assert!(now > last && reply["params"]["progressToken"] == "p");
            last = now;
            reply = c.read();
        }
        assert!(last > 50);
        assert!(reply["result"].get("isError").is_none(), "{reply}");
        assert!(gif.is_file());

        // A cancelled call stops, saves nothing and sends no reply.
        let slow = json!({"name": "make_gif", "arguments": {
            "video": video, "clip": ["0-12"], "width": "source", "fps": "50",
            "output": dir.path().join("b.gif"),
        }});
        c.send(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": slow}));
        let cancelled = json!({"requestId": 7});
        c.send(json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": cancelled}));
        assert_eq!(c.ask("ping", json!({}))["id"], 1);
        c.close();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
