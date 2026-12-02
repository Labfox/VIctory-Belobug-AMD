//! `victory warm`: host pipelines made ahead of a run (`known_pipelines`), in
//! processes of their own: a compiler that crashes or hangs costs the
//! pipelines its process was making.
//!
//! AMD's driver keeps what a process compiles where the runs read it only for
//! the first 10 processes of one executable at a time
//! (`known::DRIVER_CACHE_PARTS`): the warm used to start two thirds of the
//! logical cores' worth of processes (21), and what the eleventh and later
//! ones made went into a cache of their own that no run reads (4.5 GB of it
//! on the PC this was found on). Now at most 8 processes (fewer when other
//! processes of this executable run, the warm's own counted) make
//! pipelines on several threads each.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use victory_hle::known_pipelines as known;

/// Pipelines a process makes on each of its threads before another process
/// takes its place: the compiler's and the translations' memory goes with
/// it. (A process's first pipeline takes some 400 ms, the driver opening its
/// cache, even when the cache has it.)
const AT_ONCE: usize = 100;
/// A pipeline that takes longer is taken for one the compiler hangs on.
const LONGEST: Duration = Duration::from_secs(180);

/// As the runs count one that takes long.
const SLOW_MS: f64 = 1000.0;
/// A pipeline made quicker came from the driver's cache (as
/// `VICTORY_PIPELINE_CACHED_MS` in the runs).
const CACHED_MS: f64 = 100.0;

/// Processes at most by default: one part of the driver's cache is left for
/// a run (or another tool) started meanwhile, one is the warm's own.
const PROCESSES: usize = 8;

/// After the fingerprint in `warm-done.txt`: made by a warm that kept to the
/// driver's cache parts. Lines of earlier warms (the fingerprint alone) may
/// have been made where no run reads them: they are made again (most come
/// from the driver's cache in a few milliseconds); `VICTORY_WARM_TRUST_OLD=1`
/// counts them as made.
const KEPT: &str = "/kept";

/// The processes and the threads in each for `jobs` pipelines at once, with
/// `others` processes of this executable running besides this one:
/// `asked` (`VICTORY_WARM_PROCESSES`), else at most [`PROCESSES`] and no more
/// than the driver's cache parts left. `None` when none is left.
fn processes_and_threads(jobs: usize, others: usize, asked: Option<usize>) -> Option<(usize, usize)> {
    let left = known::DRIVER_CACHE_PARTS.saturating_sub(1 + others);
    let processes = match asked {
        Some(n) => n.max(1),
        None if left == 0 => return None,
        None => left.min(PROCESSES),
    }
    .min(jobs.max(1));
    Some((processes, jobs.max(1).div_ceil(processes)))
}

/// How a process ends that stopped at a pipeline the host refused (see
/// `known::make`).
const REFUSED_EXIT: i32 = 3;

fn folder() -> Result<PathBuf> {
    let cfg = victory_core::Config::load()?;
    Ok(cfg.cache_subdir("shaders")?.with_file_name("pipelines"))
}

fn select_pipelines(
    keys: &[String],
    done: &HashSet<&str>,
    bad: &HashSet<String>,
    early: &HashSet<&str>,
    again: bool,
    used: bool,
    limit: Option<usize>,
) -> Vec<usize> {
    // Those earlier runs drew with first, the others in no order (by key).
    let mut all: Vec<usize> = (0..keys.len())
        .filter(|&n| {
            let key = keys[n].as_str();
            (again || !done.contains(key))
                && (again || !bad.contains(key))
                && (!used || early.contains(key))
        })
        .collect();
    all.sort_by_key(|&n| (!early.contains(keys[n].as_str()), &keys[n]));
    all.truncate(limit.unwrap_or(usize::MAX));
    all
}

