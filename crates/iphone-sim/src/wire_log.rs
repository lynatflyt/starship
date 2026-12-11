//! Thread-safe ring buffer recording live wire-protocol frames for the iPhone Bench GUI.

use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
};

const MAX_EVENTS: usize = 250;

#[derive(Clone, Debug, Serialize)]
pub struct WireEvent {
    pub id: u64,
    pub time_secs: f64,
    pub protocol: String,
    pub direction: String,
    pub summary: String,
    pub payload: String,
    pub size: usize,
}

struct WireLogInner {
    started_at: Instant,
    next_id: u64,
    revision: u64,
    events: VecDeque<WireEvent>,
}

#[derive(Clone)]
pub struct WireLog {
    inner: Arc<Mutex<WireLogInner>>,
}

impl Default for WireLog {
    fn default() -> Self {
        Self::new()
    }
}

impl WireLog {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(WireLogInner {
                started_at: Instant::now(),
                next_id: 1,
                revision: 0,
                events: VecDeque::with_capacity(MAX_EVENTS),
            })),
        }
    }

    pub fn push(
        &self,
        protocol: &str,
        direction: &str,
        summary: impl Into<String>,
        payload: impl Into<String>,
        size: usize,
    ) {
        let mut g = self.inner.lock().unwrap();
        let id = g.next_id;
        g.next_id += 1;
        g.revision += 1;
        let time_secs = g.started_at.elapsed().as_secs_f64();
        if g.events.len() >= MAX_EVENTS {
            g.events.pop_front();
        }
        g.events.push_back(WireEvent {
            id,
            time_secs,
            protocol: protocol.to_owned(),
            direction: direction.to_owned(),
            summary: summary.into(),
            payload: payload.into(),
            size,
        });
    }

    pub fn snapshot(&self) -> (u64, Vec<WireEvent>) {
        let g = self.inner.lock().unwrap();
        (g.revision, g.events.iter().cloned().collect())
    }
}

pub fn format_hex(bytes: &[u8]) -> String {
    let mut out = String::new();
    for (i, chunk) in bytes.chunks(16).enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&format!("{:04X}  ", i * 16));
        for (j, b) in chunk.iter().enumerate() {
            out.push_str(&format!("{b:02X} "));
            if j == 7 {
                out.push(' ');
            }
        }
        let pad = 16 - chunk.len();
        for _ in 0..pad {
            out.push_str("   ");
        }
        if chunk.len() <= 8 {
            out.push(' ');
        }
        out.push(' ');
        for &b in chunk {
            let ch = if (0x20..=0x7e).contains(&b) {
                b as char
            } else {
                '.'
            };
            out.push(ch);
        }
    }
    out
}
