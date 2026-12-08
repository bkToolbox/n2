//! The run module is the top-level logic for the n2 command line interface.
//! It handles parsing command line arguments and starting n2.

use crate::{
    load,
    progress::{DumbConsoleProgress, FancyConsoleProgress, FrontendProtoProgress, Progress},
    terminal, tools, trace, weights, work,
};
use anyhow::anyhow;
use argh::FromArgs;
use log::debug;
use std::{
    convert::TryInto,
    path::{Path, PathBuf},
    time::Instant,
};

fn build(
    options: work::Options,
    build_filename: String,
    targets: Vec<String>,
    verbose: bool,
    frontend_file_path: Option<String>,
    build_start: Instant,
) -> anyhow::Result<Option<usize>> {
    let mut frontend_file;
    let (mut dumb_console, mut fancy_console, mut frontend_file_progess);
    let progress: &mut dyn Progress = if let Some(file) = frontend_file_path {
        frontend_file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .open(file)?;
        frontend_file_progess = FrontendProtoProgress::new(&mut frontend_file)?;
        &mut frontend_file_progess
    } else if terminal::use_fancy() {
        fancy_console = FancyConsoleProgress::new(verbose);
        &mut fancy_console
    } else {
        dumb_console = DumbConsoleProgress::new(verbose);
        &mut dumb_console
    };

    progress.build_started(options.parallelism.try_into().unwrap());

    let load_start = Instant::now();
    let mut state = trace::scope("load::read", || load::read(&build_filename))?;
    let load_elapsed = load_start.elapsed();
    let mut work = work::Work::new(
        state.graph,
        state.hashes,
        state.db,
        &options,
        progress,
        state.pools,
        state.builddir,
        build_start,
    );

    let mut tasks_finished = 0;

    // Attempt to rebuild build.ninja.
    let mut build_file_target = work.lookup(&build_filename);
    if let Some(target) = build_file_target.clone() {
        work.want_file(target)?;
        match trace::scope("work.run", || work.run())? {
            None => return Ok(None),
            Some(0) => {
                // build.ninja already up to date.
                // TODO: this logic is not right in the case where a build has
                // a step that doesn't touch build.ninja.  We should instead
                // verify the specific FileId was updated.
            }
            Some(n) => {
                // Regenerated build.ninja; start over.
                tasks_finished = n;
                state = trace::scope("load::read", || load::read(&build_filename))?;
                work = work::Work::new(
                    state.graph,
                    state.hashes,
                    state.db,
                    &options,
                    progress,
                    state.pools,
                    state.builddir,
                    build_start,
                );
                build_file_target = work.lookup(&build_filename);
            }
        }
    }

    if !targets.is_empty() {
        for name in &targets {
            let target = work
                .lookup(name)
                .ok_or_else(|| anyhow::anyhow!("unknown path requested: {:?}", name))?;
            if let Some(build_file_target) = build_file_target.as_ref() {
                if std::ptr::eq(build_file_target.as_ref(), target.as_ref()) {
                    // Already built above.
                    continue;
                }
            }
            work.want_file(target)?;
        }
    } else if !state.default.is_empty() {
        for target in state.default {
            work.want_file(target)?;
        }
    } else {
        work.want_every_file(build_file_target)?;
    }

    let exec_start = Instant::now();
    let tasks = trace::scope("work.run", || work.run())?;
    let exec_elapsed = exec_start.elapsed();

    if options.print_stats {
        let total = tasks.map(|n| n + tasks_finished).unwrap_or(tasks_finished);
        work.progress.log(&format!(
            "stats: load={:.3}s exec={:.3}s tasks={}",
            load_elapsed.as_secs_f64(),
            exec_elapsed.as_secs_f64(),
            total
        ));
    }

    // Important! Deallocating all the builds and files stored in the work
    // object actually takes a considerable amount of time (>1 second on an
    // AOSP build), so instead, leak the memory. This means that none of the
    // Drop implementations will be called for work or anything inside of it,
    // so we need to be sure to we don't put anything important in the Drop
    // implementations. std::mem::forget used to be an unsafe api, and should
    // be treated as such.
    std::mem::forget(work);

    progress.build_finished();

    debug!("finished build()");
    // Include any tasks from initial build in final count of steps.
    Ok(tasks.map(|n| n + tasks_finished))
}

fn default_parallelism() -> anyhow::Result<usize> {
    // Ninja uses available processors + a constant, but I don't think the
    // difference matters too much.
    let par = std::thread::available_parallelism()?;
    Ok(usize::from(par))
}

#[derive(argh::FromArgs)] // this struct generates the flags and --help output
/// n2, a ninja compatible build system
struct Args {
    /// chdir before running
    #[argh(option, short = 'C')]
    chdir: Option<String>,

    /// input build file [default=build.ninja]
    #[argh(option, short = 'f', default = "\"build.ninja\".into()")]
    build_file: String,