/// Reports shader translation & pipeline warm freshness for the current build
/// and environment settings on one machine-readable stdout line (`victory warm --check`).
pub fn check_status() -> Result<()> {
    let dir = folder()?;
    let shaders_dir = dir.with_file_name("shaders");
    victory_hle::known_pipelines::use_translations(shaders_dir.clone());
    let shader_key = victory_hle::modules::d3d12x::translation_key();
    let fingerprint = known::fingerprint();
    let kept = format!("{fingerprint}{KEPT}");
    let trust_old = std::env::var_os("VICTORY_WARM_TRUST_OLD").is_some_and(|v| v == "1");

    let stamp = std::fs::read_to_string(shaders_dir.join("last-build.txt")).unwrap_or_default();
    let (stored_key, shaders_count) = stamp
        .split_whitespace()
        .collect::<Vec<_>>()
        .first_chunk::<2>()
        .map_or(("", 0usize), |&[k, n]| (k, n.parse().unwrap_or(0)));
    let shaders_fresh = !shader_key.is_empty() && stored_key == shader_key && shaders_count > 0;
    let shaders_any = shaders_count > 0
        || std::fs::read_dir(&shaders_dir)
            .ok()
            .is_some_and(|mut it| it.any(|e| e.ok().is_some_and(|e| e.file_name() != "last-build.txt")));

    let keys = known::keys(&dir);
    let listed = std::fs::read_to_string(dir.join("warm-done.txt")).unwrap_or_default();
    let mut done: HashSet<&str> = HashSet::new();
    for line in listed.lines() {
        if let Some((of, key)) = line.split_once(' ')
            && (of == kept || (trust_old && of == fingerprint))
        {
            done.insert(key);
        }
    }
    let bad: HashSet<String> = if known::bad_list_disabled() {
        HashSet::new()
    } else {
        let text = std::fs::read_to_string(dir.join(known::WARM_BAD_FILE)).unwrap_or_default();
        known::parse_bad_keys(&text, &fingerprint)
    };
    let early = std::fs::read_to_string(dir.join("early-pipelines.txt")).unwrap_or_default();
    let early: HashSet<&str> = early.lines().collect();

    let used_total = keys.iter().filter(|k| early.contains(k.as_str()) && !bad.contains(k.as_str())).count();
    let used_missing = select_pipelines(&keys, &done, &bad, &early, false, true, None).len();
    let known_total = keys.iter().filter(|k| !bad.contains(k.as_str())).count();
    let known_missing = select_pipelines(&keys, &done, &bad, &early, false, false, None).len();

    println!(
        "CACHE_STATUS shaders_fresh={} shaders_any={} shaders_count={} used_total={} used_missing={} known_total={} known_missing={} fp={}",
        u8::from(shaders_fresh),
        u8::from(shaders_any),
        shaders_count,
        used_total,
        used_missing,
        known_total,
        known_missing,
        fingerprint
    );
    Ok(())
}

