//! One run of an external SCIP indexer.
//!
//! It can take minutes and gigabytes, and be cut off at any time. An indexer
//! creates its file when it starts, and a file that is there passes for a fresh
//! index. So it writes to a file of its own, which gets the name of the index
//! only when the index is complete and in the graph.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

/// How long a run that nobody waits for may take. `scip-python` took 9 minutes
/// for 780 files; more than an hour is a project the graph isn't made for.
pub(crate) const LIMIT: Duration = Duration::from_secs(60 * 60);
/// After a failure a session start doesn't try again for so long.
pub(crate) const WAIT_AFTER_FAILURE: Duration = Duration::from_secs(24 * 60 * 60);

/// Beside the indexes.
const FOLDER: &str = "scip-unfinished";

/// An index in the making.
#[derive(Debug, Clone)]
pub(crate) struct Build {
    /// Where the index belongs.
    pub(crate) out_path: PathBuf,
    /// Where the indexer writes. The name is that of the index: `scip-java` goes
    /// by its ending.
    pub(crate) path: PathBuf,
}

impl Build {
    /// Of the index at `out_path`. Another process has another file.
    pub(crate) fn new(out_path: &Path) -> io::Result<Self> {
        let folder = folder(out_path);
        remove_abandoned(&folder);
        let own = folder.join(std::process::id().to_string());
        std::fs::create_dir_all(&own)?;
        let path = own.join(out_path.file_name().unwrap_or_default());
        // An index of an earlier run with this process id.
        let _ = std::fs::remove_file(&path);
        Ok(Self {
            out_path: out_path.to_path_buf(),
            path,
        })
    }

    /// The index is complete: from now on it is the one of its project.
    pub(crate) fn finish(&self) -> io::Result<()> {
        std::fs::rename(&self.path, &self.out_path)?;
        let _ = std::fs::remove_file(note(&self.out_path));
        self.clean();
        Ok(())
    }

    /// There is no new index, for the reason `error`. The old one stays. Until
    /// `wait` is over, [`failed_lately`] says so.
    pub(crate) fn fail(&self, error: &str, wait: Duration) {
        let _ = std::fs::remove_file(&self.path);
        if wait.is_zero() {
            let _ = std::fs::remove_file(note(&self.out_path));
        } else {
            let retry_at = now().saturating_add(wait.as_secs());
            let failure = json!({ "error": error, "retry_at": retry_at });
            let _ = std::fs::write(note(&self.out_path), failure.to_string());
        }
        self.clean();
    }

