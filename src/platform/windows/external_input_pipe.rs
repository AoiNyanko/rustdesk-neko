//! Generic, opt-in local Named Pipe external input adapter client.
//!
//! Default OFF unless configured or auto-selected when ready. Connects only to
//! a local Windows Named Pipe (`\\.\pipe\<name>`). RustDesk does NOT bundle,
//! install, or manage any external driver or shim.
//!
//! Design notes:
//! - `probe()` uses `WaitNamedPipeW(path, 0)` so probing NEVER opens/closes a
//!   single-instance pipe server (avoiding teardown races).
//! - Mouse motion & wheel events are dispatched asynchronously via a dedicated
//!   background worker thread (`win-uuyc-pipe-tx`) that coalesces pure relative
//!   motion deltas while the pipe round-trip is in flight, eliminating queue
//!   backlog and post-stop cursor drift while preserving exact ordering around
//!   button edges, keyboard edges, and release.
//!
//! Line-delimited JSON protocol:
//! - `{"id":"1","op":"capabilities"}\n`
//! - `{"id":"2","op":"mouse","dx":1,"dy":0,"wheel":0,"pan":0,"buttons":0}\n`
//! - `{"id":"3","op":"key","usage":4,"down":1}\n`
//! - `{"id":"4","op":"release"}\n`