pub fn run(
    jobs: Option<usize>,
    limit: Option<usize>,
    again: bool,
    used: bool,
    these: Option<String>,
    threads: usize,
    progress: bool,
) -> Result<()> {
    let dir = folder()?;
    if let Some(these) = these {
        return make(&dir, &these, threads);
    }
    let began = Instant::now();
    victory_hle::known_pipelines::use_translations(dir.with_file_name("shaders"));
    let fingerprint = known::fingerprint();
    let kept = format!("{fingerprint}{KEPT}");
    let trust_old = std::env::var_os("VICTORY_WARM_TRUST_OLD").is_some_and(|v| v == "1");
    let done_file = dir.join("warm-done.txt");
    let bad_file = dir.join(known::WARM_BAD_FILE);
    let keys = known::keys(&dir);
    let listed = std::fs::read_to_string(&done_file).unwrap_or_default();
    let mut done: HashSet<&str> = HashSet::new();
    let mut old: HashSet<&str> = HashSet::new();
    for line in listed.lines() {
        if let Some((of, key)) = line.split_once(' ') {
            if of == kept || (trust_old && of == fingerprint) {
                done.insert(key);
            } else if of == fingerprint {
                old.insert(key);
            }
        }
    }
    let old = old.difference(&done).count();
    let bad: HashSet<String> = if known::bad_list_disabled() {
        HashSet::new()
    } else {
        let text = std::fs::read_to_string(&bad_file).unwrap_or_default();
        known::parse_bad_keys(&text, &fingerprint)
    };
    let early = std::fs::read_to_string(dir.join("early-pipelines.txt")).unwrap_or_default();
    let early: HashSet<&str> = early.lines().collect();
    let all = select_pipelines(&keys, &done, &bad, &early, again, used, limit);
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let jobs = jobs.unwrap_or(cores * 2 / 3).max(1);
    let others = known::others_of_this_executable();
    let asked = std::env::var("VICTORY_WARM_PROCESSES").ok().and_then(|v| v.trim().parse().ok());
    let Some((processes, threads)) = processes_and_threads(jobs, others, asked) else {
        anyhow::bail!(
            "{others} other processes of this executable run: they hold all {} parts of the driver's cache, and what this \
             warm made would not be kept where the runs read it. Close them, or set VICTORY_WARM_PROCESSES to warm anyway.",
            known::DRIVER_CACHE_PARTS
        );
    };
    if processes + 1 + others > known::DRIVER_CACHE_PARTS {
        println!(
            "warning: {processes} processes with this one and {others} others of this executable: past {} at once, AMD's \
             driver keeps what a process compiles where no run reads it",
            known::DRIVER_CACHE_PARTS
        );
    }
    println!(
        "{} pipelines known, {} made before ({kept}), {} bad; {} to make, {processes} processes of {threads} threads{}",
        keys.len(),
        done.len(),
        bad.len(),
        all.len(),
        if old > 0 && !again {
            format!(
                "; {old} made by earlier warms, which could start more processes than the driver keeps the work of, are \
                 made again (most come from the driver's cache in a few ms; VICTORY_WARM_TRUST_OLD=1: not)"
            )
        } else {
            String::new()
        }
    );
    if progress {
        println!("PROGRESS warm 0 {} 0 0 0", all.len());
        let _ = std::io::stdout().flush();
    }
    let state = Mutex::new((Vec::<f64>::new(), 0usize, 0usize, 0usize));
    let last_emit_ms = AtomicUsize::new(0);
    let done_out = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&done_file)?);
    // (Read back by the runs: these are made beside the others, not before.)
    let slow_out = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(dir.join("slow-pipelines.txt"))?);
    let bad_out = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&bad_file)?);
    run_batches(
        &all,
        processes,
        threads,
        start_worker,
        |n, ms, there| {
            if ms >= SLOW_MS {
                let _ = writeln!(lock(&slow_out), "\n{} {ms:.0}", keys[n]);
            }
            let mut state = lock(&state);
            state.0.push(ms);
            state.1 += usize::from(!there);
            if ms < CACHED_MS {
                state.3 += 1;
            }
            let count = state.0.len();
            let cached_so_far = state.3;
            if count.is_multiple_of(1000) {
                println!("{count} of {}, {:.0} s", all.len(), began.elapsed().as_secs_f64());
            }
            drop(state);
            if progress {
                let elapsed_ms = began.elapsed().as_millis() as usize;
                let prev = last_emit_ms.load(Ordering::Relaxed);
                if (elapsed_ms.saturating_sub(prev) >= 120 || count == all.len())
                    && last_emit_ms
                        .compare_exchange(prev, elapsed_ms, Ordering::Relaxed, Ordering::Relaxed)
                        .is_ok()
                {
                    let compiled_so_far = count.saturating_sub(cached_so_far);
                    println!(
                        "PROGRESS warm {count} {} {cached_so_far} {compiled_so_far} {}",
                        all.len(),
                        elapsed_ms / 1000
                    );
                    let _ = std::io::stdout().flush();
                }
            }
            let _ = writeln!(lock(&done_out), "{kept} {}", keys[n]);
        },
        |n, why| {
            println!("pipeline {n} {}: {why}", keys[n]);
            // The title leaves out what `warm-bad.txt` names, so only a crash
            // or a hang goes there. A worker that ended with an ordinary exit
            // code did not crash the compiler: the title makes that pipeline
            // itself, under its own crash guard.
            if known::ends_compiler(&why) {
                let _ = writeln!(lock(&bad_out), "{}", known::format_bad_entry(&keys[n], &fingerprint, &why));
            }
            lock(&state).2 += 1;
        },
    )?;
    let (mut times, refused, crashed, _) = state.into_inner().unwrap_or_else(|e| e.into_inner());
    times.sort_by(f64::total_cmp);
    let at = |q: f64| times.get((times.len() as f64 * q) as usize).copied().unwrap_or(0.0);
    let cached = times.iter().filter(|&&ms| ms < CACHED_MS).count();
    if progress {
        let compiled = times.len().saturating_sub(cached);
        println!(
            "PROGRESS warm {} {} {cached} {compiled} {}",
            all.len(),
            all.len(),
            began.elapsed().as_secs()
        );
        let _ = std::io::stdout().flush();
    }
    println!(
        "{} made in {:.0} s ({refused} have no host pipeline, {crashed} ended their process); {cached} came from the driver's \
         cache (under {CACHED_MS} ms), {} were compiled; ms each: median {:.1}, p90 {:.1}, p99 {:.1}, most {:.0}, sum {:.0} s",
        times.len(),
        began.elapsed().as_secs_f64(),
        times.len() - cached,
        at(0.5),
        at(0.9),
        at(0.99),
        times.last().copied().unwrap_or(0.0),
        times.iter().sum::<f64>() / 1e3
    );
    Ok(())
}