    /// The folders, unless something else is in them.
    fn clean(&self) {
        for folder in self.path.ancestors().skip(1).take(2) {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

/// Why the index at `out_path` isn't to be tried again yet, if the last run for
/// it failed: the error, and the seconds until then.
pub(crate) fn failed_lately(out_path: &Path) -> Option<(String, u64)> {
    let failure = std::fs::read(note(out_path)).ok()?;
    let failure: Value = serde_json::from_slice(&failure).ok()?;
    let wait = failure["retry_at"].as_u64()?.checked_sub(now())?;
    let error = failure["error"].as_str().unwrap_or_default().to_string();
    (wait > 0).then_some((error, wait))
}

fn folder(out_path: &Path) -> PathBuf {
    out_path.with_file_name(FOLDER)
}

fn note(out_path: &Path) -> PathBuf {
    let mut name = out_path.file_name().unwrap_or_default().to_os_string();
    name.push(".failed.json");
    folder(out_path).join(name)
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs())
}

/// Remove what runs that were cut off have left in `folder`. No run takes a day.
fn remove_abandoned(folder: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let age = super::scip_detect::age_secs(&entry.path());
        let is_old = age.is_some_and(|age| age > WAIT_AFTER_FAILURE.as_secs());
        if is_old && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Run `cmd` to its end and return what it wrote. After `limit` it is stopped
/// with all it has started, and the error is [`io::ErrorKind::TimedOut`].
pub(crate) fn run(cmd: &mut Command, limit: Option<Duration>) -> io::Result<Output> {
    let Some(limit) = limit else {
        return cmd.output();
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let cmd = cmd.stdin(Stdio::null());
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    // Read while it runs: a program waits when nobody empties a full pipe.
    let stdout = child.stdout.take().map(read_all);
    let stderr = child.stderr.take().map(read_all);
    let until = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= until {
            stop(child.id());
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    // A process that it leaves behind, such as a build server, can keep the pipes
    // open for ever.
    let written = |output: Option<mpsc::Receiver<Vec<u8>>>| {
        let output = output.and_then(|output| output.recv_timeout(Duration::from_secs(5)).ok());
        output.unwrap_or_default()
    };
    Ok(Output {
        status,
        stdout: written(stdout),
        stderr: written(stderr),
    })
}

fn read_all(mut pipe: impl io::Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut all = Vec::new();
        let _ = pipe.read_to_end(&mut all);
        let _ = sender.send(all);
    });
    receiver
}

/// Stop the process `id` and those it has started. An indexer from npm is a
/// script that starts the real one, which would go on without it.
fn stop(id: u32) {
    #[cfg(windows)]
    let mut cmd = Command::new("taskkill");
    #[cfg(windows)]
    cmd.args(["/T", "/F", "/PID", &id.to_string()]);
    #[cfg(not(windows))]
    let mut cmd = Command::new("kill");
    #[cfg(not(windows))]
    cmd.args(["-KILL", "--", &format!("-{id}")]);
    let cmd = cmd.stdin(Stdio::null()).stdout(Stdio::null());
    let _ = cmd.stderr(Stdio::null()).status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_index_gets_its_name_only_when_it_is_complete() {
        let dir = tempfile::tempdir().unwrap();
        let out_path = dir.path().join("index.scip");
        let build = Build::new(&out_path).unwrap();
        assert_eq!(build.path.file_name(), out_path.file_name());
        std::fs::write(&build.path, "half").unwrap();
        assert!(!out_path.exists());

        build.fail("no memory", Duration::from_secs(100));
        assert!(!out_path.exists() && !build.path.exists());
        let (error, wait) = failed_lately(&out_path).unwrap();
        assert!(error == "no memory" && (90..=100).contains(&wait), "{wait}");
        build.fail("no memory", Duration::ZERO);
        assert_eq!(failed_lately(&out_path), None);
        assert!(!folder(&out_path).exists());

        // An index of before stays until there is a new one.
        std::fs::write(&out_path, "old").unwrap();
        let build = Build::new(&out_path).unwrap();
        build.fail("no memory", Duration::from_secs(100));
        assert_eq!(std::fs::read(&out_path).unwrap(), b"old");
        let build = Build::new(&out_path).unwrap();
        std::fs::write(&build.path, "new").unwrap();
        build.finish().unwrap();
        assert_eq!(std::fs::read(&out_path).unwrap(), b"new");
        assert_eq!(failed_lately(&out_path), None);
        assert!(!folder(&out_path).exists());
    }

    #[test]
    fn what_a_run_that_was_cut_off_has_left_goes_after_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let out_path = dir.path().join("index.scip");
        let left = folder(&out_path).join("0");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::write(left.join("index.scip"), "half").unwrap();
        Build::new(&out_path).unwrap();
        assert!(left.exists(), "it may still run");
        #[cfg(unix)]
        {
            let old = SystemTime::now() - Duration::from_secs(2 * 24 * 60 * 60);
            std::fs::File::open(&left)
                .unwrap()
                .set_modified(old)
                .unwrap();
            Build::new(&out_path).unwrap();
            assert!(!left.exists());
        }
    }

    /// Writes `said`, then goes on for ten seconds in a process of its own.
    fn slow(said: &str) -> Command {
        #[cfg(windows)]
        let (shell, script) = ("cmd", format!("echo {said}& ping -n 11 127.0.0.1"));
        #[cfg(windows)]
        let flag = "/c";
        #[cfg(not(windows))]
        let (shell, script) = ("sh", format!("echo {said}; sleep 10; true"));
        #[cfg(not(windows))]
        let flag = "-c";
        let mut cmd = Command::new(shell);
        cmd.args([flag, &script]);
        cmd
    }

    #[test]
    fn a_run_that_takes_too_long_is_stopped_with_all_it_started() {
        let started = Instant::now();
        let error = run(&mut slow("hello"), Some(Duration::from_millis(300))).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(8));
    }

    #[test]
    fn a_run_within_its_time_returns_what_it_wrote() {
        // More than a pipe holds.
        #[cfg(windows)]
        let mut cmd = Command::new("cmd");
        #[cfg(windows)]
        cmd.args(["/c", "(for /l %i in (1,1,9000) do @echo line %i)& exit 3"]);
        #[cfg(not(windows))]
        let mut cmd = Command::new("sh");
        #[cfg(not(windows))]
        cmd.args([
            "-c",
            "i=0; while [ $i -lt 9000 ]; do echo line $i; i=$((i+1)); done; exit 3",
        ]);
        let output = run(&mut cmd, Some(Duration::from_secs(60))).unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stdout.split(|b| *b == b'\n').count(), 9_001);
    }
}
