//! Local-only Discord Rich Presence integration.
//!
//! WADlock talks to the Discord desktop client over its local IPC socket /
//! named pipe. There is no HTTP API, webhook, bot token or background service:
//! the optional worker lives only while this WADlock process is running and
//! silently disables itself when Discord isn't running.

#[cfg(windows)]
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// WADlock's Discord Application ID (Developer Portal → General Information).
pub const APPLICATION_ID: &str = "1588636485123309819";
pub const WEBSITE_URL: &str = "https://wadlock.de";
pub const LARGE_IMAGE_KEY: &str = "wadlock_icon";
pub const APP_TITLE: &str = "WADlock - Library & Launcher";
pub const LINK_LABEL: &str = "Get WADlock Launcher";

const IPC_RETRY_AFTER: Duration = Duration::from_secs(15);
const IO_TIMEOUT: Duration = Duration::from_millis(600);
const MAX_FRAME_LEN: usize = 256 * 1024;
const MAX_TEXT_CHARS: usize = 128;

/// The two presence states WADlock publishes while it is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscordActivity {
    /// WADlock is open, but no tracked game process is running.
    Browsing,
    /// A profile launched by WADlock is currently running.
    Playing {
        profile_title: String,
        game_name: String,
    },
}

impl DiscordActivity {
    pub fn playing(profile_title: &str, game_name: Option<&str>) -> Self {
        Self::Playing {
            profile_title: profile_title.to_owned(),
            game_name: game_name.unwrap_or_default().to_owned(),
        }
    }

    fn payload(&self) -> Value {
        let detail = match self {
            Self::Browsing => "Browsing Profile Library".to_owned(),
            Self::Playing {
                profile_title,
                game_name: _,
            } => {
                let title = clean_text(profile_title, "a game");
                clean_text(&format!("Playing {title}"), "Playing a game")
            }
        };
        let state = match self {
            Self::Browsing => "Ready to play".to_owned(),
            Self::Playing { game_name, .. } => {
                if game_name.trim().is_empty() {
                    "UZDoom".to_owned()
                } else {
                    clean_text(&format!("UZDoom · {}", game_name.trim()), "UZDoom")
                }
            }
        };
        json!({
            "details": detail,
            "state": state,
            "assets": {
                "large_image": LARGE_IMAGE_KEY,
                "large_text": APP_TITLE,
            },
            "buttons": [{
                "label": LINK_LABEL,
                "url": WEBSITE_URL,
            }],
            "instance": false,
        })
    }
}

fn clean_text(value: &str, fallback: &str) -> String {
    let trimmed = value.trim();
    let source = if trimmed.is_empty() {
        fallback
    } else {
        trimmed
    };
    let mut text: String = source.chars().take(MAX_TEXT_CHARS).collect();
    if text.chars().count() < 2 {
        text = fallback.to_owned();
    }
    text
}

enum Command {
    Set(DiscordActivity),
    Shutdown,
}

/// Handle to the optional Discord IPC worker. Dropping it clears the activity
/// and stops the thread; when disabled, WADlock never starts a worker at all.
pub struct DiscordPresence {
    sender: Option<Sender<Command>>,
    worker: Option<JoinHandle<()>>,
}

