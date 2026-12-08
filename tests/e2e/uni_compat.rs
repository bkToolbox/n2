// Copyright (C) 2026 The bkToolbox Project
// SPDX-License-Identifier: Apache-2.0

use crate::e2e::*;
use std::time::{Duration, Instant};

#[test]
fn help_and_debug_list_advertise_uni_interfaces() -> anyhow::Result<()> {
    let help = n2_command(vec!["--help"]).output()?;
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_text.contains("--parallelism-file"),
        "missing --parallelism-file in --help:\n{}",
        help_text
    );
    assert!(
        help_text.contains("--load-average"),
        "missing --load-average in --help:\n{}",
        help_text
    );

    let dlist = n2_command(vec!["-d", "list"]).output()?;
    let dlist_text = String::from_utf8_lossy(&dlist.stdout);
    assert!(
        dlist_text.contains("assumeexisting")
            && dlist_text.contains("except API validation outputs"),
        "missing API-safe assumeexisting in -d list:\n{}",
        dlist_text
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn runtime_parallelism_file_controls_admission() -> anyhow::Result<()> {
    let space = TestSpace::new()?;
    let control_file = space.dir.path().join("jobs");
    std::fs::write(&control_file, "3\n")?;

    let mut build = String::from(
        "rule wait\n  command = touch $out.started; while [ ! -f $out.release ]; do sleep 0.02; done; touch $out\n",
    );
    for i in 0..6 {
        build.push_str(&format!("build job{}: wait\n", i));
    }
    space.write("build.ninja", &build)?;

    let mut child = n2_command(vec![
        "-j4",
        "--parallelism-file",
        control_file.to_str().unwrap(),
    ])
    .current_dir(space.dir.path())
    .spawn()?;

    let started = || -> Vec<usize> {
        (0..6)
            .filter(|i| space.dir.path().join(format!("job{}.started", i)).exists())
            .collect()
    };
    let wait_count = |want: usize| -> Vec<usize> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let s = started();
            if s.len() == want {
                return s;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("started = {:?}, want {}", started(), want);
    };
    let release = |job: usize| {
        std::fs::write(space.dir.path().join(format!("job{}.release", job)), b"").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if space.dir.path().join(format!("job{}", job)).exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("job{} did not finish", job);
    };

    // Initial limit from file is 3, below -j4 ceiling.
    let initial = wait_count(3);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(started().len(), 3);

    // Lower to 1: keep running tasks, admit no replacement after 1 finishes.
    std::fs::write(&control_file, "1\n")?;
    std::thread::sleep(Duration::from_millis(100));
    release(initial[0]);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(started().len(), 3);

    // Value above ceiling (5 > 4) retains last valid limit (1).
    std::fs::write(&control_file, "5\n")?;
    release(initial[1]);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(started().len(), 3);

    // Missing file retains last valid limit (1); once running drops to 0, 1 new job starts.
    std::fs::remove_file(&control_file)?;
    release(initial[2]);
    wait_count(4);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(started().len(), 4);

    // Raising limit to 2 admits another job without waiting for the running job to finish.
    std::fs::write(&control_file, "2\n")?;
    wait_count(5);

    for job in 0..6 {
        let _ = std::fs::write(space.dir.path().join(format!("job{}.release", job)), b"");
    }
    let status = child.wait()?;
    assert!(status.success(), "n2 exited with {:?}", status);
    Ok(())
}

#[cfg(unix)]
#[test]
fn assume_existing_trusts_normal_outputs_but_rebuilds_api_outputs() -> anyhow::Result<()> {
    let space = TestSpace::new()?;
    space.write(
        "build.ninja",
        "rule generate\n  command = cp input output && printf 'run\\n' >> marker\n\
         build output: generate input\n\
         rule generate_api\n  command = cp input $out && printf 'api\\n' >> api-marker\n\
         build out/soong/.intermediates/frameworks/base/api/stubs/generated_api.txt: generate_api input\n",
    )?;
    space.write("input", "input")?;
    space.write("output", "existing")?;

    // Normal build does not trust unlogged outputs.
    space.run_expect(&mut n2_command(vec!["output"]))?;
    assert!(space.dir.path().join("marker").exists());

    // Delete log and marker, make output newer than input, then run with -d assumeexisting.
    let _ = space.delete(".ninja_log");
    let _ = space.delete(".n2_db");
    space.delete("marker")?;
    space.sub_mtime("input", Duration::from_secs(5))?;
    space.run_expect(&mut n2_command(vec!["-d", "assumeexisting", "output"]))?;
    assert!(
        !space.dir.path().join("marker").exists(),
        "assumeexisting rebuilt an existing newer output"
    );

    // Touch input newer than output -> must rebuild.
    space.sub_mtime("output", Duration::from_secs(10))?;
    space.run_expect(&mut n2_command(vec!["-d", "assumeexisting", "output"]))?;
    assert!(
        space.dir.path().join("marker").exists(),
        "assumeexisting ignored a newer input"
    );

    // API validation output under /.intermediates/ must rebuild even when newer than input.
    let api_path = space
        .dir
        .path()
        .join("out/soong/.intermediates/frameworks/base/api/stubs/generated_api.txt");
    std::fs::create_dir_all(api_path.parent().unwrap())?;
    std::fs::write(&api_path, "stale")?;
    space.sub_mtime("input", Duration::from_secs(20))?;
    space.run_expect(&mut n2_command(vec![
        "-d",
        "assumeexisting",
        "out/soong/.intermediates/frameworks/base/api/stubs/generated_api.txt",
    ]))?;
    assert!(
        space.dir.path().join("api-marker").exists(),
        "assumeexisting trusted an API output missing from the build db"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn critical_path_weight_list_prioritizes_heavy_chain() -> anyhow::Result<()> {
    let space = TestSpace::new()?;
    space.write(
        "build.ninja",
        "rule step\n  command = echo $out >> order.txt && touch $out\n\
         build light_leaf: step\n\
         build light_top: step light_leaf\n\
         build heavy_leaf: step\n\
         build heavy_top: step heavy_leaf\n\
         build all: phony light_top heavy_top\n",
    )?;
    space.write("weights.csv", "heavy_top,500\nlight_top,10\n")?;

    space.run_expect(&mut n2_command(vec![
        "-j1",
        "-o",
        "usesweightlist=weights.csv",
        "all",
    ]))?;

    let order = String::from_utf8(space.read("order.txt")?)?;
    let lines: Vec<&str> = order.lines().collect();
    assert_eq!(lines[0], "heavy_leaf", "expected heavy_leaf first, got {:?}", lines);
    assert_eq!(lines[1], "heavy_top", "expected heavy_top second, got {:?}", lines);
    Ok(())
}

#[cfg(unix)]
#[test]
fn ninja_options_frontend_file_and_ninja_log_compat() -> anyhow::Result<()> {
    let space = TestSpace::new()?;
    space.write(
        "build.ninja",
        "rule fail\n  command = false\n\
         rule succeed\n  command = touch $out\n\
         pool serial\n  depth = 1\n\
         rule pooled\n  command = touch $out\n  pool = serial\n\
         build fail: fail\n\
         build success: succeed\n\
         build pool1: pooled\n\
         build pool2: pooled\n\
         build group: phony success pool1 pool2\n\
         build weighted: succeed\n",
    )?;

    let out = space.run(&mut n2_command(vec![
        "-j2",
        "-k0",
        "-l999999",
        "-v",
        "-d",
        "keepdepfile",
        "-d",
        "keeprsp",
        "-d",
        "stats",
        "-o",
        "usesphonyoutputs=yes",
        "-w",
        "dupbuild=err",
        "-w",
        "missingdepfile=err",
        "-w",
        "missingoutfile=err",
        "fail",
        "group",
    ]))?;
    assert!(!out.status.success());
    assert_output_contains(&out, "touch success");
    for name in ["success", "pool1", "pool2"] {
        assert!(space.dir.path().join(name).exists(), "missing {}", name);
    }

    // Verify .ninja_log v5 was written.
    let log = String::from_utf8(space.read(".ninja_log")?)?;
    assert!(log.starts_with("# ninja log v5\n"));
    assert!(log.contains("\tsuccess\t"));

    // Verify --frontend_file (underscore alias) and usesweightlist / usesninjalogasweightlist.
    space.write("weights", "weighted,100\n")?;
    let frontend = space.dir.path().join("status.pb");
    space.run_expect(&mut n2_command(vec![
        "-j2",
        "--frontend_file",
        frontend.to_str().unwrap(),
        "-o",
        "usesweightlist=weights",
        "weighted",
    ]))?;
    assert!(std::fs::metadata(&frontend)?.len() > 0);

    // Verify truncated .n2_db tail recovers cleanly without losing earlier completed builds.
    let db_path = space.dir.path().join(".n2_db");
    let mut bytes = std::fs::read(&db_path)?;
    // Append an incomplete trailing build record (simulates SIGKILL mid-write).
    bytes.extend_from_slice(&[0x01, 0x80, 0x00, 0x00]);
    std::fs::write(&db_path, &bytes)?;
    let rerun = space.run_expect(&mut n2_command(vec![
        "-j2",
        "-o",
        "usesninjalogasweightlist=yes",
        "weighted",
    ]))?;
    assert_output_contains(&rerun, "n2: no work to do");
    Ok(())
}

#[cfg(unix)]
#[test]
fn android17_soong_rule_variables_parse_cleanly() -> anyhow::Result<()> {
    let space = TestSpace::new()?;
    space.write(
        "build.ninja",
        "rule cc\n\
         \x20\x20command = touch $out\n\
         \x20\x20remote_enabled = true\n\
         \x20\x20remote_platform_ref = default\n\
         \x20\x20remote_timeout = 20m\n\
         \x20\x20sandbox_disabled = true\n\
         build out.o: cc\n",
    )?;
    space.run_expect(&mut n2_command(vec!["out.o"]))?;
    assert!(space.dir.path().join("out.o").exists());
    Ok(())
}
