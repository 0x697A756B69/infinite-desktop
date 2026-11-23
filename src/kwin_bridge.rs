//! Between the daemon and the KWin script (kwin/): a KWin script can only
//! call D-Bus methods, so it asks this bridge for work with `Next`, which
//! waits for some, and gives back each answer with `Reply`. The daemon and the
//! commands talk to the bridge over a socket, as with labwc: a line of JSON
//! for each request, a line back for each; a `watch` connection gets the
//! windows now, then at each change the script reports with `Changed`.

use crate::compositor::runtime_path;
use async_channel::{Receiver, Sender};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::iter;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

pub const SOCKET: &str = "infinite-desktop-kwin.sock";
const NAME: &str = "org.infinitedesktop.KWin";
/// `Next` answers empty after it, within the 25 s D-Bus gives the script's call.
const POLL: Duration = Duration::from_secs(20);
/// What a request waits for the script: it is not running, after it.
const ANSWER: Duration = Duration::from_secs(2);

type Request = Option<(u64, String)>; // None wakes `Next` up empty

#[derive(Default)]
struct Shared {
    last_id: u64,
    waiting: HashMap<u64, mpsc::Sender<String>>,
    watchers: Vec<UnixStream>,
}

struct Bridge {
    queue: Receiver<Request>,
    shared: Arc<Mutex<Shared>>,
}

#[zbus::interface(name = "org.infinitedesktop.KWin")]
impl Bridge {
    /// The requests still waiting for an answer, as a JSON array of
    /// [id, request], once there is one.
    async fn next(&self) -> String {
        let mut batch = Vec::new();
        if let Ok(Some(first)) = self.queue.recv().await {
            batch.push(first);
        }
        while let Ok(request) = self.queue.try_recv() {
            batch.extend(request);
        }
        let shared = self.shared.lock().unwrap();
        let live: Vec<String> = batch
            .into_iter()
            .filter(|(id, _)| shared.waiting.contains_key(id))
            .map(|(id, request)| format!("[{id},{request}]"))
            .collect();
        format!("[{}]", live.join(","))
    }

    /// `id` as text: a number from QML is no D-Bus integer of a set size
    fn reply(&self, id: &str, reply: String) {
        let Ok(id) = id.parse::<u64>() else { return };
        if let Some(tx) = self.shared.lock().unwrap().waiting.remove(&id) {
            let _ = tx.send(reply);
        }
    }

    /// The windows changed: each watch gets them, those that went are dropped.
    fn changed(&self, windows: String) {
        let line = format!("{windows}\n");
        self.shared
            .lock()
            .unwrap()
            .watchers
            .retain_mut(|w| w.write_all(line.as_bytes()).is_ok());
    }
}

pub fn run() -> io::Result<()> {
    let (tx, rx) = async_channel::unbounded();
    let shared = Arc::new(Mutex::new(Shared::default()));
    let bridge = Bridge {
        queue: rx,
        shared: shared.clone(),
    };
    // the name first: a second bridge stops here, before taking the socket
    let _conn = zbus::blocking::connection::Builder::session()
        .and_then(|b| b.name(NAME))
        .and_then(|b| b.serve_at("/", bridge))
        .and_then(|b| b.build())
        .map_err(io::Error::other)?;
    let path = runtime_path(SOCKET)?;
    let _ = fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    let wake = tx.clone();
    thread::spawn(move || loop {
        thread::sleep(POLL);
        let _ = wake.send_blocking(None);
    });
    for stream in listener.incoming() {
        let (tx, shared) = (tx.clone(), shared.clone());
        let stream = stream?;
        thread::spawn(move || {
            if let Err(e) = serve(stream, &tx, &shared) {
                eprintln!("infinite-desktop: kwin-bridge: {e}");
            }
        });
    }
    Ok(())
}

/// Every request of a connection goes to the script at once, the answers
/// come back in their order: the pan sends a move per window at each frame.
fn serve(stream: UnixStream, tx: &Sender<Request>, shared: &Arc<Mutex<Shared>>) -> io::Result<()> {
    let mut out = stream.try_clone()?;
    let mut lines = BufReader::new(stream).lines();
    let Some(first) = lines.next().transpose()? else {
        return Ok(());
    };
    if first.trim() == "watch" {
        let windows = answer(ask(r#"{"op":"windows"}"#, tx, shared), shared);
        writeln!(out, "{windows}")?;
        // a watch that stops reading is dropped, not waited for
        out.set_write_timeout(Some(ANSWER))?;
        shared.lock().unwrap().watchers.push(out);
        return Ok(());
    }
    let (asked, answers) = mpsc::channel();
    let writer = {
        let shared = shared.clone();
        thread::spawn(move || -> io::Result<()> {
            for pending in answers {
                writeln!(out, "{}", answer(pending, &shared))?;
            }
            Ok(())
        })
    };
    for line in iter::once(Ok(first)).chain(lines) {
        if asked.send(ask(&line?, tx, shared)).is_err() {
            break; // the client went
        }
    }
    drop(asked);
    writer.join().unwrap_or(Ok(()))
}

/// A request on its way to the script, or already answered.
enum Pending {
    Answered(String),
    Waiting(u64, mpsc::Receiver<String>),
}

fn error(e: &str) -> String {
    json!({ "error": e }).to_string()
}

/// Hands `request` to the script; not JSON, it would break the whole batch.
fn ask(request: &str, tx: &Sender<Request>, shared: &Mutex<Shared>) -> Pending {
    if serde_json::from_str::<Value>(request).is_err() {
        return Pending::Answered(error("not JSON"));
    }
    let (reply, answer) = mpsc::channel();
    let id = {
        let mut shared = shared.lock().unwrap();
        shared.last_id += 1;
        let id = shared.last_id;
        shared.waiting.insert(id, reply);
        id
    };
    if tx.send_blocking(Some((id, request.into()))).is_err() {
        return Pending::Answered(error("the bridge is stopping"));
    }
    Pending::Waiting(id, answer)
}

/// The script's answer, or an error.
fn answer(pending: Pending, shared: &Mutex<Shared>) -> String {
    match pending {
        Pending::Answered(reply) => reply,
        Pending::Waiting(id, answer) => answer.recv_timeout(ANSWER).unwrap_or_else(|_| {
            // left out of the next batch: the script would run it late
            shared.lock().unwrap().waiting.remove(&id);
            error("the KWin script did not answer")
        }),
    }
}
