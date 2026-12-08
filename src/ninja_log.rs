// Copyright (C) 2026 The bkToolbox Project
// SPDX-License-Identifier: Apache-2.0

//! Ninja log v5 compatibility writer and reader.
//!
//! Writing `.ninja_log` alongside `.n2_db` keeps soong_ui's heartbeat/stuckness
//! checker, uni's module duration history, and `-o usesninjalogasweightlist=yes`
//! working seamlessly when n2 is the build executor.

use crate::canon::canon_path;
use crate::hash::BuildHash;
use rustc_hash::FxHashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const NINJA_LOG_HEADER: &str = "# ninja log v5\n";

pub struct NinjaLogWriter {
    path: PathBuf,
    writer: BufWriter<File>,
    build_start: Instant,
}

impl NinjaLogWriter {
    pub fn open(path: PathBuf, build_start: Instant) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
        let len = file.seek(SeekFrom::End(0))?;
        let mut writer = BufWriter::new(file);
        if len == 0 {
            writer.write_all(NINJA_LOG_HEADER.as_bytes())?;
            writer.flush()?;
        }
        Ok(NinjaLogWriter {
            path,
            writer,
            build_start,
        })
    }

    pub fn record_outputs(
        &mut self,
        outputs: &[&str],
        span: (Instant, Instant),
        mtimes: &[Option<SystemTime>],
        hash: BuildHash,
    ) -> std::io::Result<()> {
        if outputs.is_empty() {
            return Ok(());
        }
        let start_ms = span.0.saturating_duration_since(self.build_start).as_millis() as u64;
        let end_ms = span
            .1
            .saturating_duration_since(self.build_start)
            .as_millis()
            .max(start_ms as u128) as u64;
        for (idx, output) in outputs.iter().enumerate() {
            let mtime_ns = mtimes
                .get(idx)
                .copied()
                .flatten()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0);
            writeln!(
                self.writer,
                "{}\t{}\t{}\t{}\t{:016x}",
                start_ms, end_ms, mtime_ns, output, hash.0
            )?;
        }
        // Flush immediately because run.rs intentionally calls std::mem::forget(work).
        self.writer.flush()
    }

    #[allow(dead_code)]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Reads the latest observed duration (in milliseconds) per canonical output path
/// from a Ninja v5 log file. Missing or malformed files return an empty map.
pub fn read_durations_ms(path: &Path) -> FxHashMap<String, u64> {
    let mut durations = FxHashMap::default();
    let file = match File::open(path) {
        Ok(file) => file,
        Err(_) => return durations,
    };
    let mut reader = BufReader::new(file);
    let mut header = String::new();
    if reader.read_line(&mut header).is_err() || !header.starts_with("# ninja log v") {
        return durations;
    }
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        let mut fields = trimmed.splitn(5, '\t');
        let (Some(start_s), Some(end_s), Some(_mtime), Some(output), Some(_hash)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            continue;
        };
        if output.is_empty() {
            continue;
        }
        let (Ok(start), Ok(end)) = (start_s.parse::<u64>(), end_s.parse::<u64>()) else {
            continue;
        };
        let duration = end.saturating_sub(start).max(1);
        durations.insert(canon_path(output), duration);
    }
    durations
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn round_trip_ninja_log_v5() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".ninja_log");
        let t0 = Instant::now();
        let mut writer = NinjaLogWriter::open(path.clone(), t0).unwrap();
        let t1 = t0 + Duration::from_millis(25);
        let t2 = t0 + Duration::from_millis(175);
        writer
            .record_outputs(
                &["out/a.o", "out/b.o"],
                (t1, t2),
                &[Some(SystemTime::now()), None],
                BuildHash(0xdeadbeef),
            )
            .unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.starts_with("# ninja log v5\n"));
        let durations = read_durations_ms(&path);
        assert_eq!(durations.get("out/a.o"), Some(&150));
        assert_eq!(durations.get("out/b.o"), Some(&150));
    }
}
