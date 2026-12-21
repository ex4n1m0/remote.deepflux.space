//! The messages two Deeparzak apps exchange over the sealed channel
//! (ADR-025) — a call with a JSON head and sometimes a block of bytes, and
//! its answer the same way — and the small remote-call layer on top:
//! either side may call, either side answers.

use super::engine::link_error;
use super::seal::Sealed;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// The most bytes one message carries: a chunk of a file, with room.
pub const DATA_CAP: usize = 1024 * 1024;
/// The most JSON one message carries: a folder's rows.
pub const HEAD_CAP: usize = 8 * 1024 * 1024;

const CALL: u8 = 1;
const ANSWER: u8 = 2;
const ANSWER_WITH_DATA: u8 = 3;
const REFUSAL: u8 = 4;
/// The calls one side answers at once.
const ANSWERING: usize = 16;
/// How long a call waits for its answer. Generous — a chunk on a slow line
/// is seconds — but finite: a call that waits for good is a job that can
/// neither pause nor be cancelled.
const CALL_DEADLINE: Duration = Duration::from_secs(180);
/// What a small housekeeping call waits instead (abort, discard): one sent
/// while a connection is being torn down is not worth three minutes of
/// "Transferring…" — a few seconds say whether the other side is there.
const BRIEF_DEADLINE: Duration = Duration::from_secs(10);

/// One message as it travels: `kind` is a call ([`CALL`]) or an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub kind: u8,
    pub id: u64,
    pub head: Vec<u8>,
    pub data: Vec<u8>,
}

impl Message {
    fn call(id: u64, op: &str, args: &Value, data: Vec<u8>) -> Result<Self, String> {
        let head =
            serde_json::to_vec(&json!({ "op": op, "args": args })).map_err(|e| e.to_string())?;
        Ok(Self {
            kind: CALL,
            id,
            head,
            data,
        })
    }
}

/// `[u32 total][u8 kind][u64 id][u32 head][head][u32 bytes][bytes]`, little-endian.
pub fn encode(message: &Message) -> Result<Vec<u8>, String> {
    let head = u32::try_from(message.head.len())
        .map_err(|_| "A message's head is too long".to_owned())? as usize;
    let data = u32::try_from(message.data.len())
        .map_err(|_| "A message carries too many bytes".to_owned())? as usize;
    let total = 1 + 8 + 4 + head + 4 + data;
    let mut out = Vec::with_capacity(4 + total);
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.push(message.kind);
    out.extend_from_slice(&message.id.to_le_bytes());
    out.extend_from_slice(&(head as u32).to_le_bytes());
    out.extend_from_slice(&message.head);
    out.extend_from_slice(&(data as u32).to_le_bytes());
    out.extend_from_slice(&message.data);
    Ok(out)
}

pub fn decode(bytes: &[u8]) -> Result<Message, String> {
    let field = |at: usize| -> Result<usize, String> {
        bytes
            .get(at..at + 4)
            .map(|f| u32::from_le_bytes(f.try_into().expect("four bytes")) as usize)
            .ok_or_else(|| "A message was cut short".to_owned())
    };
    if bytes.len() < 4 || bytes.len() > HEAD_CAP + DATA_CAP + 32 {
        return Err("A message has a length the channel never sends".to_owned());
    }
    let total = field(0)?;
    if bytes.len() != 4 + total || total < 17 {
        return Err("A message was not the length it said".to_owned());
    }
    let id = u64::from_le_bytes(bytes[5..13].try_into().expect("eight bytes"));
    let head = field(13)?;
    let head_end = 17 + head;
    let head = bytes
        .get(17..head_end)
        .ok_or("A message's head is cut short".to_owned())?
        .to_vec();
    let data = field(head_end)?;
    let data = bytes
        .get(head_end + 4..head_end + 4 + data)
        .ok_or("A message's bytes are cut short".to_owned())?
        .to_vec();
    Ok(Message {
        kind: bytes[4],
        id,
        head,
        data,
    })
}

/// Sends one message, sealed.
pub fn send(sealed: &Sealed, writer: &mut dyn Write, message: &Message) -> Result<(), String> {
    sealed.send(writer, &encode(message)?)
}

