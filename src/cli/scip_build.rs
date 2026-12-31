//! One run of an external SCIP indexer.
//!
//! It can take minutes and gigabytes, and be cut off at any time. An indexer
//! creates its file when it starts, and a file that is there passes for a fresh
//! index. So it writes to a file of its own, which gets the name of the index
//! only when the index is complete and in the graph.

use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

/// How long a run that nobody waits for may take. `scip-python` took 9 minutes
/// for 780 files; more than an hour is a project the graph isn't made for.
pub(crate) const LIMIT: Duration = Duration::from_secs(60 * 60);
/// After a failure a session start doesn't try again for so long.
pub(crate) const WAIT_AFTER_FAILURE: Duration = Duration::from_secs(24 * 60 * 60);

/// Beside the database.
const FOLDER: &str = "scip-unfinished";

/// An index in the making. What there is of it goes when this is dropped.
#[derive(Debug)]
pub(crate) struct Build {
    /// Where the index belongs.
    pub(crate) out_path: PathBuf,
    /// Where the indexer writes. The name is that of the index: `scip-java` goes
    /// by its ending.
    pub(crate) path: PathBuf,
    note: Option<Note>,
}

impl Build {
    /// Of the index at `out_path`. Another process has another file. Without a
    /// `note`, nobody hears of a failure later.
    pub(crate) fn new(axil_dir: &Path, out_path: &Path, note: Option<Note>) -> io::Result<Self> {
        let folder = axil_dir.join(FOLDER);
        remove_abandoned(&folder);
        let own = folder.join(std::process::id().to_string());
        std::fs::create_dir_all(&own)?;
        let path = own.join(out_path.file_name().unwrap_or_default());
        // An index of an earlier run with this process id.
        let _ = std::fs::remove_file(&path);
        Ok(Self {
            out_path: out_path.to_path_buf(),
            path,
            note,
        })
    }

    /// The index is complete: from now on it is the one of its project.
    pub(crate) fn finish(&self) -> io::Result<()> {
        if let Some(dir) = self.out_path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        match std::fs::rename(&self.path, &self.out_path) {
            // The user can want the index on another disk.
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                copy_whole(&self.path, &self.out_path)?;
            }
            done => done?,
        }
        if let Some(note) = &self.note {
            let _ = std::fs::remove_file(&note.path);
        }
        Ok(())
    }

    /// There is no new index, for the reason `error`. The old one stays. Until
    /// `wait` is over, [`Note::failed_lately`] says so.
    pub(crate) fn fail(&self, error: &str, wait: Duration) {
        if let Some(note) = &self.note {
            let retry_at = now().saturating_add(wait.as_secs());
            let failure = json!({
                "project": note.project,
                "error": error,
                "retry_at": retry_at,
            });
            let _ = std::fs::write(&note.path, failure.to_string());
        }
    }
}

