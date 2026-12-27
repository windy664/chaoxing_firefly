//! Upstream response shape diagnostics, kept in the same form as the reference
//! gateway. Only logged, never sent to clients.

use std::cell::RefCell;

const HEAD_MAX: usize = 512;

#[derive(Clone, Debug, Default)]
pub struct UpDiag {
    pub active: bool,
    pub status: i64,
    pub content_type: String,
    pub bytes: usize,
    pub events: usize,
    pub head: Vec<u8>,
    pub head_truncated: bool,
}

impl UpDiag {
    pub fn head_text(&self) -> String {
        String::from_utf8_lossy(&self.head).into_owned()
    }

    pub fn shape(&self) -> String {
        format!(
            "HTTP {} / {} bytes / {} events / content-type={}",
            self.status,
            self.bytes,
            self.events,
            if self.content_type.is_empty() {
                "(empty)"
            } else {
                &self.content_type
            }
        )
    }
}

thread_local! {
    static DIAG: RefCell<UpDiag> = RefCell::new(UpDiag::default());
}

pub fn begin(status: i64, content_type: &str) {
    DIAG.with(|d| {
        let mut d = d.borrow_mut();
        *d = UpDiag {
            active: true,
            status,
            content_type: content_type.to_owned(),
            ..UpDiag::default()
        };
    });
}

pub fn note_bytes(chunk: &[u8]) {
    DIAG.with(|d| {
        let mut d = d.borrow_mut();
        d.bytes += chunk.len();
        if d.head.len() < HEAD_MAX {
            let room = HEAD_MAX - d.head.len();
            d.head.extend_from_slice(&chunk[..chunk.len().min(room)]);
            if chunk.len() > room {
                d.head_truncated = true;
            }
        } else if !chunk.is_empty() {
            d.head_truncated = true;
        }
    });
}

pub fn note_event() {
    DIAG.with(|d| d.borrow_mut().events += 1);
}

pub fn snapshot() -> UpDiag {
    DIAG.with(|d| d.borrow().clone())
}
