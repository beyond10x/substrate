//! One log ring per workload (ADR 0056 decision 9): every run's stdout and stderr, in memory,
//! at most [`MAX_WORKLOAD_LOG_BYTES`] of line text, each line cut at
//! [`MAX_WORKLOAD_LOG_LINE_BYTES`]. It survives the runs of its workload and ends with the record.
//!
//! The host-process log (`host_process/log.rs`) is a file beside a record that outlives its
//! daemon; a workload's ring does not need to, because a daemon restart ends every run. It is a
//! copy of that mechanism's bounds, not of its file.

use std::collections::VecDeque;

pub use substrate_wire::{MAX_WORKLOAD_LOG_BYTES, MAX_WORKLOAD_LOG_LINE_BYTES};
use substrate_wire::{WorkloadLogLine, WorkloadLogStream};

/// One kept line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    stream: WorkloadLogStream,
    run: u64,
    bytes: Vec<u8>,
    truncated: bool,
}

/// The ring of one workload.
#[derive(Debug)]
pub(crate) struct WorkloadLog {
    lines: VecDeque<Line>,
    /// The bytes of every kept line.
    kept: u64,
    /// The bytes the ring dropped from its front to stay within its bound.
    discarded: u64,
    capacity: u64,
}

impl Default for WorkloadLog {
    fn default() -> Self {
        Self::with_capacity(MAX_WORKLOAD_LOG_BYTES)
    }
}

impl WorkloadLog {
    pub(crate) fn with_capacity(capacity: u64) -> Self {
        Self {
            lines: VecDeque::new(),
            kept: 0,
            discarded: 0,
            capacity,
        }
    }

    /// Appends one line, without its newline, cut at [`MAX_WORKLOAD_LOG_LINE_BYTES`]; drops the
    /// oldest lines until the ring holds at most its capacity.
    pub(crate) fn push(&mut self, stream: WorkloadLogStream, run: u64, line: &[u8]) {
        let truncated = line.len() > MAX_WORKLOAD_LOG_LINE_BYTES;
        let bytes = line[..line.len().min(MAX_WORKLOAD_LOG_LINE_BYTES)].to_vec();
        self.kept = self.kept.saturating_add(bytes.len() as u64);
        self.lines.push_back(Line {
            stream,
            run,
            bytes,
            truncated,
        });
        while self.kept > self.capacity {
            let Some(oldest) = self.lines.pop_front() else {
                break;
            };
            let length = oldest.bytes.len() as u64;
            self.kept = self.kept.saturating_sub(length);
            self.discarded = self.discarded.saturating_add(length);
        }
    }

    /// The bytes the ring holds.
    #[cfg(test)]
    pub(crate) const fn kept_bytes(&self) -> u64 {
        self.kept
    }

    /// The newest lines whose text is at most `max_bytes` together, oldest first, and the bytes
    /// the ring and this read left out.
    pub(crate) fn read(&self, max_bytes: u64) -> (Vec<WorkloadLogLine>, u64) {
        let mut taken = Vec::new();
        let mut used = 0_u64;
        for line in self.lines.iter().rev() {
            let length = line.bytes.len() as u64;
            if used.saturating_add(length) > max_bytes {
                break;
            }
            used += length;
            taken.push(WorkloadLogLine {
                stream: line.stream,
                run: line.run,
                text: String::from_utf8_lossy(&line.bytes).into_owned(),
                truncated: line.truncated,
            });
        }
        taken.reverse();
        let left = self
            .discarded
            .saturating_add(self.kept.saturating_sub(used));
        (taken, left)
    }
}