    /// debugging tools (may be repeated; use -d list)
    #[argh(option, short = 'd')]
    debug: Vec<String>,

    /// warning flags (may be repeated; use -w list)
    #[argh(option, short = 'w')]
    warnings: Vec<String>,

    /// extra build options (may be repeated; e.g. usesweightlist=FILE)
    #[argh(option, short = 'o')]
    build_options: Vec<String>,

    /// subcommands
    #[argh(option, short = 't')]
    tool: Option<String>,

    /// parallelism [default uses system thread count]
    #[argh(option, short = 'j')]
    parallelism: Option<usize>,

    /// path to a file polled dynamically for admission parallelism (1..-j)
    #[argh(option, long = "parallelism-file")]
    parallelism_file: Option<String>,

    /// do not start new jobs if the 1-minute load average is at least N
    #[argh(option, short = 'l', long = "load-average")]
    load_average: Option<f64>,

    /// write serialized build output to FILE
    #[argh(option, long = "frontend-file")]
    frontend_file: Option<String>,

    /// keep going until at least N failures (0 means infinity) [default=1]
    #[argh(option, short = 'k', default = "1")]
    keep_going: usize,

    /// print version (required by cmake)
    #[argh(switch, hidden_help)]
    version: bool,

    /// compdb flag (required by meson)
    #[allow(dead_code)]
    #[argh(switch, short = 'x', hidden_help)]
    expand_rspfile: bool,

    /// print executed command lines
    #[argh(switch, short = 'v')]
    verbose: bool,

    /// targets to build
    #[argh(positional)]
    targets: Vec<String>,
}

/// Normalizes Ninja-style CLI arguments (such as attached short options `-j4`,
/// `-k0`, `-l12.5`, `-fbuild.ninja` and `--frontend_file`) before handing them
/// to `argh`.
fn normalize_cli_args(raw: &[String]) -> Vec<String> {
    let mut normalized = Vec::with_capacity(raw.len());
    let mut after_double_dash = false;
    for arg in raw {
        if after_double_dash {
            normalized.push(arg.clone());
            continue;
        }
        if arg == "--" {
            after_double_dash = true;
            normalized.push(arg.clone());
            continue;
        }
        if arg == "--frontend_file" {
            normalized.push("--frontend-file".to_owned());
            continue;
        }
        if let Some(val) = arg.strip_prefix("--frontend_file=") {
            normalized.push("--frontend-file".to_owned());
            normalized.push(val.to_owned());
            continue;
        }
        if let Some(val) = arg.strip_prefix("--parallelism_file=") {
            normalized.push("--parallelism-file".to_owned());
            normalized.push(val.to_owned());
            continue;
        }
        if arg == "--parallelism_file" {
            normalized.push("--parallelism-file".to_owned());
            continue;
        }
        // Split attached short option values like `-j4`, `-k0`, `-l999999`, `-dexplain`.
        let bytes = arg.as_bytes();
        if bytes.len() > 2 && bytes[0] == b'-' && bytes[1] != b'-' {
            match bytes[1] as char {
                'C' | 'f' | 'd' | 'w' | 'o' | 't' | 'j' | 'l' | 'k' => {
                    normalized.push(arg[..2].to_owned());
                    normalized.push(arg[2..].to_owned());
                    continue;
                }
                _ => {}
            }
        }
        normalized.push(arg.clone());
    }
    normalized
}

fn parse_args_from_env() -> Args {
    let all: Vec<String> = std::env::args().collect();
    let program = all.first().map(String::as_str).unwrap_or("n2");
    let normalized = normalize_cli_args(all.get(1..).unwrap_or(&[]));
    let refs: Vec<&str> = normalized.iter().map(String::as_str).collect();
    Args::from_args(&[program], &refs).unwrap_or_else(|early_exit| {
        if early_exit.status.is_ok() {
            print!("{}", early_exit.output);
            std::process::exit(0);
        } else {
            eprint!("{}", early_exit.output);
            std::process::exit(1);
        }
    })
}