impl Drop for Build {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        // The folders, unless something else is in them.
        for folder in self.path.ancestors().skip(1).take(2) {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

/// Where it is written down that the last build of an index failed.
#[derive(Debug)]
pub(crate) struct Note {
    path: PathBuf,
    project: String,
}

impl Note {
    /// For the index at `out_path` of the `language` project in `dir`. Other
    /// projects can have had their index at the same place.
    pub(crate) fn new(axil_dir: &Path, out_path: &Path, language: &str, dir: &Path) -> Self {
        let mut name = out_path.file_name().unwrap_or_default().to_os_string();
        name.push(".failed.json");
        // One directory has many paths.
        let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        Self {
            path: axil_dir.join(FOLDER).join(name),
            project: format!("{language} {}", dir.display()),
        }
    }

    /// Why the index isn't to be tried again yet, if the last build failed: the
    /// error, and the seconds until then.
    pub(crate) fn failed_lately(&self) -> Option<(String, u64)> {
        let failure: Value = serde_json::from_slice(&std::fs::read(&self.path).ok()?).ok()?;
        let wait = failure["retry_at"].as_u64()?.checked_sub(now())?;
        let error = failure["error"].as_str().unwrap_or_default().to_string();
        (wait > 0 && failure["project"] == self.project.as_str()).then_some((error, wait))
    }
}

/// Copy `from` to `to`, where the old file stays until all of the new one is
/// there.
fn copy_whole(from: &Path, to: &Path) -> io::Result<()> {
    let mut part = to.as_os_str().to_os_string();
    part.push(format!(".{}.part", std::process::id()));
    let part = PathBuf::from(part);
    let copied = std::fs::copy(from, &part).and_then(|_| std::fs::rename(&part, to));
    if copied.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    copied
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs())
}

/// Remove what runs that were cut off have left in `folder`, and the notes that
/// nobody goes by any more. No run takes a day.
fn remove_abandoned(folder: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        let age = super::scip_detect::age_secs(&path);
        let is_old = age.is_some_and(|age| age > WAIT_AFTER_FAILURE.as_secs());
        if is_old && path.is_dir() {
            let _ = std::fs::remove_dir_all(path);
        } else if is_old && !is_awaited(&path) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Whether the note at `path` still keeps a project from being tried.
fn is_awaited(path: &Path) -> bool {
    let failure = std::fs::read(path).ok();
    let failure = failure.and_then(|failure| serde_json::from_slice::<Value>(&failure).ok());
    failure.is_some_and(|failure| failure["retry_at"].as_u64() > Some(now()))
}

/// The turn to run indexers. One process of this user has it at a time: an indexer
/// takes gigabytes, and with one for each open project all else on the computer
/// waits, the agent too. It goes with the process, however it ends.
#[derive(Debug)]
pub(crate) struct Turn {
    _file: Option<File>,
}

impl Turn {
    /// Wait until nobody else has it. Where there can be no lock, nobody waits.
    pub(crate) fn wait() -> Self {
        Self::take(|file| file.lock().is_ok())
    }

    /// Take it if nobody has it. Whoever runs an indexer by hand doesn't wait.
    pub(crate) fn if_free() -> Self {
        Self::take(|file| !matches!(file.try_lock(), Err(TryLockError::WouldBlock)))
    }

    fn take(lock: impl FnOnce(&File) -> bool) -> Self {
        let file = turn_file().and_then(|path| {
            std::fs::create_dir_all(path.parent()?).ok()?;
            let mut options = File::options();
            let file = options.create(true).truncate(false).write(true).open(path);
            file.ok()
        });
        Self {
            _file: file.filter(lock),
        }
    }
}

/// Beside the models, which all projects share as well.
fn turn_file() -> Option<PathBuf> {
    Some(axildb::home_dir()?.join(".axil").join("indexer.lock"))
}

/// Run `cmd` to its end and return what it wrote. After `limit` it is stopped
/// with all it has started, and the error is [`io::ErrorKind::TimedOut`]. With a
/// limit nobody waits for it, so it lets other programs go first.
pub(crate) fn run(cmd: &mut Command, limit: Option<Duration>) -> io::Result<Output> {
    let Some(limit) = limit else {
        return cmd.output();
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        // SAFETY: between fork and exec only code may run that needs no memory and
        // no lock. `nice` just asks the system for its priority and sets another.
        // It may fail: then the program runs as any other.
        unsafe {
            cmd.pre_exec(|| {
                libc::nice(10);
                Ok(())
            });
        }
    }
    // What the program starts gets the same.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        cmd.creation_flags(BELOW_NORMAL_PRIORITY_CLASS);
    }
    let cmd = cmd.stdin(Stdio::null());
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    // Read while it runs: a program waits when nobody empties a full pipe.
    let stdout = child.stdout.take().map(Written::new);
    let stderr = child.stderr.take().map(Written::new);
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
    let until = Instant::now() + Duration::from_secs(5);
    let all = |written: Option<Written>| written.map(|w| w.until(until)).unwrap_or_default();
    Ok(Output {
        status,
        stdout: all(stdout),
        stderr: all(stderr),
    })
}

/// What a process writes to a pipe.
struct Written {
    text: Arc<Mutex<Vec<u8>>>,
    /// Closed when the pipe is.
    end: mpsc::Receiver<()>,
}

impl Written {
    fn new(mut pipe: impl io::Read + Send + 'static) -> Self {
        let text = Arc::new(Mutex::new(Vec::new()));
        let (sender, end) = mpsc::channel();
        let copy = Arc::clone(&text);
        std::thread::spawn(move || {
            let _sender = sender;
            let mut part = [0; 8192];
            loop {
                let size = match pipe.read(&mut part) {
                    Ok(0) => return,
                    Ok(size) => size,
                    // A signal came. The process is still writing.
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => return,
                };
                let Ok(mut text) = copy.lock() else { return };
                text.extend_from_slice(&part[..size]);
            }
        });
        Self { text, end }
    }