/// Receives one message, unsealed (its length is said inside the seal).
pub fn receive(sealed: &Sealed, reader: &mut dyn Read) -> Result<Message, String> {
    let mut body = Vec::new();
    sealed.receive_message(reader, &mut body).map_err(|why| {
        if why.starts_with("The connection ended") {
            link_error("The other computer stopped answering")
        } else {
            why
        }
    })?;
    decode(&body)
}

/// What answers the other computer's calls: a JSON value, and sometimes bytes.
pub trait Handler: Send + Sync {
    fn handle(&self, op: &str, args: &Value, data: Vec<u8>) -> Result<(Value, Vec<u8>), String>;
}

/// A field of a call's arguments.
pub fn arg<'a>(args: &'a Value, name: &str) -> Result<&'a Value, String> {
    args.get(name)
        .ok_or_else(|| format!("The call is missing its {name}"))
}

pub fn arg_str<'a>(args: &'a Value, name: &str) -> Result<&'a str, String> {
    arg(args, name)?
        .as_str()
        .ok_or_else(|| format!("The call's {name} is not text"))
}

pub fn arg_u64(args: &Value, name: &str) -> Result<u64, String> {
    arg(args, name)?
        .as_u64()
        .ok_or_else(|| format!("The call's {name} is not a number"))
}

pub fn arg_bool(args: &Value, name: &str) -> Result<bool, String> {
    arg(args, name)?
        .as_bool()
        .ok_or_else(|| format!("The call's {name} is not yes or no"))
}

type Reply = Result<(Value, Vec<u8>), String>;

/// Lets a thread in up to a limit.
struct Gate(Mutex<usize>, Condvar);

impl Gate {
    fn enter(&self) {
        let mut held = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while *held >= ANSWERING {
            held = self
                .1
                .wait(held)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        *held += 1;
    }

    fn leave(&self) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) -= 1;
        self.1.notify_one();
    }
}

/// A place in the [`Gate`], given up however the answerer ends (a panicked
/// one included: a place never given up would, sixteen times over, stop
/// this side's answers from being delivered).
struct Place<'a>(&'a Gate);

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.0.leave();
    }
}

/// The calls over one sealed connection. A thread reads and answers the
/// other computer's calls; a thread writes what this side sends.
pub struct Rpc {
    sealed: Arc<Sealed>,
    out: SyncSender<Vec<u8>>,
    waiting: Mutex<HashMap<u64, SyncSender<Reply>>>,
    next_id: AtomicU64,
    live: AtomicBool,
}

