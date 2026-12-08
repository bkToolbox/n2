// Copyright (C) 2026 The bkToolbox Project
// SPDX-License-Identifier: Apache-2.0

//! Runtime admission control for dynamic parallelism adjustment and load throttling.

use std::path::{Path, PathBuf};

/// Controls how many concurrent build tasks may be started at any scheduling turn.
///
/// The command-line `-j` value establishes a hard ceiling. When `--parallelism-file`
/// is supplied, the file is re-read before starting new tasks; lowering the limit
/// never kills already-running tasks, and missing or malformed values retain the
/// last confirmed valid limit.
pub struct AdmissionController {
    ceiling: usize,
    current_limit: usize,
    parallelism_file: Option<PathBuf>,
    max_load_average: Option<f64>,
}

impl AdmissionController {
    pub fn new(
        ceiling: usize,
        parallelism_file: Option<PathBuf>,
        max_load_average: Option<f64>,
    ) -> Self {
        let ceiling = ceiling.max(1);
        let mut controller = AdmissionController {
            ceiling,
            current_limit: ceiling,
            parallelism_file,
            max_load_average: max_load_average.filter(|&v| v.is_finite() && v > 0.0),
        };
        controller.refresh();
        controller
    }

    pub fn ceiling(&self) -> usize {
        self.ceiling
    }

    pub fn has_dynamic_limit(&self) -> bool {
        self.parallelism_file.is_some() || self.max_load_average.is_some()
    }

    /// Re-reads the parallelism file if configured, returning the effective limit.
    pub fn refresh(&mut self) -> usize {
        if let Some(path) = self.parallelism_file.as_deref() {
            if let Some(parsed) = read_parallelism_limit(path, self.ceiling) {
                self.current_limit = parsed;
            }
        }
        self.current_limit
    }

    pub fn current_limit(&self) -> usize {
        self.current_limit
    }

    /// Returns whether another task may be admitted given the current number of
    /// running tasks.
    pub fn can_start_more(&mut self, running: usize) -> bool {
        let limit = self.refresh();
        if running >= limit {
            return false;
        }
        if running > 0 {
            if let Some(max_load) = self.max_load_average {
                if let Some(load) = read_system_load_average() {
                    if load >= max_load {
                        return false;
                    }
                }
            }
        }
        true
    }
}

fn read_parallelism_limit(path: &Path, ceiling: usize) -> Option<usize> {
    let contents = std::fs::read_to_string(path).ok()?;
    let value = contents.trim().parse::<usize>().ok()?;
    if value >= 1 && value <= ceiling {
        Some(value)
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn read_system_load_average() -> Option<f64> {
    let contents = std::fs::read_to_string("/proc/loadavg").ok()?;
    contents.split_whitespace().next()?.parse::<f64>().ok()
}

#[cfg(all(unix, not(target_os = "linux")))]
fn read_system_load_average() -> Option<f64> {
    let mut loads = [0.0f64; 1];
    let count = unsafe { libc::getloadavg(loads.as_mut_ptr(), 1) };
    if count >= 1 {
        Some(loads[0])
    } else {
        None
    }
}

#[cfg(not(unix))]
fn read_system_load_average() -> Option<f64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallelism_file_tracks_valid_updates_and_preserves_last_on_errors() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("jobs");
        std::fs::write(&file, "3\n").unwrap();

        let mut controller = AdmissionController::new(4, Some(file.clone()), None);
        assert_eq!(controller.current_limit(), 3);
        assert!(controller.can_start_more(2));
        assert!(!controller.can_start_more(3));

        // Lower limit below running tasks: preserves running tasks, denies new ones.
        std::fs::write(&file, "1\n").unwrap();
        assert!(!controller.can_start_more(2));
        assert!(!controller.can_start_more(1));
        assert!(controller.can_start_more(0));
        assert_eq!(controller.current_limit(), 1);

        // Above ceiling or invalid contents must keep the last confirmed valid limit.
        std::fs::write(&file, "5\n").unwrap();
        assert_eq!(controller.refresh(), 1);
        std::fs::write(&file, "0\n").unwrap();
        assert_eq!(controller.refresh(), 1);
        std::fs::write(&file, "not-a-number\n").unwrap();
        assert_eq!(controller.refresh(), 1);

        // Removed file must keep the last confirmed valid limit.
        std::fs::remove_file(&file).unwrap();
        assert_eq!(controller.refresh(), 1);

        // Restoring a valid file raises the limit up to ceiling.
        std::fs::write(&file, "4\n").unwrap();
        assert_eq!(controller.refresh(), 4);
        assert!(controller.can_start_more(3));
        assert!(!controller.can_start_more(4));
    }

    #[test]
    fn load_average_never_starves_when_idle() {
        let mut controller = AdmissionController::new(4, None, Some(0.00001));
        assert!(controller.can_start_more(0));
    }
}