impl DiscordPresence {
    pub fn start() -> Self {
        let (sender, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("wadlock-discord".to_owned())
            .spawn(move || worker_loop(receiver))
            .ok();
        Self {
            sender: Some(sender),
            worker,
        }
    }

    pub fn set(&self, activity: DiscordActivity) {
        if let Some(sender) = &self.sender {
            let _ = sender.send(Command::Set(activity));
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(Command::Shutdown);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for DiscordPresence {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker_loop(receiver: Receiver<Command>) {
    let mut connection: Option<Connection> = None;
    let mut desired: Option<DiscordActivity> = None;

    loop {
        if connection.is_none()
            && let Some(activity) = desired.as_ref()
            && let Ok(mut candidate) = Connection::connect()
            && candidate.set_activity(activity).is_ok()
        {
            connection = Some(candidate);
        }

        let command = if connection.is_none() && desired.is_some() {
            match receiver.recv_timeout(IPC_RETRY_AFTER) {
                Ok(command) => Some(command),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => {
                    clear_connection(&mut connection);
                    break;
                }
            }
        } else {
            match receiver.recv() {
                Ok(command) => Some(command),
                Err(_) => {
                    clear_connection(&mut connection);
                    break;
                }
            }
        };

        let Some(command) = command else {
            continue;
        };
        match command {
            Command::Set(activity) => {
                desired = Some(activity);
                let failed = connection.as_mut().is_some_and(|connection| {
                    connection
                        .set_activity(desired.as_ref().expect("set"))
                        .is_err()
                });
                if failed {
                    connection = None;
                }
            }
            Command::Shutdown => {
                clear_connection(&mut connection);
                break;
            }
        }
    }
}

fn clear_connection(connection: &mut Option<Connection>) {
    if let Some(mut connection) = connection.take() {
        let _ = connection.clear();
    }
}

struct Connection {
    transport: Transport,
    input: Vec<u8>,
    nonce: u64,
}

impl Connection {
    fn connect() -> io::Result<Self> {
        let mut last_error = io::Error::new(io::ErrorKind::NotFound, "Discord IPC not found");
        for path in ipc_paths() {
            match Transport::connect(&path) {
                Ok(transport) => {
                    let mut connection = Self {
                        transport,
                        input: Vec::new(),
                        nonce: 0,
                    };
                    match connection.handshake() {
                        Ok(()) => return Ok(connection),
                        Err(err) => last_error = err,
                    }
                }
                Err(err) => last_error = err,
            }
        }
        Err(last_error)
    }

    fn handshake(&mut self) -> io::Result<()> {
        self.write_frame(
            0,
            &json!({
                "v": 1,
                "client_id": APPLICATION_ID,
            }),
        )?;
        let deadline = Instant::now() + IO_TIMEOUT;
        loop {
            let (opcode, payload) = self.read_frame(deadline)?;
            match opcode {
                3 => self.write_frame(4, &json!({}))?,
                2 => {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "Discord closed the IPC connection",
                    ));
                }
                1 => {
                    let Ok(value) = serde_json::from_slice::<Value>(&payload) else {
                        continue;
                    };
                    match value.get("evt").and_then(Value::as_str) {
                        Some("READY") => return Ok(()),
                        Some("ERROR") => {
                            return Err(io::Error::other("Discord rejected the RPC handshake"));
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    fn set_activity(&mut self, activity: &DiscordActivity) -> io::Result<()> {
        self.nonce += 1;
        let nonce = format!("wadlock-{}", self.nonce);
        self.write_frame(
            1,
            &json!({
                "cmd": "SET_ACTIVITY",
                "args": {
                    "pid": std::process::id(),
                    "activity": activity.payload(),
                },
                "nonce": nonce,
            }),
        )?;
        let deadline = Instant::now() + IO_TIMEOUT;
        loop {
            let (opcode, payload) = self.read_frame(deadline)?;
            match opcode {
                3 => self.write_frame(4, &json!({}))?,
                2 => {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "Discord closed the IPC connection",
                    ));
                }
                1 => {
                    let Ok(value) = serde_json::from_slice::<Value>(&payload) else {
                        continue;
                    };
                    if value.get("evt").and_then(Value::as_str) == Some("ERROR") {
                        return Err(io::Error::other("Discord rejected the activity"));
                    }
                    if value.get("nonce").and_then(Value::as_str) == Some(nonce.as_str())
                        || value.get("cmd").and_then(Value::as_str) == Some("SET_ACTIVITY")
                    {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
    }

    fn clear(&mut self) -> io::Result<()> {
        self.write_frame(
            1,
            &json!({
                "cmd": "SET_ACTIVITY",
                "args": {
                    "pid": std::process::id(),
                    "activity": Value::Null,
                },
                "nonce": "wadlock-clear",
            }),
        )
    }

    fn write_frame(&mut self, opcode: u32, payload: &Value) -> io::Result<()> {
        let frame = encode_frame(opcode, payload)?;
        self.transport.write_all(&frame)
    }

    fn read_frame(&mut self, deadline: Instant) -> io::Result<(u32, Vec<u8>)> {
        loop {
            if let Some(frame) = self.take_frame()? {
                return Ok(frame);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Discord IPC timed out",
                ));
            }
            let mut chunk = [0u8; 4096];
            match self.transport.read_chunk(&mut chunk)? {
                Some(0) => thread::sleep(Duration::from_millis(4)),
                Some(read) => self.input.extend_from_slice(&chunk[..read]),
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Discord IPC closed",
                    ));
                }
            }
        }
    }

    fn take_frame(&mut self) -> io::Result<Option<(u32, Vec<u8>)>> {
        if self.input.len() < 8 {
            return Ok(None);
        }
        let opcode = u32::from_le_bytes(self.input[0..4].try_into().expect("four bytes"));
        let length = u32::from_le_bytes(self.input[4..8].try_into().expect("four bytes")) as usize;
        if length > MAX_FRAME_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Discord IPC frame is too large",
            ));
        }
        if self.input.len() < 8 + length {
            return Ok(None);
        }
        let payload = self.input[8..8 + length].to_vec();
        self.input.drain(..8 + length);
        Ok(Some((opcode, payload)))
    }
}

fn encode_frame(opcode: u32, payload: &Value) -> io::Result<Vec<u8>> {
    let payload = serde_json::to_vec(payload)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    let length = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Discord payload too large"))?;
    let mut frame = Vec::with_capacity(8 + payload.len());
    frame.extend_from_slice(&opcode.to_le_bytes());
    frame.extend_from_slice(&length.to_le_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

#[cfg(unix)]
fn ipc_paths() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for var in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
        if let Some(dir) = std::env::var_os(var).filter(|dir| !dir.is_empty()) {
            roots.push(PathBuf::from(dir));
        }
    }
    roots.push(PathBuf::from("/tmp"));
    let mut paths = Vec::with_capacity(roots.len() * 10);
    for root in roots {
        for index in 0..10 {
            paths.push(root.join(format!("discord-ipc-{index}")));
        }
    }
    paths
}

#[cfg(windows)]
fn ipc_paths() -> Vec<PathBuf> {
    (0..10)
        .map(|index| PathBuf::from(format!(r"\\.\pipe\discord-ipc-{index}")))
        .collect()
}

#[cfg(not(any(unix, windows)))]
fn ipc_paths() -> Vec<PathBuf> {
    Vec::new()
}

enum Transport {
    #[cfg(unix)]
    Unix(UnixStream),
    #[cfg(windows)]
    Pipe(File),
    #[cfg(not(any(unix, windows)))]
    Unsupported,
}

impl Transport {
    fn connect(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let stream = UnixStream::connect(path)?;
            stream.set_read_timeout(Some(Duration::from_millis(25)))?;
            stream.set_write_timeout(Some(IO_TIMEOUT))?;
            Ok(Self::Unix(stream))
        }
        #[cfg(windows)]
        {
            let _ = path;
            let pipe = OpenOptions::new().read(true).write(true).open(path)?;
            Ok(Self::Pipe(pipe))
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Discord IPC is not supported on this platform",
            ))
        }
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self {
            #[cfg(unix)]
            Self::Unix(stream) => stream.write_all(bytes),
            #[cfg(windows)]
            Self::Pipe(file) => file.write_all(bytes),
            #[cfg(not(any(unix, windows)))]
            Self::Unsupported => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Discord IPC is not supported on this platform",
            )),
        }
    }

    /// Returns `Some(0)` when no data is ready yet, `Some(n)` after reading n
    /// bytes, or `None` when the peer closed the connection.
    fn read_chunk(&mut self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        match self {
            #[cfg(unix)]
            Self::Unix(stream) => match stream.read(buffer) {
                Ok(0) => Ok(None),
                Ok(read) => Ok(Some(read)),
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    Ok(Some(0))
                }
                Err(err) => Err(err),
            },
            #[cfg(windows)]
            Self::Pipe(file) => {
                use std::ptr;
                use windows_sys::Win32::System::Pipes::PeekNamedPipe;

                let mut available = 0u32;
                // SAFETY: `file` owns a valid pipe handle; PeekNamedPipe only
                // writes to the provided `available` counter here.
                let ok = unsafe {
                    PeekNamedPipe(
                        file.as_raw_handle() as _,
                        ptr::null_mut(),
                        0,
                        ptr::null_mut(),
                        &mut available,
                        ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    let err = io::Error::last_os_error();
                    return Err(err);
                }
                if available == 0 {
                    return Ok(Some(0));
                }
                let want = buffer.len().min(available as usize);
                match file.read(&mut buffer[..want]) {
                    Ok(0) => Ok(None),
                    Ok(read) => Ok(Some(read)),
                    Err(err) => Err(err),
                }
            }
            #[cfg(not(any(unix, windows)))]
            Self::Unsupported => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Discord IPC is not supported on this platform",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::time::Duration;

    #[test]
    fn activity_payload_matches_the_preview() {
        let playing = DiscordActivity::playing("Trench Foot", Some("DOOM II")).payload();
        assert_eq!(playing["details"], "Playing Trench Foot");
        assert_eq!(playing["state"], "UZDoom · DOOM II");
        assert_eq!(playing["assets"]["large_image"], LARGE_IMAGE_KEY);
        assert_eq!(playing["buttons"][0]["label"], "Get WADlock Launcher");
        assert_eq!(playing["buttons"][0]["url"], WEBSITE_URL);

        let browsing = DiscordActivity::Browsing.payload();
        assert_eq!(browsing["details"], "Browsing Profile Library");
        assert_eq!(browsing["state"], "Ready to play");

        let missing_game = DiscordActivity::playing("Solo", None).payload();
        assert_eq!(missing_game["state"], "UZDoom");
    }

    #[test]
    fn frame_uses_opcode_then_little_endian_length() {
        let frame = encode_frame(0, &json!({"v": 1})).unwrap();
        assert_eq!(&frame[0..4], &0u32.to_le_bytes());
        let length = u32::from_le_bytes(frame[4..8].try_into().unwrap()) as usize;
        assert_eq!(length, frame.len() - 8);
        assert_eq!(
            serde_json::from_slice::<Value>(&frame[8..]).unwrap()["v"],
            1
        );
    }

    #[cfg(unix)]
    fn write_test_frame(stream: &mut UnixStream, opcode: u32, payload: &Value) {
        let frame = encode_frame(opcode, payload).unwrap();
        stream.write_all(&frame).unwrap();
    }

    #[cfg(unix)]
    fn read_test_frame(stream: &mut UnixStream) -> (u32, Value) {
        let mut header = [0u8; 8];
        stream.read_exact(&mut header).unwrap();
        let opcode = u32::from_le_bytes(header[0..4].try_into().unwrap());
        let length = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        let mut payload = vec![0u8; length];
        stream.read_exact(&mut payload).unwrap();
        (opcode, serde_json::from_slice(&payload).unwrap())
    }

    #[cfg(unix)]
    #[test]
    fn connection_handshakes_sets_activity_and_clears() {
        let (client, mut server) = UnixStream::pair().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let server = thread::spawn(move || {
            let (opcode, handshake) = read_test_frame(&mut server);
            assert_eq!(opcode, 0);
            assert_eq!(handshake["v"], 1);
            assert_eq!(handshake["client_id"], APPLICATION_ID);
            write_test_frame(
                &mut server,
                1,
                &json!({"cmd": "DISPATCH", "evt": "READY", "data": {}}),
            );

            let (opcode, update) = read_test_frame(&mut server);
            assert_eq!(opcode, 1);
            assert_eq!(update["cmd"], "SET_ACTIVITY");
            assert_eq!(update["args"]["activity"]["details"], "Playing Trench Foot");
            assert_eq!(
                update["args"]["activity"]["buttons"][0]["label"],
                "Get WADlock Launcher"
            );
            let nonce = update["nonce"].clone();
            write_test_frame(
                &mut server,
                1,
                &json!({"cmd": "SET_ACTIVITY", "data": {}, "nonce": nonce}),
            );

            let (opcode, clear) = read_test_frame(&mut server);
            assert_eq!(opcode, 1);
            assert_eq!(clear["cmd"], "SET_ACTIVITY");
            assert!(clear["args"]["activity"].is_null());
        });

        client
            .set_read_timeout(Some(Duration::from_millis(25)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_millis(600)))
            .unwrap();
        let mut connection = Connection {
            transport: Transport::Unix(client),
            input: Vec::new(),
            nonce: 0,
        };
        connection.handshake().unwrap();
        connection
            .set_activity(&DiscordActivity::playing("Trench Foot", Some("DOOM II")))
            .unwrap();
        connection.clear().unwrap();
        server.join().unwrap();
    }
}