/// How a worker process ended that did not end well.
#[derive(Debug, PartialEq)]
struct Ended {
    /// The pipelines it made.
    made: HashSet<usize>,
    /// Those it was making when it ended (begun and not made), or that the
    /// host refused while others were to come.
    suspects: Vec<usize>,
    why: String,
}

/// Makes `all` in `processes` processes at a time, each on `threads` threads
/// (`AT_ONCE` pipelines a thread, then a new process). A process that ends
/// badly has the pipelines it was making made again alone, each in a
/// process of its own, and the rest in a new one.
fn run_batches(
    all: &[usize],
    processes: usize,
    threads: usize,
    start: impl Fn(&[usize], usize) -> Result<Child> + Sync,
    each: impl Fn(usize, f64, bool) + Sync,
    bad: impl Fn(usize, String) + Sync,
) -> Result<()> {
    let threads = threads.max(1);
    let chunks: Vec<&[usize]> = all.chunks(AT_ONCE * threads).collect();
    let next = AtomicUsize::new(0);
    // Stop launching workers after a setup failure. In-flight workers can still report.
    let failure = OnceLock::new();
    std::thread::scope(|s| {
        for _ in 0..processes.max(1).min(chunks.len()) {
            s.spawn(|| {
                while let Some(&chunk) = chunks.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let mut rest = chunk.to_vec();
                    while !rest.is_empty() {
                        if failure.get().is_some() {
                            return;
                        }
                        let outcome = start(&rest, threads)
                            .context("could not start warm worker")
                            .and_then(|process| child(process, &each));
                        match outcome {
                            Ok(Some(Ended { made, mut suspects, why })) => {
                                // Without word of what it was making, the first not made.
                                if suspects.is_empty() {
                                    let Some(&n) = rest.iter().find(|n| !made.contains(n)) else {
                                        break;
                                    };
                                    suspects.push(n);
                                }
                                // The driver's compiler (RX 9070 XT, 32.0.32029) also crashes now
                                // and then on pipelines it makes alone every time: of 58 listed, 55
                                // made fine alone, and the next full warm listed others. One that
                                // crashed is made again alone, in a process of its own, before it
                                // is listed (`VICTORY_WARM_RETRIES`, 2; 0: listed at once).
                                for &n in &suspects {
                                    let mut why = why.clone();
                                    let mut made_alone = false;
                                    for _ in 0..retries() {
                                        match start(&[n], 1).and_then(|process| child(process, &each)) {
                                            Ok(None) => {
                                                made_alone = true;
                                                break;
                                            }
                                            Ok(Some(ended)) => why = ended.why,
                                            Err(_) => break,
                                        }
                                    }
                                    if !made_alone {
                                        bad(n, why);
                                    }
                                }
                                rest.retain(|n| !made.contains(n) && !suspects.contains(n));
                            }
                            Ok(None) => break,
                            Err(error) => {
                                let _ = failure.set(error);
                                return;
                            }
                        }
                    }
                }
            });
        }
    });
    failure.into_inner().map_or(Ok(()), Err)
}