use std::{
    collections::VecDeque,
    ffi::OsStr,
    fs::OpenOptions,
    io::{self, BufRead, BufReader, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
};
use winapi::{
    shared::winerror::{ERROR_PIPE_BUSY, ERROR_SEM_TIMEOUT},
    um::{errhandlingapi::GetLastError, namedpipeapi::WaitNamedPipeW},
};

const FILE_FLAG_OVERLAPPED_NONE: u32 = 0;
const MAX_QUEUED_DISCRETE_OPS: usize = 256;

/// Default local Named Pipe endpoint exposed by an externally installed
/// UUYCInput bridge (`\\.\pipe\uuyc-inputbridge`).
pub const DEFAULT_UUYC_INPUT_PIPE: &str = r"\\.\pipe\uuyc-inputbridge";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalPipeProbe {
    NotConfigured,
    Ready,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PipeOp {
    Mouse {
        buttons: u8,
        dx: i32,
        dy: i32,
        wheel: i32,
        pan: i32,
    },
    Key {
        usage: u8,
        down: bool,
        modifiers: u8,
        keys: [u8; 6],
    },
    Release,
}

#[derive(Default)]
struct PipeQueue {
    /// Coalesced pure relative motion/wheel waiting to be sent when `ops` is empty.
    pending_move: bool,
    pending_buttons: u8,
    pending_dx: i32,
    pending_dy: i32,
    pending_wheel: i32,
    pending_pan: i32,
    /// Ordered discrete events (button edges, keys, release, and moves flushed before them).
    ops: VecDeque<PipeOp>,
    /// Last submitted button bitmask for edge detection.
    last_buttons: u8,
    /// Signals the worker thread to drain release and exit.
    closed: bool,
    /// Set by the worker thread on fatal I/O failure.
    failed: bool,
    last_error: Option<String>,
}

impl PipeQueue {
    fn flush_pending_move_to_ops(&mut self) {
        if !self.pending_move {
            return;
        }
        let op = PipeOp::Mouse {
            buttons: self.pending_buttons,
            dx: self.pending_dx,
            dy: self.pending_dy,
            wheel: self.pending_wheel,
            pan: self.pending_pan,
        };
        self.pending_move = false;
        self.pending_dx = 0;
        self.pending_dy = 0;
        self.pending_wheel = 0;
        self.pending_pan = 0;
        if op != (PipeOp::Mouse {
            buttons: self.last_buttons,
            dx: 0,
            dy: 0,
            wheel: 0,
            pan: 0,
        }) {
            self.push_op(op);
        }
    }

    fn push_op(&mut self, op: PipeOp) {
        // Guard against unbounded growth if the external pipe server stalls.
        // Drop the oldest pure-motion op if saturated; never drop Release.
        if self.ops.len() >= MAX_QUEUED_DISCRETE_OPS && !matches!(op, PipeOp::Release) {
            if let Some(pos) = self.ops.iter().position(|existing| {
                matches!(
                    existing,
                    PipeOp::Mouse {
                        buttons,
                        dx,
                        dy,
                        wheel,
                        pan,
                    } if *buttons == self.last_buttons && (*dx != 0 || *dy != 0 || *wheel != 0 || *pan != 0)
                )
            }) {
                self.ops.remove(pos);
            }
        }
        self.ops.push_back(op);
    }

    fn enqueue_mouse(&mut self, buttons: u8, dx: i32, dy: i32, wheel: i32, pan: i32) {
        if buttons != self.last_buttons {
            // Preserve chronological order: flush any accumulated motion under the old
            // button state before dispatching the new button edge.
            self.flush_pending_move_to_ops();
            self.last_buttons = buttons;
            self.push_op(PipeOp::Mouse {
                buttons,
                dx: dx.clamp(-32767, 32767),
                dy: dy.clamp(-32767, 32767),
                wheel: wheel.clamp(-127, 127),
                pan: pan.clamp(-127, 127),
            });
        } else {
            self.pending_buttons = buttons;
            self.pending_dx = self.pending_dx.saturating_add(dx).clamp(-32767, 32767);
            self.pending_dy = self.pending_dy.saturating_add(dy).clamp(-32767, 32767);
            self.pending_wheel = self.pending_wheel.saturating_add(wheel).clamp(-127, 127);
            self.pending_pan = self.pending_pan.saturating_add(pan).clamp(-127, 127);
            self.pending_move = true;
        }
    }

    fn enqueue_key(&mut self, usage: u8, down: bool, modifiers: u8, keys: [u8; 6]) {
        self.flush_pending_move_to_ops();
        self.push_op(PipeOp::Key {
            usage,
            down,
            modifiers,
            keys,
        });
    }

    fn enqueue_release(&mut self) {
        // Discard stale unsubmitted relative motion on release/exit.
        self.pending_move = false;
        self.pending_dx = 0;
        self.pending_dy = 0;
        self.pending_wheel = 0;
        self.pending_pan = 0;
        self.last_buttons = 0;
        self.ops.push_back(PipeOp::Release);
    }

    fn pop_next(&mut self) -> Option<PipeOp> {
        if let Some(op) = self.ops.pop_front() {
            return Some(op);
        }
        if self.pending_move {
            self.pending_move = false;
            let op = PipeOp::Mouse {
                buttons: self.pending_buttons,
                dx: self.pending_dx,
                dy: self.pending_dy,
                wheel: self.pending_wheel,
                pan: self.pending_pan,
            };
            self.pending_dx = 0;
            self.pending_dy = 0;
            self.pending_wheel = 0;
            self.pending_pan = 0;
            return Some(op);
        }
        None
    }
}

pub struct ExternalInputPipe {
    pipe_path: String,
    supports_keyboard: bool,
    supports_modifiers: bool,
    max_keyboard_usage: u8,
    shared: Arc<(Mutex<PipeQueue>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

/// Validates that a pipe path or bare pipe name resolves strictly to a local
/// Windows Named Pipe (`\\.\pipe\<name>`), rejecting remote UNC pipes
/// (`\\remotehost\pipe\...`), drive paths (`C:\...`), and path traversal (`..`).
pub fn sanitize_local_pipe_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rest = if let Some(r) = trimmed
        .strip_prefix(r"\\.\pipe\")
        .or_else(|| trimmed.strip_prefix(r"\\.\PIPE\"))
    {
        r
    } else if trimmed.starts_with(r"\\") || trimmed.contains(':') {
        return None;
    } else {
        trimmed
    };
    if rest.is_empty() || rest.contains('\\') || rest.contains('/') || rest.contains("..") {
        return None;
    }
    Some(format!(r"\\.\pipe\{rest}"))
}

fn send_json_line_sync(
    stream: &mut std::fs::File,
    payload: &serde_json::Value,
) -> io::Result<String> {
    let mut line = serde_json::to_string(payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()?;
    let mut reader = BufReader::new(&*stream);
    let mut resp = String::new();
    let n = reader.read_line(&mut resp)?;
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "External input pipe closed by server",
        ));
    }
    Ok(resp)
}

fn worker_loop(mut stream: std::fs::File, shared: Arc<(Mutex<PipeQueue>, Condvar)>) {
    let next_id = AtomicU64::new(10);
    let alloc_id = || next_id.fetch_add(1, Ordering::Relaxed).to_string();

    loop {
        let op = {
            let (lock, cvar) = &*shared;
            let mut q = lock.lock().unwrap();
            loop {
                if let Some(op) = q.pop_next() {
                    break Some(op);
                }
                if q.closed {
                    break None;
                }
                q = cvar.wait(q).unwrap();
            }
        };

        let Some(op) = op else {
            break;
        };

        let payload = match op {
            PipeOp::Mouse {
                buttons,
                dx,
                dy,
                wheel,
                pan,
            } => serde_json::json!({
                "id": alloc_id(),
                "op": "mouse",
                "dx": dx,
                "dy": dy,
                "wheel": wheel,
                "pan": pan,
                "buttons": buttons,
            }),
            PipeOp::Key {
                usage,
                down,
                modifiers,
                keys,
            } => serde_json::json!({
                "id": alloc_id(),
                "op": "key",
                "usage": usage,
                "down": if down { 1 } else { 0 },
                "modifiers": modifiers,
                "keys": keys,
            }),
            PipeOp::Release => serde_json::json!({
                "id": alloc_id(),
                "op": "release",
            }),
        };

        if let Err(err) = send_json_line_sync(&mut stream, &payload) {
            let (lock, _) = &*shared;
            let mut q = lock.lock().unwrap();
            q.failed = true;
            q.last_error = Some(err.to_string());
            break;
        }
    }
}

impl ExternalInputPipe {
    /// Non-intrusively checks whether the local Named Pipe exists via
    /// `WaitNamedPipeW(path, 0)`. Never opens or closes a pipe instance, so
    /// single-instance servers are never disturbed by probing.
    pub fn probe(raw_pipe: &str) -> ExternalPipeProbe {
        let Some(path) = sanitize_local_pipe_path(raw_pipe) else {
            return ExternalPipeProbe::NotConfigured;
        };
        let wide: Vec<u16> = OsStr::new(&path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 string.
        let ok = unsafe { WaitNamedPipeW(wide.as_ptr(), 0) };
        if ok != 0 {
            return ExternalPipeProbe::Ready;
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_SEM_TIMEOUT || err == ERROR_PIPE_BUSY {
            // Pipe exists and is currently serving another client/instance.
            ExternalPipeProbe::Ready
        } else {
            ExternalPipeProbe::Unavailable
        }
    }

    pub fn open(raw_pipe: &str) -> io::Result<Self> {
        let Some(path) = sanitize_local_pipe_path(raw_pipe) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "External input pipe must be a local \\\\.\\pipe\\<name> path",
            ));
        };
        Self::open_sanitized(&path)
    }

    fn open_sanitized(path: &str) -> io::Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OVERLAPPED_NONE)
            .open(path)?;

        let mut supports_keyboard = true;
        let mut supports_modifiers = false;
        let mut max_keyboard_usage: u8 = 0x65;

        // Query capabilities once synchronously during open to verify the bridge
        // speaks the JSON protocol and check whether its backing device is open.
        if let Ok(resp) = send_json_line_sync(
            &mut file,
            &serde_json::json!({
                "id": "1",
                "op": "capabilities"
            }),
        ) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&resp) {
                let result = val.get("result").unwrap_or(&val);
                if result.get("device").and_then(|v| v.as_str()) == Some("closed") {
                    return Err(io::Error::new(
                        io::ErrorKind::NotConnected,
                        "External input pipe bridge reports backing device closed",
                    ));
                }
                if let Some(kb) = result
                    .get("keyboard")
                    .or_else(|| val.get("keyboard"))
                    .and_then(|v| v.as_bool())
                {
                    supports_keyboard = kb;
                }
                if let Some(mods) = result
                    .get("modifiers")
                    .or_else(|| val.get("modifiers"))
                    .and_then(|v| v.as_bool())
                {
                    supports_modifiers = mods;
                }
                if let Some(max_u) = result
                    .get("max_usage")
                    .or_else(|| val.get("max_usage"))
                    .and_then(|v| v.as_u64())
                {
                    max_keyboard_usage = max_u.clamp(0x65, 0xFF) as u8;
                }
            }
        }

        let shared = Arc::new((Mutex::new(PipeQueue::default()), Condvar::new()));
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("win-uuyc-pipe-tx".to_owned())
            .spawn(move || worker_loop(file, worker_shared))?;

        Ok(Self {
            pipe_path: path.to_owned(),
            supports_keyboard,
            supports_modifiers,
            max_keyboard_usage,
            shared,
            worker: Some(worker),
        })
    }

    pub fn supports_keyboard(&self) -> bool {
        self.supports_keyboard
    }

    pub fn supports_modifiers(&self) -> bool {
        self.supports_modifiers
    }

    pub fn max_keyboard_usage(&self) -> u8 {
        self.max_keyboard_usage
    }

    pub fn pipe_path(&self) -> &str {
        &self.pipe_path
    }

    fn check_failed(q: &PipeQueue) -> io::Result<()> {
        if q.failed {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                q.last_error
                    .clone()
                    .unwrap_or_else(|| "External input pipe failed".to_owned()),
            ))
        } else {
            Ok(())
        }
    }

    pub fn send_mouse(
        &mut self,
        buttons: u8,
        dx: i32,
        dy: i32,
        wheel: i32,
        pan: i32,
    ) -> io::Result<()> {
        let (lock, cvar) = &*self.shared;
        let mut q = lock.lock().unwrap();
        Self::check_failed(&q)?;
        q.enqueue_mouse(buttons, dx, dy, wheel, pan);
        cvar.notify_one();
        Ok(())
    }

    /// Enqueues a keyboard edge asynchronously. Returns `Ok(false)` immediately
    /// without touching the pipe when the usage is outside the bridge's
    /// advertised range (e.g. modifiers `0xE0..0xE7` or `> 0x65` on a standard
    /// 6KRO single-key bridge), allowing clean fallback to OS `SendInput`.
    pub fn send_key(
        &mut self,
        usage: u8,
        down: bool,
        modifiers: u8,
        keys: [u8; 6],
    ) -> io::Result<bool> {
        if !self.supports_keyboard {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "External input pipe does not advertise keyboard support",
            ));
        }
        if usage == 0 {
            return Ok(false);
        }
        if usage >= 0xE0 {
            if !self.supports_modifiers {
                return Ok(false);
            }
        } else if usage > self.max_keyboard_usage {
            return Ok(false);
        }

        let (lock, cvar) = &*self.shared;
        let mut q = lock.lock().unwrap();
        Self::check_failed(&q)?;
        q.enqueue_key(usage, down, modifiers, keys);
        cvar.notify_one();
        Ok(true)
    }

    pub fn release(&mut self) -> io::Result<()> {
        let (lock, cvar) = &*self.shared;
        let mut q = lock.lock().unwrap();
        Self::check_failed(&q)?;
        q.enqueue_release();
        cvar.notify_one();
        Ok(())
    }
}

