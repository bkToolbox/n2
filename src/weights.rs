// Copyright (C) 2026 The bkToolbox Project
// SPDX-License-Identifier: Apache-2.0

//! Critical-path weight loading and propagation for priority build scheduling.

use crate::canon::canon_path;
use crate::densemap::DenseMap;
use crate::graph::{BuildId, Graph};
use crate::ninja_log;
use rustc_hash::FxHashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WeightSource {
    #[default]
    None,
    File(PathBuf),
    NinjaLog,
}

/// Loads a Soong/Ninja CSV weight list (`<output_path>,<weight>`).
/// Returns an empty map for `/dev/null` or unreadable/empty files.
pub fn load_weight_list(path: &Path) -> FxHashMap<String, u64> {
    let mut weights = FxHashMap::default();
    let file = match File::open(path) {
        Ok(file) => file,
        Err(_) => return weights,
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((output, raw_weight)) = trimmed.rsplit_once(',') else {
            continue;
        };
        let output = output.trim();
        if output.is_empty() {
            continue;
        }
        let weight = match raw_weight.trim().parse::<u64>() {
            Ok(w) => w,
            Err(_) => match raw_weight.trim().parse::<f64>() {
                Ok(w) if w.is_finite() && w >= 0.0 => w.round() as u64,
                _ => continue,
            },
        };
        weights.insert(canon_path(output), weight);
    }
    weights
}

/// Loads raw per-output weights according to `source`.
pub fn load_weights(source: &WeightSource, ninja_log_path: &Path) -> FxHashMap<String, u64> {
    match source {
        WeightSource::None => FxHashMap::default(),
        WeightSource::File(path) => load_weight_list(path),
        WeightSource::NinjaLog => ninja_log::read_durations_ms(ninja_log_path),
    }
}

/// Computes bottom-up critical-path weights for all wanted builds in `graph`.
///
/// For each wanted build `b`:
///   `critical_weight(b) = self_weight(b) + max(critical_weight(dep))`
/// where `dep` ranges over wanted builds that consume any output of `b`.
/// Uses an explicit stack to avoid deep recursion on large AOSP graphs.
pub fn compute_critical_weights(
    graph: &Graph,
    raw_weights: &FxHashMap<String, u64>,
    is_wanted: impl Fn(BuildId) -> bool,
) -> DenseMap<BuildId, u64> {
    let size = graph.builds.next_id();
    let mut critical = DenseMap::new_sized(size, 0u64);
    if raw_weights.is_empty() {
        return critical;
    }

    // 0 = unvisited, 1 = visiting (cycle guard), 2 = computed.
    let mut state = DenseMap::new_sized(size, 0u8);
    let mut self_weights = DenseMap::new_sized(size, 0u64);

    let mut roots = Vec::new();
    for (id, build) in graph.builds.iter() {
        if !is_wanted(id) {
            continue;
        }
        let mut w = 0u64;
        for out in build.outs() {
            if let Some(&ow) = raw_weights.get(out.name.as_str()) {
                w = w.max(ow);
            }
        }
        if w == 0 && build.get_cmdline().is_some() {
            w = 1;
        }
        self_weights[id] = w;
        roots.push(id);
    }

    let mut stack: Vec<(BuildId, bool)> = Vec::new();
    for start in roots {
        if state[start] != 0 {
            continue;
        }
        stack.push((start, false));
        while let Some((id, expanded)) = stack.pop() {
            if expanded {
                let mut best_dep = 0u64;
                for out in graph.builds[id].outs() {
                    for &dep_id in out.dependents.iter() {
                        if is_wanted(dep_id) && state[dep_id] == 2 {
                            best_dep = best_dep.max(critical[dep_id]);
                        }
                    }
                }
                critical[id] = self_weights[id].saturating_add(best_dep);
                state[id] = 2;
                continue;
            }
            if state[id] != 0 {
                continue;
            }
            state[id] = 1;
            stack.push((id, true));
            for out in graph.builds[id].outs() {
                for &dep_id in out.dependents.iter() {
                    if is_wanted(dep_id) && state[dep_id] == 0 {
                        stack.push((dep_id, false));
                    }
                }
            }
        }
    }

    critical
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_csv_weights_including_floats_and_comments() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".ninja_weight_list");
        std::fs::write(
            &file,
            "# comment\nweighted,100\nout/a/b.jar, 250.6\nbadline\nempty,\n",
        )
        .unwrap();
        let map = load_weight_list(&file);
        assert_eq!(map.get("weighted"), Some(&100));
        assert_eq!(map.get("out/a/b.jar"), Some(&251));
        assert_eq!(map.len(), 2);
    }
}