/// Times a pipeline that ended its worker is made again alone before it is
/// listed as bad (`VICTORY_WARM_RETRIES`).
fn retries() -> usize {
    std::env::var("VICTORY_WARM_RETRIES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(2)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn start_worker(these: &[usize], threads: usize) -> Result<Child> {
    use std::os::windows::process::CommandExt;
    const IDLE_PRIORITY_CLASS: u32 = 0x40;
    let exe = std::env::current_exe().context("could not locate the warm worker executable")?;
    let list: Vec<String> = these.iter().map(usize::to_string).collect();
    Command::new(&exe)
        .args(["warm", "--these", &list.join(","), "--threads", &threads.to_string()])
        // (Each worker would make the file anew: the log is the warm's own.)
        .env_remove("VICTORY_LOG_FILE")
        .env_remove("VICTORY_DSTORAGE_LOG")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        // (`VICTORY_WARM_STDERR=1`: the processes' logs on this one's stderr.)
        .stderr(if std::env::var_os("VICTORY_WARM_STDERR").is_some_and(|v| v == "1") { Stdio::inherit() } else { Stdio::null() })
        .creation_flags(IDLE_PRIORITY_CLASS)
        .spawn()
        .with_context(|| format!("could not spawn {}", exe.display()))
}

/// Reads a worker's reports ("at n" when it begins one, "made n ms there"
/// when it has made one, "refused n" for one the host refused with others to
/// come) until it ends; how it ended if it did not end well.
fn child(mut process: Child, mut each: impl FnMut(usize, f64, bool)) -> Result<Option<Ended>> {
    let Some(out) = process.stdout.take() else {
        let _ = process.kill();
        process.wait().context("warm worker stdout unavailable, failed to reap worker")?;
        anyhow::bail!("warm worker stdout unavailable");
    };
    let process = Mutex::new(process);
    let (heard, over) = (Mutex::new(Instant::now()), AtomicBool::new(false));
    let hung = AtomicBool::new(false);
    let mut made = HashSet::new();
    // Begun and not made yet, in the order begun; refused.
    let mut making = Vec::new();
    let mut refused = Vec::new();
    std::thread::scope(|s| {
        s.spawn(|| {
            while !over.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(500));
                if lock(&heard).elapsed() > LONGEST {
                    hung.store(true, Ordering::Relaxed);
                    let _ = lock(&process).kill();
                    return;
                }
            }
        });
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            *lock(&heard) = Instant::now();
            let mut words = line.split(' ');
            match (words.next(), words.next().and_then(|n| n.parse::<usize>().ok())) {
                (Some("at"), Some(n)) => making.push(n),
                (Some("refused"), Some(n)) => {
                    making.retain(|&m| m != n);
                    refused.push(n);
                }
                (Some("made"), Some(n)) => {
                    if let (Some(ms), Some(there)) = (words.next().and_then(|ms| ms.parse().ok()), words.next()) {
                        making.retain(|&m| m != n);
                        made.insert(n);
                        each(n, ms, there == "1");
                    }
                }
                _ => {}
            }
        }
        over.store(true, Ordering::Relaxed);
    });
    let status = lock(&process).wait();
    let well = status.as_ref().is_ok_and(|s| s.success());
    if well {
        return Ok(None);
    }
    let why = if hung.load(Ordering::Relaxed) {
        format!("hung for {} s", LONGEST.as_secs())
    } else {
        status.map_or_else(|e| e.to_string(), |s| match s.code() {
            Some(REFUSED_EXIT) => "refused by the host in a busy process".to_owned(),
            _ => format!("{s}"),
        })
    };
    refused.extend(making);
    Ok(Some(Ended { made, suspects: refused, why }))
}

