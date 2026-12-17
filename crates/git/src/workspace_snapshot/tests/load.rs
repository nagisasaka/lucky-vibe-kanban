//! Run separately with --ignored --nocapture --test-threads=1. Do not
//! include unrelated tests in the process-wide CPU and I/O samples.
use std::{thread, time::Instant};

use super::*;

fn usage() -> (f64, u64, u64) {
    let mut cpu = 0.;
    for who in [libc::RUSAGE_SELF, libc::RUSAGE_CHILDREN] {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        // SAFETY: getrusage initializes the writable rusage on success.
        let value = unsafe {
            assert_eq!(libc::getrusage(who, usage.as_mut_ptr()), 0);
            usage.assume_init()
        };
        for t in [value.ru_utime, value.ru_stime] {
            cpu += t.tv_sec as f64 * 1000. + t.tv_usec as f64 / 1000.;
        }
    }
    let io = fs::read_to_string("/proc/self/io").unwrap();
    let counter = |key: &str| {
        io.lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap()
            .trim()
            .parse::<u64>()
            .unwrap()
    };
    (cpu, counter("rchar:"), counter("wchar:"))
}

fn run<T: Send>(
    pairs: &[Pair],
    name: &str,
    stage: &str,
    f: impl Sync + Fn(usize, &Pair) -> Result<T>,
) -> Result<Vec<T>> {
    let start = Instant::now();
    let (cpu, read, write) = usage();
    let handles: Vec<_> = thread::scope(|scope| {
        let workers: Vec<_> = pairs
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let f = &f;
                scope.spawn(move || {
                    READS.set(0);
                    let result = f(i, p)?;
                    Ok((result, READS.get()))
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Result<_>>()
    })?;
    let (end_cpu, end_read, end_write) = usage();
    let reads: usize = handles.iter().map(|(_, n)| *n).sum();
    println!(
        "{},{name},{stage},{:.1},{:.1},{},{},{}",
        pairs.len(),
        start.elapsed().as_secs_f64() * 1000.,
        end_cpu - cpu,
        end_read - read,
        end_write - write,
        reads
    );
    Ok(handles.into_iter().map(|(result, _)| result).collect())
}

fn tick(pairs: &[Pair], name: &str) -> Result<()> {
    let bases = run(pairs, name, "main-offer", |_, pair| {
        applied(&pair.main, false)
    })?;
    let tips = run(pairs, name, "worker-scan", |_, pair| {
        capture(&pair.worker, None)
    })?;
    let bundles = run(pairs, name, "worker-bundle", |i, pair| {
        let file = pair.dir.path().join("transfer.bundle");
        if bundle::create(
            &pair.worker.store,
            &tips[i],
            &bases[i].clone().into_iter().collect::<Vec<_>>(),
            &file,
        )? {
            Ok(file.metadata()?.len())
        } else {
            Ok(0)
        }
    })?;
    run(pairs, name, "main-apply", |i, pair| {
        if bundles[i] > 0 {
            bundle::import(
                &pair.main.store,
                &tips[i],
                &pair.dir.path().join("transfer.bundle"),
            )?;
        }
        receive(&pair.main, &tips[i], false)?;
        if name == "idle" {
            assert_eq!(READS.get(), 0);
        }
        Ok(())
    })?;
    println!(
        "{},{name},bytes,{}",
        pairs.len(),
        bundles.iter().sum::<u64>()
    );
    Ok(())
}

fn source(base: &Path) -> Result<()> {
    let mut tar = Command::new("git")
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args([
            "archive",
            "9638807bd1a6700bb068fa52511b744aeeb937b7",
            ".",
            ":!dev_assets_seed",
            ":!.npmrc",
            ":!deploy/server/.env.example",
        ])
        .stdout(Stdio::piped())
        .spawn()?;
    ensure!(
        Command::new("tar")
            .args(["-x"])
            .current_dir(base)
            .stdin(tar.stdout.take().unwrap())
            .status()?
            .success()
            && tar.wait()?.success(),
        "Cannot unpack PoC fixture"
    );
    git(base, &["init", "-q", "-b", "seed"]);
    git(base, &["add", "-f", "."]);
    git(base, &["commit", "-qm", "seed"]);
    Ok(())
}

fn fixture(base: &Path) -> Result<Pair> {
    let dir = tempfile::tempdir()?;
    let side = |name: &str| -> Result<Layout> {
        let host = dir.path().join(name);
        let layout = Layout {
            root: host.join("work"),
            store: host.join("sync.git"),
            repos: vec!["alpha".into(), "beta".into()],
        };
        fs::create_dir_all(&layout.root)?;
        git(
            &host,
            &["clone", "--bare", base.to_str().unwrap(), "dev.git"],
        );
        for name in &layout.repos {
            let path = layout.root.join(name);
            git(
                &host.join("dev.git"),
                &[
                    "worktree",
                    "add",
                    "-b",
                    name,
                    path.to_str().unwrap(),
                    "seed",
                ],
            );
        }
        put(layout.root.join("AGENTS.md"), "start");
        put(layout.root.join(".lvk/local/note"), "start");
        Ok(layout)
    };
    let worker = side("worker")?;
    let main = side("main")?;
    let base = capture(&worker, None)?;
    assert!(candidate(&main, &base)?);
    baseline(&main, &base)?;
    Ok(Pair { dir, worker, main })
}

#[test]
#[ignore = "multi-Workspace Linux load measurement, requires LOCAL-788 revision"]
fn concurrent_workspaces() -> Result<()> {
    let base = tempfile::tempdir()?;
    source(base.path())?;
    let mut pairs = Vec::new();
    println!("workspaces,case,phase,ms,cpu_ms,rchar,wchar,inspections");
    for count in [1, 4, 8] {
        while pairs.len() < count {
            pairs.push(fixture(base.path())?);
        }
        tick(&pairs, "idle")?;
        for pair in &pairs {
            for location in ["alpha/README.md", "beta/README.md", ".lvk/local/note"] {
                let mut file = fs::OpenOptions::new()
                    .append(true)
                    .open(pair.worker.root.join(location))?;
                writeln!(file, "small change {count}")?;
            }
        }
        tick(&pairs, "small")?;
    }
    pairs.truncate(1);
    let pair = &pairs[0];
    let mut bytes = vec![0u8; 16 << 20];
    for i in 0..=4 {
        std::io::Read::read_exact(&mut fs::File::open("/dev/urandom")?, &mut bytes)?;
        put(pair.worker.root.join(".lvk/local/large"), &bytes);
        tick(&pairs, if i == 0 { "large" } else { "replace" })?;
        if i == 0 {
            put(pair.worker.root.join(".lvk/local/note"), "one small update");
            tick(&pairs, "small-with-large")?;
        }
    }
    fs::remove_file(pair.worker.root.join(".lvk/local/large"))?;
    for i in 0..2000 {
        put(
            pair.worker.root.join(format!(".lvk/local/many/{i}")),
            &bytes[i * 4096..][..4096],
        );
    }
    tick(&pairs, "many")?;
    fs::remove_dir_all(pair.worker.root.join(".lvk/local/many"))?;
    tick(&pairs, "delete")?;
    let request = Uuid::new_v4();
    let tip = run(&pairs, "final", "worker", |_, pair| {
        capture(&pair.worker, Some(request))
    })?
    .pop()
    .unwrap();
    run(&pairs, "final", "main", |_, pair| {
        assert!(applied(&pair.main, true)?.is_some());
        assert!(reuse_tree(&pair.main, request, &tip)?);
        receive_final(&pair.main, &tip, request)
    })?;
    let storage = || {
        for side in [&pair.worker, &pair.main] {
            let out = Command::new("du")
                .args(["-sB1", "."])
                .current_dir(&side.store)
                .output()
                .unwrap();
            println!("bytes {}", String::from_utf8(out.stdout).unwrap().trim());
        }
    };
    storage();
    run(&pairs, "gc", "both", |_, pair| {
        let id = compact_tip(&pair.worker, request)?;
        compact_applied(&pair.main, request, &id)?;
        collect_garbage(&pair.worker, &id)?;
        collect_garbage(&pair.main, &id)
    })?;
    storage();
    Ok(())
}
