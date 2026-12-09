//! Minimal libtest-compatible runner (the e2e binary uses `harness = false`).
//!
//! Supports `cargo test --test e2e -- [FILTER...] [--exact] [--list] [--test-threads N]`.
//! Each test runs in its own named thread so panics are attributed to the test name.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Test {
    pub name: &'static str,
    pub run: fn(),
}

#[macro_export]
macro_rules! e2e_tests {
    ($module:literal; $($f:ident),* $(,)?) => {
        vec![$($crate::support::runner::Test {
            name: concat!($module, "::", stringify!($f)),
            run: $f,
        }),*]
    };
}

struct Opts {
    filters: Vec<String>,
    exact: bool,
    list: bool,
    threads: usize,
    skip: Vec<String>,
}

fn parse_args() -> Opts {
    let mut opts = Opts {
        filters: Vec::new(),
        exact: false,
        list: false,
        threads: std::env::var("RUST_TEST_THREADS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(2)
                    .clamp(1, 6)
            }),
        skip: Vec::new(),
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--exact" => opts.exact = true,
            "--list" => opts.list = true,
            "--test-threads" => {
                if let Some(n) = args.next().and_then(|v| v.parse().ok()) {
                    opts.threads = n;
                }
            }
            "--skip" => {
                if let Some(s) = args.next() {
                    opts.skip.push(s);
                }
            }
            // Flags taking a value that we accept and ignore.
            "--format" | "--color" | "--logfile" | "-Z" => {
                let _ = args.next();
            }
            s if s.starts_with("--test-threads=") => {
                if let Ok(n) = s["--test-threads=".len()..].parse() {
                    opts.threads = n;
                }
            }
            s if s.starts_with('-') => {} // --nocapture, --quiet, --ignored, ...
            s => opts.filters.push(s.to_string()),
        }
    }
    opts.threads = opts.threads.max(1);
    opts
}

pub fn run(tests: Vec<Test>) -> ! {
    let opts = parse_args();
    let selected: Vec<Test> = tests
        .into_iter()
        .filter(|t| {
            let pass_filter = opts.filters.is_empty()
                || opts.filters.iter().any(|f| {
                    if opts.exact {
                        t.name == f
                    } else {
                        t.name.contains(f.as_str())
                    }
                });
            pass_filter && !opts.skip.iter().any(|s| t.name.contains(s.as_str()))
        })
        .collect();

    if opts.list {
        for t in &selected {
            println!("{}: test", t.name);
        }
        std::process::exit(0);
    }

    println!("\nrunning {} e2e tests ({} threads)", selected.len(), opts.threads);
    let started = Instant::now();
    let total = selected.len();
    let queue = Arc::new(selected);
    let next = Arc::new(AtomicUsize::new(0));
    let failures: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

    let workers: Vec<_> = (0..opts.threads.min(total.max(1)))
        .map(|_| {
            let queue = Arc::clone(&queue);
            let next = Arc::clone(&next);
            let failures = Arc::clone(&failures);
            std::thread::spawn(move || loop {
                let idx = next.fetch_add(1, Ordering::SeqCst);
                let Some(test) = queue.get(idx) else { break };
                let t0 = Instant::now();
                let f = test.run;
                let outcome = std::thread::Builder::new()
                    .name(test.name.to_string())
                    .stack_size(8 * 1024 * 1024)
                    .spawn(f)
                    .expect("spawn test thread")
                    .join();
                let secs = t0.elapsed().as_secs_f32();
                match outcome {
                    Ok(()) => println!("test {} ... ok ({secs:.1}s)", test.name),
                    Err(_) => {
                        println!("test {} ... FAILED ({secs:.1}s)", test.name);
                        failures.lock().unwrap().push(test.name);
                    }
                }
            })
        })
        .collect();
    for w in workers {
        let _ = w.join();
    }

    let failed = failures.lock().unwrap().clone();
    let elapsed: Duration = started.elapsed();
    if !failed.is_empty() {
        println!("\nfailures:");
        for f in &failed {
            println!("    {f}");
        }
    }
    println!(
        "\ntest result: {}. {} passed; {} failed; finished in {:.2}s\n",
        if failed.is_empty() { "ok" } else { "FAILED" },
        total - failed.len(),
        failed.len(),
        elapsed.as_secs_f32()
    );
    std::process::exit(if failed.is_empty() { 0 } else { 101 });
}
