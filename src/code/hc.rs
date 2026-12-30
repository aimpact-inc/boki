//! The wire of `hc` (herdr-core), protocol generation 1: JSON-RPC, one message to a line, on a Unix
//! socket. After `hello` with `framed` the connection carries frames, which a terminal needs.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::mpsc;

use super::Id;

const GENERATION: u64 = 1;
const NEEDED: [&str; 5] = ["framed", "attach", "events", "status", "automatic_input"];

const PATIENCE: Duration = Duration::from_secs(5);
/// A quiet subscription still hears a heartbeat every 15 seconds.
const SILENCE: Duration = Duration::from_secs(45);
const MAX_LINE: u64 = 16 << 20;
const MAX_FRAME: u32 = 16 << 20;

const DATA: u8 = 0;
const CREDIT: u8 = 1;
const CLOSE: u8 = 2;
const RESIZE: u8 = 3;
const AUTOMATIC_INPUT: u8 = 6;

/// Lines above the screen that a terminal shows first, where its program leaves any.
const HISTORY: u32 = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Nobody answers, or the connection is lost.
    Down,
    /// Somebody answers who speaks another protocol, or not enough of this one.
    Outdated,
    /// It answered no.
    Refused,
}

impl From<std::io::Error> for Fault {
    fn from(_: std::io::Error) -> Self {
        Self::Down
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Terminal {
    pub address: String,
    pub state: String,
    pub cwd: String,
    pub created_ms: u64,
    #[serde(default)]
    pub title: String,
    pub status: Option<Status>,
    pub status_ms: Option<u64>,
    pub foreground: Option<Foreground>,
}

/// The words of the program itself.
#[derive(Clone, Debug, Deserialize)]
pub struct Status {
    pub app: Option<String>,
    pub state: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Foreground {
    pub cwd: String,
}

#[derive(Debug, Deserialize)]
pub struct Event {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub terminal: String,
    #[serde(default)]
    pub data: Value,
}

struct Connection {
    core_id: String,
    from: BufReader<OwnedReadHalf>,
    to: OwnedWriteHalf,
}

#[derive(Deserialize)]
struct Reply {
    result: Option<Value>,
    error: Option<RpcError>,
}

#[derive(Deserialize)]
struct RpcError {
    #[serde(rename = "code")]
    _code: i64,
}

impl Connection {
    async fn open(socket: &Path, framed: bool) -> Result<Self, Fault> {
        #[derive(Deserialize)]
        struct Core {
            id: String,
        }
        #[derive(Deserialize)]
        struct Hello {
            core: Core,
            generation: u64,
            #[serde(default)]
            framed: bool,
            features: Vec<String>,
        }
        let (from, to) = UnixStream::connect(socket).await?.into_split();
        let mut connection = Self {
            core_id: String::new(),
            from: BufReader::new(from),
            to,
        };
        let asked = request(
            "hello",
            &json!({"generation": GENERATION, "framed": framed}),
        );
        connection.to.write_all(&asked).await?;
        // A core of another generation refuses.
        let hello: Hello = answer(&connection.line().await?).map_err(|_| Fault::Outdated)?;
        let enough = NEEDED
            .iter()
            .all(|need| hello.features.iter().any(|has| has == need));
        if hello.generation != GENERATION
            || hello.framed != framed
            || !enough
            || hello.core.id.is_empty()
        {
            return Err(Fault::Outdated);
        }
        connection.core_id = hello.core.id;
        Ok(connection)
    }

    async fn line(&mut self) -> Result<Vec<u8>, Fault> {
        let mut line = Vec::new();
        (&mut self.from)
            .take(MAX_LINE)
            .read_until(b'\n', &mut line)
            .await?;
        line.ends_with(b"\n").then_some(line).ok_or(Fault::Down)
    }
}

fn request(method: &str, params: &Value) -> Vec<u8> {
    let mut line = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
        .to_string()
        .into_bytes();
    line.push(b'\n');
    line
}

fn answer<T: DeserializeOwned>(line: &[u8]) -> Result<T, Fault> {
    let reply: Reply = serde_json::from_slice(line).map_err(|_| Fault::Outdated)?;
    let result = match (reply.result, reply.error) {
        (Some(value), None) => value,
        (None, Some(_)) => return Err(Fault::Refused),
        _ => return Err(Fault::Outdated),
    };
    serde_json::from_value(result).map_err(|_| Fault::Outdated)
}

async fn within<T>(work: impl Future<Output = Result<T, Fault>>) -> Result<T, Fault> {
    tokio::time::timeout(PATIENCE, work)
        .await
        .unwrap_or(Err(Fault::Down))
}

/// Connect and check identity before marking a launch as possibly sent.
pub(crate) struct CoreCall(Connection);

impl CoreCall {
    pub(crate) async fn open(socket: &Path, core_id: &str) -> Result<Self, Fault> {
        let connection = within(Connection::open(socket, false)).await?;
        if connection.core_id != core_id {
            return Err(Fault::Refused);
        }
        Ok(Self(connection))
    }

    pub(crate) async fn send<T: DeserializeOwned>(
        mut self,
        method: &str,
        params: &Value,
    ) -> Result<T, Fault> {
        within(async {
            self.0.to.write_all(&request(method, params)).await?;
            answer(&self.0.line().await?)
        })
        .await
    }
}

pub(crate) async fn call_on<T: DeserializeOwned>(
    socket: &Path,
    core_id: &str,
    method: &str,
    params: &Value,
) -> Result<T, Fault> {
    CoreCall::open(socket, core_id)
        .await?
        .send(method, params)
        .await
}

/// What changes from now on.
pub struct Events(Connection);

impl Events {
    pub fn core_id(&self) -> &str {
        &self.0.core_id
    }

    pub async fn next(&mut self) -> Result<Event, Fault> {
        #[derive(Deserialize)]
        #[serde(tag = "method", content = "params", rename_all = "lowercase")]
        enum Notification {
            Event(Event),
            Heartbeat {},
        }
        loop {
            let line = tokio::time::timeout(SILENCE, self.0.line())
                .await
                .map_err(|_| Fault::Down)??;
            match serde_json::from_slice(&line).map_err(|_| Fault::Outdated)? {
                Notification::Event(event) => return Ok(event),
                Notification::Heartbeat {} => {}
            }
        }
    }
}

/// Every terminal now, and then the changes, with nothing lost between the two.
pub async fn subscribe(socket: &Path) -> Result<(Vec<Terminal>, Events), Fault> {
    #[derive(Deserialize)]
    struct Snapshot {
        terminals: Vec<Terminal>,
    }
    within(async {
        let mut connection = Connection::open(socket, false).await?;
        let asked = request("events.subscribe", &json!({}));
        connection.to.write_all(&asked).await?;
        let snapshot: Snapshot = answer(&connection.line().await?)?;
        Ok((snapshot.terminals, Events(connection)))
    })
    .await
}

/// What goes to a terminal.
#[derive(Debug)]
pub enum Input {
    /// From the user.
    Typed(Vec<u8>),
    /// The emulator's own answer to a question of the program. The core must be able to tell it from
    /// typing: it may have answered already, and only typing makes this the viewer in charge.
    Automatic(Vec<u8>),
    /// Columns and rows.
    Size(u16, u16),
    /// This many bytes are drawn; the core sends as many more. It waits after 256 KB.
    Drawn(u32),
}

/// The viewer: its size in cells, and its colors as `#rrggbb`, for programs that ask.
#[derive(Clone, Debug)]
pub struct Viewer {
    pub cols: u16,
    pub rows: u16,
    pub foreground: Option<String>,
    pub background: Option<String>,
    /// It was here before the connection broke, so it takes the size only once it is used again.
    pub again: bool,
}

pub struct Stream {
    /// The result associated with the first DATA frame, the attach paint.
    /// Later DATA is live output without a result version.
    pub result_at_attach: Option<u64>,
    pub input: mpsc::UnboundedSender<Input>,
    /// Ends with the terminal or the connection. It holds no more than the credit allows.
    pub output: mpsc::UnboundedReceiver<Vec<u8>>,
}

/// Opens a terminal to type into. It is let go when `input` is dropped; its program runs on.
/// `core` is the one that listed it: another can answer at the same socket by now, and it has the same
/// addresses. It must not even hear of the size.
pub async fn attach(socket: &Path, core: &str, id: &Id, viewer: &Viewer) -> Result<Stream, Fault> {
    #[derive(Deserialize)]
    struct Opened {
        address: String,
        created_ms: u64,
        status: Option<Status>,
        status_ms: Option<u64>,
    }
    #[derive(Deserialize)]
    struct Attached {
        channel: u32,
        terminal: Opened,
        #[serde(default)]
        automatic_input: bool,
    }
    let (
        Connection {
            mut from, mut to, ..
        },
        channel,
        result_at_attach,
    ) = within(async {
        let mut connection = Connection::open(socket, true).await?;
        if connection.core_id != core {
            return Err(Fault::Refused);
        }
        let asked = request(
            "terminal.attach",
            &json!({
                "terminal": id.address,
                "cols": viewer.cols,
                "rows": viewer.rows,
                "history": HISTORY,
                "resumed": viewer.again,
                "display": {"fg": viewer.foreground, "bg": viewer.background},
            }),
        );
        connection.to.write_all(&frame(0, DATA, &asked)).await?;
        let attached: Attached = loop {
            let (channel, kind, payload) = read_frame(&mut connection.from).await?;
            if channel == 0 && kind == DATA {
                break answer(&payload)?;
            }
        };
        if !attached.automatic_input {
            return Err(Fault::Outdated);
        }
        // The same core can have started anew, and its addresses with it.
        if attached.terminal.address != id.address || attached.terminal.created_ms != id.created {
            return Err(Fault::Refused);
        }
        let result_at_attach = attached
            .terminal
            .status
            .filter(|s| s.state == "done")
            .and(attached.terminal.status_ms);
        Ok((connection, attached.channel, result_at_attach))
    })
    .await?;

    let (input, mut inputs) = mpsc::unbounded_channel();
    let (outputs, output) = mpsc::unbounded_channel();
    let reader = tokio::spawn(async move {
        while let Ok((on, kind, payload)) = read_frame(&mut from).await {
            if on != channel {
                continue;
            }
            match kind {
                DATA if outputs.send(payload).is_err() => break,
                CLOSE => break,
                _ => {}
            }
        }
    });
    tokio::spawn(async move {
        while let Some(next) = inputs.recv().await {
            let bytes = match next {
                Input::Typed(bytes) => frame(channel, DATA, &bytes),
                Input::Automatic(bytes) => frame(channel, AUTOMATIC_INPUT, &bytes),
                Input::Size(cols, rows) => {
                    let [a, b] = cols.to_le_bytes();
                    let [c, d] = rows.to_le_bytes();
                    frame(channel, RESIZE, &[a, b, c, d])
                }
                Input::Drawn(count) => frame(channel, CREDIT, &count.to_le_bytes()),
            };
            if to.write_all(&bytes).await.is_err() {
                break;
            }
        }
        let _ = to.write_all(&frame(channel, CLOSE, &[])).await;
        let _ = to.shutdown().await;
        reader.abort();
    });
    Ok(Stream {
        result_at_attach,
        input,
        output,
    })
}

fn frame(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    let length = u32::try_from(payload.len()).expect("a frame is far below 4 GB");
    let mut frame = Vec::with_capacity(9 + payload.len());
    frame.extend(channel.to_le_bytes());
    frame.push(kind);
    frame.extend(length.to_le_bytes());
    frame.extend(payload);
    frame
}

async fn read_frame(from: &mut BufReader<OwnedReadHalf>) -> Result<(u32, u8, Vec<u8>), Fault> {
    let channel = from.read_u32_le().await?;
    let kind = from.read_u8().await?;
    let length = from.read_u32_le().await?;
    if length > MAX_FRAME {
        return Err(Fault::Outdated);
    }
    let mut payload = vec![0; length as usize];
    from.read_exact(&mut payload).await?;
    Ok((channel, kind, payload))
}