impl Drop for ExternalInputPipe {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.shared;
            let mut q = lock.lock().unwrap();
            if !q.failed {
                q.enqueue_release();
            }
            q.closed = true;
            cvar.notify_one();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_local_pipe_paths_strictly() {
        assert_eq!(
            sanitize_local_pipe_path(r"\\.\pipe\my-input-bridge"),
            Some(r"\\.\pipe\my-input-bridge".to_owned())
        );
        assert_eq!(
            sanitize_local_pipe_path("uuyc-inputbridge"),
            Some(r"\\.\pipe\uuyc-inputbridge".to_owned())
        );
        assert!(sanitize_local_pipe_path("").is_none());
        assert!(sanitize_local_pipe_path(r"\\remotehost\pipe\evil").is_none());
        assert!(sanitize_local_pipe_path(r"\\.\pipe\..\escape").is_none());
        assert!(sanitize_local_pipe_path(r"C:\temp\file").is_none());
    }

    #[test]
    fn coalesces_pure_motion_and_preserves_button_edge_ordering() {
        let mut q = PipeQueue::default();

        // Multiple pure motion deltas coalesce into a single packet.
        q.enqueue_mouse(0, 10, -4, 0, 0);
        q.enqueue_mouse(0, 5, -6, 1, 0);
        q.enqueue_mouse(0, -2, 3, 0, 2);

        // Button press flushes accumulated motion under buttons=0 first, then pushes edge.
        q.enqueue_mouse(1, 0, 0, 0, 0);

        // Drag deltas while button=1 is held coalesce together.
        q.enqueue_mouse(1, 7, 8, 0, 0);
        q.enqueue_mouse(1, 3, 2, 0, 0);

        // Button release flushes drag motion under buttons=1, then pushes buttons=0 edge.
        q.enqueue_mouse(0, 0, 0, 0, 0);

        assert_eq!(
            q.pop_next(),
            Some(PipeOp::Mouse {
                buttons: 0,
                dx: 13,
                dy: -7,
                wheel: 1,
                pan: 2,
            })
        );
        assert_eq!(
            q.pop_next(),
            Some(PipeOp::Mouse {
                buttons: 1,
                dx: 0,
                dy: 0,
                wheel: 0,
                pan: 0,
            })
        );
        assert_eq!(
            q.pop_next(),
            Some(PipeOp::Mouse {
                buttons: 1,
                dx: 10,
                dy: 10,
                wheel: 0,
                pan: 0,
            })
        );
        assert_eq!(
            q.pop_next(),
            Some(PipeOp::Mouse {
                buttons: 0,
                dx: 0,
                dy: 0,
                wheel: 0,
                pan: 0,
            })
        );
        assert_eq!(q.pop_next(), None);
    }

    #[test]
    fn release_discards_stale_pending_motion() {
        let mut q = PipeQueue::default();
        q.enqueue_mouse(0, 40, 25, 0, 0);
        q.enqueue_release();
        assert_eq!(q.pop_next(), Some(PipeOp::Release));
        assert_eq!(q.pop_next(), None);
    }
}