/// What such a process does.
fn make(dir: &Path, these: &str, threads: usize) -> Result<()> {
    let these: Vec<usize> = these.split(',').map(|n| n.parse().context("--these")).collect::<Result<_>>()?;
    let cfg = victory_core::Config::load()?;
    victory_hle::known_pipelines::use_translations(cfg.cache_subdir("shaders")?);
    let mut out = std::io::stdout();
    let refused = known::make(dir, &these, threads, |n, came| {
        let told = match came {
            None => writeln!(out, "at {n}"),
            Some((ms, there)) => writeln!(out, "made {n} {ms:.2} {}", u8::from(there)),
        };
        if told.and_then(|()| out.flush()).is_err() {
            // Whoever asked is gone.
            std::process::exit(1);
        }
    });
    for n in &refused {
        let _ = writeln!(out, "refused {n}");
    }
    // Without what a run's end does (nothing to save, the host's threads).
    let _ = out.flush();
    // Pipelines the host refused with others still to come: made again alone by
    // the caller, the rest in a process of their own.
    std::process::exit(if refused.is_empty() { 0 } else { REFUSED_EXIT })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;

    fn fake_child(script: &str, stdout: Stdio) -> Result<Child> {
        let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe");
        Ok(Command::new(cmd)
            .args(["/d", "/c"])
            .raw_arg(script)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(Stdio::null())
            .spawn()?)
    }

    #[test]
    fn missing_executable_leaves_the_batch_pending() {
        let missing = std::env::temp_dir().join(format!("victory-missing-worker-{}.exe", std::process::id()));
        assert!(!missing.try_exists().unwrap());
        let starts = AtomicUsize::new(0);
        let done = Mutex::new(Vec::new());
        let bad = Mutex::new(Vec::new());
        let result = run_batches(
            &[7, 8, 9],
            1,
            1,
            |_, _| {
                starts.fetch_add(1, Ordering::Relaxed);
                Ok(Command::new(&missing).spawn()?)
            },
            |n, _, _| lock(&done).push(n),
            |n, _| lock(&bad).push(n),
        );
        assert_eq!(starts.load(Ordering::Relaxed), 1);
        assert!(lock(&done).is_empty());
        assert!(lock(&bad).is_empty());
        let error = result.unwrap_err();
        assert!(error.to_string().contains("start warm worker"));
        assert_eq!(error.downcast_ref::<std::io::Error>().unwrap().kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn missing_stdout_is_a_startup_failure() {
        let error = run_batches(
            &[1, 2],
            1,
            1,
            |_, _| fake_child("exit /b 0", Stdio::null()),
            |_, _, _| panic!("unexpected completion"),
            |_, _| panic!("unexpected bad pipeline"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("stdout"));
    }

    #[test]
    fn worker_exit_records_the_failed_pipeline_and_resumes() {
        let done = Mutex::new(Vec::new());
        let bad = Mutex::new(Vec::new());
        run_batches(
            &[7, 8, 9],
            1,
            1,
            |rest, _| match rest {
                [7, 8, 9] => fake_child("echo made 7 3.5 1&exit /b 7", Stdio::piped()),
                // Made again alone (twice), and it crashes each time.
                [8] => fake_child("exit /b 7", Stdio::piped()),
                [9] => fake_child("echo made 9 2.0 0", Stdio::piped()),
                _ => panic!("unexpected batch {rest:?}"),
            },
            |n, ms, there| lock(&done).push((n, ms, there)),
            |n, why| lock(&bad).push((n, why)),
        )
        .unwrap();
        assert_eq!(*lock(&done), [(7, 3.5, true), (9, 2.0, false)]);
        let bad = lock(&bad);
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].0, 8);
        assert!(!bad[0].1.is_empty());
    }

    #[test]
    fn a_pipeline_that_crashed_once_and_makes_alone_is_not_listed() {
        let done = Mutex::new(Vec::new());
        run_batches(
            &[7, 8, 9],
            1,
            1,
            |rest, _| match rest {
                [7, 8, 9] => fake_child("echo made 7 3.5 1&exit /b 7", Stdio::piped()),
                [8] => fake_child("echo made 8 4.0 0", Stdio::piped()),
                [9] => fake_child("echo made 9 2.0 0", Stdio::piped()),
                _ => panic!("unexpected batch {rest:?}"),
            },
            |n, ms, there| lock(&done).push((n, ms, there)),
            |n, why| panic!("listed {n}: {why}"),
        )
        .unwrap();
        assert_eq!(*lock(&done), [(7, 3.5, true), (8, 4.0, false), (9, 2.0, false)]);
    }

    /// A process that stopped at a pipeline the host refused: that one is
    /// made again alone, the rest in a new process; named as refused if it
    /// never is.
    #[test]
    fn a_refused_pipeline_is_made_again_alone_and_the_rest_go_on() {
        let done = Mutex::new(Vec::new());
        let bad = Mutex::new(Vec::new());
        run_batches(
            &[7, 8, 9, 10],
            1,
            1,
            |rest, _| match rest {
                [7, 8, 9, 10] => fake_child(&format!("echo made 7 3.5 1&exit /b {REFUSED_EXIT}"), Stdio::piped()),
                [8] => fake_child("echo made 8 4.0 1", Stdio::piped()),
                [9, 10] => fake_child(&format!("exit /b {REFUSED_EXIT}"), Stdio::piped()),
                [9] => fake_child(&format!("exit /b {REFUSED_EXIT}"), Stdio::piped()),
                [10] => fake_child("echo made 10 2.0 1", Stdio::piped()),
                _ => panic!("unexpected batch {rest:?}"),
            },
            |n, ms, there| lock(&done).push((n, ms, there)),
            |n, why| lock(&bad).push((n, why)),
        )
        .unwrap();
        assert_eq!(*lock(&done), [(7, 3.5, true), (8, 4.0, true), (10, 2.0, true)]);
        assert_eq!(*lock(&bad), [(9, "refused by the host in a busy process".to_owned())]);
    }

    /// A process of several threads that ends badly: the pipelines it had
    /// begun and not made are each made again alone, the rest in a new
    /// process, and those it made are not made again.
    #[test]
    fn the_pipelines_a_threaded_process_was_making_are_made_again_alone() {
        let done = Mutex::new(Vec::new());
        let bad = Mutex::new(Vec::new());
        let starts = Mutex::new(Vec::new());
        run_batches(
            &[7, 8, 9, 10, 11],
            1,
            3,
            |rest, threads| {
                lock(&starts).push((rest.to_vec(), threads));
                match rest {
                    [7, 8, 9, 10, 11] => {
                        fake_child("echo at 7&echo at 8&echo at 9&echo made 8 1.0 1&echo at 10&exit /b 7", Stdio::piped())
                    }
                    [7] => fake_child("echo at 7&echo made 7 2.0 1", Stdio::piped()),
                    // Crashes alone too, every time.
                    [9] => fake_child("echo at 9&exit /b 7", Stdio::piped()),
                    [10] => fake_child("echo at 10&echo made 10 3.0 1", Stdio::piped()),
                    [11] => fake_child("echo at 11&echo made 11 4.0 1", Stdio::piped()),
                    _ => panic!("unexpected batch {rest:?}"),
                }
            },
            |n, ms, there| lock(&done).push((n, ms, there)),
            |n, why| lock(&bad).push((n, why)),
        )
        .unwrap();
        assert_eq!(*lock(&done), [(8, 1.0, true), (7, 2.0, true), (10, 3.0, true), (11, 4.0, true)]);
        assert_eq!(lock(&bad).iter().map(|b| b.0).collect::<Vec<_>>(), [9]);
        let starts = lock(&starts);
        assert_eq!(starts[0], (vec![7, 8, 9, 10, 11], 3));
        assert!(starts[1..starts.len() - 1].iter().all(|(rest, threads)| rest.len() == 1 && *threads == 1));
        assert_eq!(starts.last().unwrap(), &(vec![11], 3), "the rest in a new process of threads");
    }

    #[test]
    fn processes_keep_to_the_drivers_cache_parts() {
        // Alone: 8 processes, the jobs spread over their threads.
        assert_eq!(processes_and_threads(21, 0, None), Some((8, 3)));
        assert_eq!(processes_and_threads(4, 0, None), Some((4, 1)));
        // Others of this executable hold parts: fewer.
        assert_eq!(processes_and_threads(21, 3, None), Some((6, 4)));
        assert_eq!(processes_and_threads(21, 8, None), Some((1, 21)));
        assert_eq!(processes_and_threads(21, 9, None), None);
        // Asked for: as asked (no more than the jobs).
        assert_eq!(processes_and_threads(21, 9, Some(21)), Some((21, 1)));
        assert_eq!(processes_and_threads(2, 0, Some(5)), Some((2, 1)));
    }

    #[test]
    fn startup_failure_preserves_another_workers_completion() {
        // Hold the failed start until its peer has reported the only key in its chunk.
        let keys: Vec<_> = (0..=AT_ONCE).collect();
        let (confirmed, received) = std::sync::mpsc::channel();
        let received = Mutex::new(received);
        let error = run_batches(
            &keys,
            2,
            1,
            |chunk, _| {
                if chunk[0] == 0 {
                    assert_eq!(lock(&received).recv_timeout(Duration::from_secs(5)).unwrap(), AT_ONCE);
                    anyhow::bail!("worker unavailable")
                }
                fake_child(&format!("echo made {AT_ONCE} 1 1"), Stdio::piped())
            },
            |n, _, _| confirmed.send(n).unwrap(),
            |_, _| panic!("unexpected bad pipeline"),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("worker unavailable"));
    }

    #[test]
    fn select_pipelines_skips_current_bad_and_retries_on_again_or_new_fingerprint() {
        let hex_key = |c: char| c.to_string().repeat(32);
        let (k_done, k_bad_current, k_bad_old, k_legacy_bad, k_fresh) = (
            hex_key('0'),
            hex_key('1'),
            hex_key('2'),
            hex_key('3'),
            hex_key('4'),
        );
        let keys = vec![
            k_done.clone(),
            k_bad_current.clone(),
            k_bad_old.clone(),
            k_legacy_bad.clone(),
            k_fresh.clone(),
        ];
        let done = HashSet::from([k_done.as_str()]);
        let early = HashSet::from([k_bad_current.as_str(), k_fresh.as_str()]);
        let current_entry = known::format_bad_entry(&k_bad_current, "1111111111111111", "exit code: 0xc0000005");
        assert_eq!(current_entry.split(' ').next(), Some(k_bad_current.as_str()));
        let old_entry = known::format_bad_entry(&k_bad_old, "0000000000000000", "hung for 180 s");
        let bad_text = format!(
            "# comment\n\
             {current_entry}\n\
             {old_entry}\n\
             {k_legacy_bad} legacy crash\n"
        );
        let bad = known::parse_bad_keys(&bad_text, "1111111111111111");
        assert_eq!(bad, HashSet::from([k_bad_current.clone(), k_legacy_bad]));

        // Early non-done/non-bad first (k_fresh = 4), then stale-fingerprint k_bad_old (2).
        assert_eq!(select_pipelines(&keys, &done, &bad, &early, false, false, None), vec![4, 2]);
        // --again retries done and bad pipelines (early indices 1, 4 first, then 0, 2, 3).
        assert_eq!(select_pipelines(&keys, &done, &bad, &early, true, false, None), vec![1, 4, 0, 2, 3]);
        assert_eq!(select_pipelines(&keys, &done, &bad, &early, true, true, None), vec![1, 4]);
        // Simulating VICTORY_WARM_BAD=0 clears bad while still honoring done.
        assert_eq!(
            select_pipelines(&keys, &done, &HashSet::new(), &early, false, false, None),
            vec![1, 4, 2, 3]
        );
    }
}