    /// All of it, or what there is at `until`.
    fn until(self, until: Instant) -> Vec<u8> {
        let _ = self
            .end
            .recv_timeout(until.saturating_duration_since(Instant::now()));
        let text = self.text.lock().map(|mut text| std::mem::take(&mut *text));
        text.unwrap_or_default()
    }
}

/// Stop the process `id` and those it has started. An indexer from npm is a
/// script that starts the real one, which would go on without it.
#[cfg(unix)]
fn stop(id: u32) {
    if let Ok(group @ 2..) = libc::pid_t::try_from(id) {
        // SAFETY: sends a signal and touches no memory. The process leads a group
        // of its own, and isn't waited for yet, so its id is no other's.
        unsafe { libc::kill(-group, libc::SIGKILL) };
    }
}

#[cfg(windows)]
fn stop(id: u32) {
    let mut cmd = Command::new("taskkill");
    let cmd = cmd.args(["/T", "/F", "/PID", &id.to_string()]);
    let cmd = cmd.stdin(Stdio::null()).stdout(Stdio::null());
    let _ = cmd.stderr(Stdio::null()).status();
}

#[cfg(not(any(unix, windows)))]
fn stop(_id: u32) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(dir: &Path) -> Note {
        Note::new(dir, &dir.join("index.scip"), "go", dir)
    }

    fn build(dir: &Path) -> Build {
        Build::new(dir, &dir.join("index.scip"), Some(note(dir))).unwrap()
    }

    #[test]
    fn an_index_gets_its_name_only_when_it_is_complete() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let out_path = dir.join("index.scip");
        let first = build(dir);
        assert_eq!(first.path.file_name(), out_path.file_name());
        std::fs::write(&first.path, "half").unwrap();
        assert!(!out_path.exists());
        drop(first);
        assert!(!out_path.exists() && !dir.join(FOLDER).exists());

        // An index of before stays until there is a new one.
        std::fs::write(&out_path, "old").unwrap();
        let second = build(dir);
        std::fs::write(&second.path, "half").unwrap();
        second.fail("no memory", Duration::from_secs(100));
        drop(second);
        assert_eq!(std::fs::read(&out_path).unwrap(), b"old");
        let (error, wait) = note(dir).failed_lately().unwrap();
        assert!(error == "no memory" && (90..=100).contains(&wait), "{wait}");