fn run_impl(build_start: Instant) -> anyhow::Result<u8> {
    let mut fake_ninja_compat = Path::new(&std::env::args().next().unwrap())
        .file_name()
        .unwrap()
        == std::ffi::OsStr::new(&format!("ninja{}", std::env::consts::EXE_SUFFIX));

    let args = parse_args_from_env();

    let mut options = work::Options {
        parallelism: match args.parallelism {
            Some(p) => p.max(1),
            None => default_parallelism()?,
        },
        parallelism_file: args.parallelism_file.map(PathBuf::from),
        load_average: args.load_average,
        failures_left: Some(args.keep_going).filter(|&n| n > 0),
        explain: false,
        adopt: false,
        assume_existing: false,
        missing_outfile_err: true,
        preremove_outputs: false,
        print_stats: false,
        weights: weights::WeightSource::None,
    };

    if let Some(dir) = args.chdir {
        let dir = Path::new(&dir);
        std::env::set_current_dir(dir).map_err(|err| anyhow!("chdir {:?}: {}", dir, err))?;
    }

    for debug in &args.debug {
        match debug.as_str() {
            "ninja_compat" => fake_ninja_compat = true,
            "explain" => options.explain = true,
            "assumeexisting" => options.assume_existing = true,
            "keepdepfile" | "keeprsp" => {}
            "stats" => options.print_stats = true,
            "list" => {
                println!("debug tools:");
                println!("  assumeexisting  trust unlogged outputs, except API validation outputs");
                println!("  explain         print why each target is considered out of date");
                println!("  keepdepfile     don't delete depfiles after they're read");
                println!("  keeprsp         don't delete @response files on success");
                println!("  stats           print build timing and task statistics");
                println!("  trace           generate json performance trace");
                return Ok(1);
            }
            "trace" => trace::enable_tracing(),
            _ => anyhow::bail!("unknown -d {:?}, use -d list to list", debug),
        }
    }

    for warn in &args.warnings {
        match warn.as_str() {
            "list" => {
                println!("warning flags:");
                println!("  dupbuild={{err,warn}}        multiple build lines for one output");
                println!("  missingdepfile={{err,warn}}  missing depfile after command succeeds");
                println!("  missingoutfile={{err,warn}}  missing output file after command succeeds");
                println!("  outputdir={{err,warn}}       output path is a directory");
                println!("  phonycycle={{err,warn}}      phony target depends on itself");
                return Ok(1);
            }
            "missingoutfile=err" => options.missing_outfile_err = true,
            "missingoutfile=warn" => options.missing_outfile_err = false,
            "dupbuild=err"
            | "dupbuild=warn"
            | "missingdepfile=err"
            | "missingdepfile=warn"
            | "outputdir=err"
            | "outputdir=warn"
            | "phonycycle=err"
            | "phonycycle=warn" => {}
            _ => anyhow::bail!("unknown -w {:?}, use -w list to list", warn),
        }
    }

    for opt in &args.build_options {
        if let Some(path) = opt.strip_prefix("usesweightlist=") {
            options.weights = weights::WeightSource::File(PathBuf::from(path));
        } else {
            match opt.as_str() {
                "usesninjalogasweightlist=yes" => {
                    options.weights = weights::WeightSource::NinjaLog;
                }
                "usesninjalogasweightlist=no" => {
                    options.weights = weights::WeightSource::None;
                }
                "preremoveoutputs=yes" => options.preremove_outputs = true,
                "preremoveoutputs=no" => options.preremove_outputs = false,
                "usesphonyoutputs=yes" | "usesphonyoutputs=no" => {}
                _ => anyhow::bail!("unknown -o {:?}", opt),
            }
        }
    }

    if args.version {
        if fake_ninja_compat {
            // CMake requires a particular Ninja version.
            println!("1.10.2");
            return Ok(0);
        } else {
            println!("{}", env!("CARGO_PKG_VERSION"));
        }
        return Ok(0);
    }

    if let Some(tool) = args.tool {
        match tool.as_str() {
            "list" => {
                println!("subcommands:");
                println!("  targets  list targets by their rule or depth in the DAG");
                println!("  (see the README if you're looking here trying to get CMake to work)");
                return Ok(1);
            }
            "compdb" if fake_ninja_compat => {
                // meson wants to invoke this tool.
                return Ok(0); // do nothing; TODO
            }
            "recompact" if fake_ninja_compat => {
                // CMake unconditionally invokes this tool, yuck.
                return Ok(0); // do nothing
            }
            "restat" if fake_ninja_compat => {
                // CMake invokes this after generating build files; mark build
                // targets as up to date by running the build with "adopt" flag
                // on.
                options.adopt = true;
            }
            "targets" => return tools::tool_targets(&args.build_file, &args.targets),
            _ => {
                anyhow::bail!("unknown -t {:?}, use -t list to list", tool);
            }
        }
    }

    match build(
        options,
        args.build_file,
        args.targets,
        args.verbose,
        args.frontend_file,
        build_start,
    )? {
        None => {
            // Don't print any summary, the failing task is enough info.
            return Ok(1);
        }
        Some(0) => {
            // Special case: don't print numbers when no work done.
            println!("n2: no work to do");
        }
        Some(n) => {
            println!(
                "n2: ran {} task{}, now up to date",
                n,
                if n == 1 { "" } else { "s" }
            );
        }
    }

    debug!("finished run_impl()");
    Ok(0)
}

/// run() is the main entrypoint into the n2 binary, but as part of the library
/// crate. The binary crate calls this function.
pub fn run() -> anyhow::Result<u8> {
    let start = Instant::now();
    let res = run_impl(start);
    trace::write_trace_file("trace.json", start)?;
    res
}