impl Rpc {
    /// Starts both threads over the raw `reader` and `writer` of a
    /// connection already sealed as `sealed`.
    pub fn start(
        sealed: Arc<Sealed>,
        mut reader: Box<dyn Read + Send>,
        mut writer: Box<dyn Write + Send>,
        handler: Arc<dyn Handler>,
    ) -> Arc<Self> {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(256);
        let rpc = Arc::new(Self {
            sealed: Arc::clone(&sealed),
            out: tx,
            waiting: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            live: AtomicBool::new(true),
        });
        let gate = Arc::new(Gate(Mutex::new(0), Condvar::new()));
        // The writer: everything that leaves here is sealed first.
        {
            let rpc = Arc::clone(&rpc);
            let sealed = Arc::clone(&sealed);
            std::thread::spawn(move || {
                loop {
                    match rx.recv_timeout(Duration::from_millis(250)) {
                        Ok(bytes) => {
                            if sealed.send(&mut writer, &bytes).is_err() || writer.flush().is_err()
                            {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if !rpc.live.load(Ordering::SeqCst) {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                rpc.dead();
            });
        }
        // The reader and answerer.
        {
            let rpc = Arc::clone(&rpc);
            let gate = Arc::clone(&gate);
            std::thread::spawn(move || {
                // Until the stream ends or a record fails its check.
                while let Ok(message) = receive(&rpc.sealed, &mut *reader) {
                    match message.kind {
                        CALL => {
                            let (rpc, handler, gate) =
                                (Arc::clone(&rpc), Arc::clone(&handler), Arc::clone(&gate));
                            gate.enter();
                            std::thread::spawn(move || {
                                let _place = Place(&gate);
                                let answered = Rpc::answer(&handler, message);
                                let _ = rpc.out.send(answered);
                            });
                        }
                        _ => {
                            let sender = rpc
                                .waiting
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .remove(&message.id);
                            if let Some(sender) = sender {
                                let _ = sender.send(Rpc::read_answer(message));
                            }
                        }
                    }
                }
                rpc.dead();
            });
        }
        rpc
    }

    fn answer(handler: &Arc<dyn Handler>, call: Message) -> Vec<u8> {
        let head: Value = serde_json::from_slice(&call.head).unwrap_or(Value::Null);
        let (op, args) = (
            head["op"].as_str().unwrap_or_default(),
            head["args"].clone(),
        );
        let message = match handler.handle(op, &args, call.data) {
            Ok((value, data)) => {
                let head = serde_json::to_vec(&value).unwrap_or_else(|_| b"null".to_vec());
                Message {
                    kind: if data.is_empty() {
                        ANSWER
                    } else {
                        ANSWER_WITH_DATA
                    },
                    id: call.id,
                    head,
                    data,
                }
            }
            Err(why) => Message {
                kind: REFUSAL,
                id: call.id,
                head: why.into_bytes(),
                data: Vec::new(),
            },
        };
        encode(&message).unwrap_or_default()
    }

    fn read_answer(message: Message) -> Reply {
        if message.kind == REFUSAL {
            return Err(String::from_utf8_lossy(&message.head).into_owned());
        }
        let value = serde_json::from_slice(&message.head)
            .map_err(|_| "The other computer's answer was not understood".to_owned())?;
        Ok((value, message.data))
    }

    /// No connection any more: every call waiting ends with the link's error.
    fn dead(&self) {
        self.live.store(false, Ordering::SeqCst);
        self.waiting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    /// Ends this side of the connection (the other side's stream ends with it).
    pub fn close(&self) {
        self.dead();
    }

    pub fn is_live(&self) -> bool {
        self.live.load(Ordering::SeqCst)
    }

    /// Calls, and waits for the answer.
    pub fn call(&self, op: &str, args: Value) -> Result<Value, String> {
        self.call_with(op, args, Vec::new()).map(|(value, _)| value)
    }

    /// The same, carrying bytes.
    pub fn call_with(&self, op: &str, args: Value, data: Vec<u8>) -> Reply {
        self.ask(Message::call(
            self.next_id.fetch_add(1, Ordering::SeqCst),
            op,
            &args,
            data,
        )?)
    }

    /// A small housekeeping call that waits only [`BRIEF_DEADLINE`]: sent
    /// while a connection is being given up on, its answer is worth
    /// seconds, not minutes.
    pub fn call_briefly(&self, op: &str, args: Value) -> Result<Value, String> {
        self.ask_within(
            Message::call(
                self.next_id.fetch_add(1, Ordering::SeqCst),
                op,
                &args,
                Vec::new(),
            )?,
            BRIEF_DEADLINE,
        )
        .map(|(value, _)| value)
    }

    fn ask(&self, message: Message) -> Reply {
        let deadline = if cfg!(test) {
            Duration::from_secs(45)
        } else {
            CALL_DEADLINE
        };
        self.ask_within(message, deadline)
    }

    fn ask_within(&self, message: Message, deadline: Duration) -> Reply {
        if !self.is_live() {
            return Err(link_error("The other computer is not answering"));
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.waiting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(message.id, tx);
        let sent = self
            .out
            .send(encode(&message)?)
            .map_err(|_| link_error("The other computer is not answering"));
        if let Err(why) = sent {
            self.waiting
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&message.id);
            return Err(why);
        }
        // The sender is dropped when the connection dies: that ends the
        // wait. The wait also has an end of its own: one the other
        // computer stopped answering is not waited on for good — the
        // connection is ended there, and made again by the link. (A
        // test's in-memory pair has no connection to die, so there the
        // wait is only so long.)
        match rx.recv_timeout(deadline) {
            Ok(answered) => answered,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.dead();
                Err(link_error("The other computer did not answer in time"))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(link_error(
                "The connection was lost while waiting for the other computer",
            )),
        }
    }
}