        let third = build(dir);
        std::fs::write(&third.path, "new").unwrap();
        third.finish().unwrap();
        drop(third);
        assert_eq!(std::fs::read(&out_path).unwrap(), b"new");
        assert_eq!(note(dir).failed_lately(), None);
        assert!(!dir.join(FOLDER).exists());
    }

    #[test]
    fn a_failure_counts_for_its_project_alone_and_for_a_while() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        build(dir).fail("no memory", Duration::from_secs(100));
        assert!(note(dir).failed_lately().is_some());
        let out_path = dir.join("index.scip");
        for (language, project) in [("rust", dir.to_path_buf()), ("go", dir.join("api"))] {
            let other = Note::new(dir, &out_path, language, &project);
            assert_eq!(other.failed_lately(), None, "{language}");
        }
        build(dir).fail("no memory", Duration::ZERO);
        assert_eq!(note(dir).failed_lately(), None);

        // An index that belongs elsewhere leaves nothing behind.
        let elsewhere = tempfile::tempdir().unwrap();
        let place = elsewhere.path().join("sub").join("my.scip");
        let build = Build::new(&dir.join(".axil"), &place, None).unwrap();
        build.fail("no memory", Duration::from_secs(100));
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        std::fs::write(&build.path, "new").unwrap();
        build.finish().unwrap();
        drop(build);
        assert_eq!(std::fs::read(&place).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(dir.join(".axil")).unwrap().count(), 0);
    }

    #[test]
    fn a_copy_replaces_the_index_only_when_it_is_whole() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("a.scip"), dir.path().join("b.scip"));
        std::fs::write(&to, "old").unwrap();
        assert!(copy_whole(&from, &to).is_err());
        assert_eq!(std::fs::read(&to).unwrap(), b"old");
        std::fs::write(&from, "new").unwrap();
        copy_whole(&from, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_signal_does_not_end_the_reading() {
        struct Pipe(Vec<io::Result<&'static [u8]>>);
        impl io::Read for Pipe {
            fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
                let part = self.0.pop().unwrap_or(Ok(b""))?;
                to[..part.len()].copy_from_slice(part);
                Ok(part.len())
            }
        }
        let signal = Err(io::ErrorKind::Interrupted.into());
        let pipe = Pipe(vec![Ok(b"memory"), signal, Ok(b"no ")]);
        let until = Instant::now() + Duration::from_secs(60);
        assert_eq!(Written::new(pipe).until(until), b"no memory");
    }

    #[test]
    fn what_was_left_behind_goes_after_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let left = dir.join(FOLDER).join("0");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::write(left.join("index.scip"), "half").unwrap();
        let (gone, awaited) = (dir.join(FOLDER).join("a"), dir.join(FOLDER).join("b"));
        std::fs::write(&gone, r#"{"retry_at":1}"#).unwrap();
        std::fs::write(&awaited, format!(r#"{{"retry_at":{}}}"#, now() + 1000)).unwrap();
        drop(build(dir));
        assert!(left.exists(), "it may still run");
        assert!(gone.exists());

        let old = SystemTime::now() - 2 * WAIT_AFTER_FAILURE;
        for path in [&gone, &awaited] {
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(old).unwrap();
        }
        // Windows doesn't open a folder like that.
        #[cfg(unix)]
        std::fs::File::open(&left)
            .unwrap()
            .set_modified(old)
            .unwrap();
        drop(build(dir));
        assert!(!gone.exists() && awaited.exists());
        #[cfg(unix)]
        assert!(!left.exists());
    }

    /// A script in `dir` that does `windows` or `unix`.
    fn script(dir: &Path, name: &str, windows: &str, unix: &str) -> Command {
        let (shell, flag, text, end) = if cfg!(windows) {
            ("cmd", "/c", windows, ".cmd")
        } else {
            ("sh", "-e", unix, ".sh")
        };
        let path = dir.join(format!("{name}{end}"));
        std::fs::write(&path, text).unwrap();
        let mut cmd = Command::new(shell);
        cmd.arg(flag).arg(path).current_dir(dir);
        cmd
    }

    #[test]
    fn a_run_that_takes_too_long_is_stopped_with_all_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        // The one that is started writes to a file when three seconds are over.
        script(
            dir,
            "inner",
            "@ping -n 4 127.0.0.1 >nul\r\n@echo x> end\r\n",
            "sleep 3\necho x > end\n",
        );
        let mut outer = script(
            dir,
            "outer",
            "@cmd /c .\\inner.cmd\r\n",
            "sh inner.sh\ntrue\n",
        );
        let error = run(&mut outer, Some(Duration::from_secs(1))).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        std::thread::sleep(Duration::from_secs(4));
        assert!(!dir.join("end").exists(), "it went on");
        // So that the test can tell: without a limit it gets there.
        assert!(run(&mut outer, None).unwrap().status.success());
        assert!(dir.join("end").exists());
    }

    #[test]
    fn a_run_within_its_time_returns_what_it_wrote() {
        let dir = tempfile::tempdir().unwrap();
        // More than a pipe holds.
        let mut cmd = script(
            dir.path(),
            "a",
            "@for /l %%i in (1,1,9000) do @echo line %%i\r\n@echo no memory 1>&2\r\n@exit 3\r\n",
            "i=0\nwhile [ $i -lt 9000 ]; do echo line $i; i=$((i+1)); done\necho no memory >&2\nexit 3\n",
        );
        let output = run(&mut cmd, Some(Duration::from_secs(60))).unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stdout.split(|b| *b == b'\n').count(), 9_001);
        assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), "no memory");
    }

    /// A start by the program itself, as most indexers from npm have, gets the
    /// same as the program.
    #[test]
    fn a_run_nobody_waits_for_lets_others_go_first() {
        let dir = tempfile::tempdir().unwrap();
        let priority = |limit| {
            let mut cmd = script(
                dir.path(),
                "a",
                "@powershell -NoProfile -Command \"(Get-Process -Id $PID).PriorityClass\"\r\n",
                "sh -c 'ps -o nice= -p $$'\n",
            );
            let output = run(&mut cmd, limit).unwrap();
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };
        let (usual, low) = (priority(None), priority(Some(Duration::from_secs(60))));
        #[cfg(windows)]
        assert!(low == "BelowNormal", "{low} instead of {usual}");
        #[cfg(unix)]
        {
            let nice = |priority: &str| priority.parse::<i32>().unwrap();
            // 19 is as low as it gets.
            let (usual, low) = (nice(&usual), nice(&low));
            assert!(low > usual || usual >= 19, "{low} instead of {usual}");
        }
    }

    /// A build server goes on and has the pipes open.
    #[cfg(unix)]
    #[test]
    fn what_a_run_wrote_counts_though_something_it_started_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = script(
            dir.path(),
            "a",
            "",
            "sleep 20 &\necho no memory >&2\nexit 3\n",
        );
        let started = Instant::now();
        let output = run(&mut cmd, Some(Duration::from_secs(60))).unwrap();
        assert!(started.elapsed() < Duration::from_secs(15));
        assert_eq!(String::from_utf8_lossy(&output.stderr).trim(), "no memory");
    }
}
