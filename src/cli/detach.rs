//! Starting a copy of `axil` that outlives the command that started it.
//!
//! Hooks may not wait for slow work (an index run, a SCIP refresh,
//! maintenance), so they leave it to a process of its own.

use std::fs::{File, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};

/// Where a detached process writes. Its input is always empty: what a hook's
/// caller waits on must not stay open in a process nobody waits for. A
/// relative path is relative to this process, not to the one it starts.
pub(crate) enum Log<'a> {
    /// Both streams, after what the file holds already.
    Append(&'a Path),
    /// Errors only, in place of what the file held.
    Errors(&'a Path),
}

impl Log<'_> {
    /// Opened here and not by what is started, so that a file nobody can write
    /// to is this process's error to report.
    #[cfg_attr(not(any(unix, windows)), allow(dead_code))]
    fn open(&self) -> std::io::Result<File> {
        let mut file = OpenOptions::new();
        file.create(true);
        match self {
            Log::Append(log) => file.append(true).open(log),
            Log::Errors(log) => file.write(true).truncate(true).open(log),
        }
    }
}

/// Run `exe` with `args` in `cwd` and leave it running. Returns its process id.
///
/// Through `nohup`, in a process group of its own: a child started directly
/// was seen dying with its parent, group or not.
#[cfg(unix)]
pub(crate) fn spawn_detached(
    exe: &Path,
    args: &[String],
    cwd: &Path,
    log: Log<'_>,
) -> std::io::Result<u32> {
    use std::os::unix::process::CommandExt;

    fn quoted(s: &str) -> String {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
    let mut parts = vec!["nohup".to_string(), quoted(&exe.to_string_lossy())];
    parts.extend(args.iter().map(|arg| quoted(arg)));
    let stdout = match log {
        Log::Append(_) => ">&2",
        Log::Errors(_) => ">/dev/null",
    };
    parts.push(format!("{stdout} </dev/null & echo $!"));
    // The shell prints the process id and exits at once. The log is its
    // standard error, which the process inherits.
    let shell = Command::new("sh")
        .arg("-c")
        .arg(parts.join(" "))
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stderr(log.open()?)
        .process_group(0)
        .output()?;
    String::from_utf8_lossy(&shell.stdout)
        .trim()
        .parse()
        .map_err(|_| std::io::Error::other("the shell did not start the process"))
}

/// Run `exe` with `args` in `cwd` and leave it running. Returns its process id.
///
/// Started directly, not through a shell: Windows has none to count on, and
/// Git's `sh` halves the backslashes at the start of a `\\?\D:\…` or
/// `\\server\…` path, which then names nothing.
#[cfg(windows)]
pub(crate) fn spawn_detached(
    exe: &Path,
    args: &[String],
    cwd: &Path,
    log: Log<'_>,
) -> std::io::Result<u32> {
    use std::os::windows::process::CommandExt;

    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    // A console without a window, which the programs it runs (indexers) then
    // share. Detached from any console, each of those would open a window.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let stderr = log.open()?;
    let stdout: Stdio = match log {
        Log::Append(_) => stderr.try_clone()?.into(),
        Log::Errors(_) => Stdio::null(),
    };
    let child = Command::new(exe)
        .args(args)
        .current_dir(cwd)
        .creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .spawn()?;
    Ok(child.id())
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn spawn_detached(
    _exe: &Path,
    _args: &[String],
    _cwd: &Path,
    _log: Log<'_>,
) -> std::io::Result<u32> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// Keep what this process was given by the one that started it, its standard
/// streams first of all, out of the processes it starts.
///
/// On Windows a child gets every handle its parent may pass on, whatever its
/// own streams are set to. A detached process would then hold a hook's output
/// open, and the agent, which reads that until it closes, would wait for the
/// whole background run. The streams alone are not enough: PowerShell, which
/// Codex starts hooks with, passes on its own beside them, and nothing says
/// under which number. Streams a command is told to inherit still work:
/// `Command` passes on a copy it makes for that.
///
/// To be called before there are other threads, which could be starting a
/// process with such a copy.
pub(crate) fn keep_handles_to_ourselves() {
    #[cfg(windows)]
    {
        use std::os::windows::io::RawHandle;

        const HANDLE_FLAG_INHERIT: u32 = 1;
        /// Handles are multiples of this.
        const STEP: usize = 4;
        /// Where to stop if some handle is never met.
        const LAST: usize = 1 << 16;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> RawHandle;
            fn GetProcessHandleCount(process: RawHandle, count: *mut u32) -> i32;
            fn GetHandleInformation(handle: RawHandle, flags: *mut u32) -> i32;
            fn SetHandleInformation(handle: RawHandle, mask: u32, flags: u32) -> i32;
        }
        let mut left = 0;
        // SAFETY: the calls write only to the two numbers they are given. A
        // number that is no handle is refused, which changes nothing.
        unsafe {
            GetProcessHandleCount(GetCurrentProcess(), &mut left);
            for number in (STEP..LAST).step_by(STEP) {
                if left == 0 {
                    break;
                }
                let handle = number as RawHandle;
                let mut flags = 0;
                if GetHandleInformation(handle, &mut flags) != 0 {
                    left -= 1;
                    if flags & HANDLE_FLAG_INHERIT != 0 {
                        SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Names the part of [`nobody_waits_for_a_detached_process`] a copy of the
    /// test runner plays.
    const ROLE: &str = "AXIL_TEST_DETACH_ROLE";
    const SLEEP: Duration = Duration::from_secs(20);

    /// This test runner again, running only `test`.
    fn runner(test: &str) -> (std::path::PathBuf, Vec<String>) {
        let args = ["--nocapture", "--exact", test].map(String::from).to_vec();
        (std::env::current_exe().unwrap(), args)
    }

    /// Not a test of its own: the command a hook runs, and what that leaves
    /// behind.
    #[test]
    fn play_a_role() {
        match std::env::var(ROLE).as_deref() {
            Ok("starter") => {
                keep_handles_to_ourselves();
                std::env::set_var(ROLE, "sleeper");
                let (exe, args) = runner("detach::tests::play_a_role");
                let cwd = std::env::current_dir().unwrap();
                let pid = spawn_detached(&exe, &args, &cwd, Log::Append(&cwd.join("log")));
                println!("started {}", pid.unwrap());
            }
            Ok("sleeper") => std::thread::sleep(SLEEP),
            _ => {}
        }
    }

    #[test]
    fn nobody_waits_for_a_detached_process() {
        let (exe, args) = runner("detach::tests::play_a_role");
        let mut starter = Command::new(exe);
        starter.args(args);
        nobody_waits_for_what_is_left_by(starter);
    }

    /// Codex starts hooks this way. PowerShell passes its own output on beside
    /// the one it gives the command, under a number the command doesn't know.
    #[test]
    #[cfg(windows)]
    fn nobody_waits_for_a_detached_process_behind_powershell() {
        let (exe, args) = runner("detach::tests::play_a_role");
        let mut shell = Command::new("powershell.exe");
        let line = format!("& '{}' {}", exe.display(), args.join(" "));
        shell.args(["-NoProfile", "-Command", &line]);
        nobody_waits_for_what_is_left_by(shell);
    }

    /// `starter` leaves a [`play_a_role`] sleeper behind.
    fn nobody_waits_for_what_is_left_by(mut starter: Command) {
        let dir = tempfile::tempdir().unwrap();
        let start = Instant::now();
        // Reads both streams until they close, as an agent does with a hook's.
        let out = starter
            .env(ROLE, "starter")
            .current_dir(dir.path())
            .output()
            .unwrap();
        let took = start.elapsed();
        let text = String::from_utf8_lossy(&out.stdout);
        let pid = text.split("started ").nth(1).map(|rest| {
            let digits = rest.chars().take_while(char::is_ascii_digit);
            digits.collect::<String>()
        });
        let pid = pid.unwrap_or_else(|| panic!("nothing was started: {text}"));
        // The sleeper's directory can't be removed on Windows while it runs.
        let stop = if cfg!(windows) {
            Command::new("taskkill").args(["/F", "/PID", &pid]).output()
        } else {
            Command::new("kill").arg(&pid).output()
        };
        assert!(
            stop.unwrap().status.success(),
            "process {pid} was not running"
        );
        assert!(took < SLEEP / 2, "waited {took:?}");
    }

    /// Not a test of its own: what [`a_detached_process_gets_its_arguments_unchanged`]
    /// starts. Prints the names it was given beyond its own.
    #[test]
    fn echo_arguments() {
        if std::env::args().any(|arg| arg == "--exact") && std::env::args().len() > 4 {
            for arg in std::env::args().skip(4) {
                println!("got [{arg}]");
            }
        }
    }

    #[test]
    fn a_detached_process_gets_its_arguments_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("it's a log.txt");
        std::fs::write(&log, "before\n").unwrap();
        let sent = [
            r"\\?\D:\some dir\memory.axil",
            r"\\server\share\memory.axil",
            "it's $HOME `x`",
            "/plain/path",
        ];
        // The test runner takes extra names as filters that match nothing.
        let (exe, mut args) = runner("detach::tests::echo_arguments");
        args.extend(sent.map(String::from));
        // A log that can't be written to starts nothing.
        for log in [Log::Append(dir.path()), Log::Errors(dir.path())] {
            assert!(spawn_detached(&exe, &args, dir.path(), log).is_err());
        }
        let pid = spawn_detached(&exe, &args, dir.path(), Log::Append(&log)).unwrap();
        assert_ne!(pid, 0);

        let deadline = Instant::now() + Duration::from_secs(30);
        let text = loop {
            let text = std::fs::read_to_string(&log).unwrap();
            if text.contains("test result") || Instant::now() > deadline {
                break text;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(text.starts_with("before\n"), "{text}");
        for arg in sent {
            assert!(text.contains(&format!("got [{arg}]")), "{arg}: {text}");
        }
    }
}
