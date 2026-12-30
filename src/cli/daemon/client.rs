//! Sending a command line to the database's daemon, and what a client does
//! with the answer.
//!
//! [`forward`] sends one command line to the daemon of the database it runs
//! on and reads what the daemon's run printed. It connects with the checks
//! every client makes ([`proto::connect`]) and sends the run request with
//! nothing before it: a daemon of another build answers `incompatible`
//! without running anything. It never reads `daemon.json`: no socket is no
//! daemon, and a socket nobody listens on is a dead one's.
//!
//! - The CLI ([`forward_cli`]) sends a hot command when `AXIL_DAEMON` is not
//!   `off` and a database resolves, and prints what the daemon's run
//!   printed. When the daemon does not run it, the command runs in this
//!   process as it would with no daemon, and its open asks the daemon to
//!   let go of the database ([`super::lease`]). A write whose connection
//!   broke after it was sent is not run again: the daemon may have run it.
//!   Nor is one whose output was too large to send back, which it ran.
//! - A hook's lookup ([`forward_lookup`]) is sent with the slow-query log
//!   off and a deadline. A daemon that ran it answers it; one that is not
//!   free to (the database leased or opening, the daemon shutting down)
//!   leaves the hook without context at once, except that a boot waits a
//!   while for a daemon opening the database. With no daemon, or a command
//!   it does not run, the hook runs its lookup in a child process, which
//!   leases as any command does. The child does not send its command to
//!   the daemon again, and waits for a lease only as long as the hook has
//!   left.
//!
//! A client of another build than the daemon's runs the command itself, so
//! a command runs only on the code of the binary it was typed into.

use std::path::Path;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::control::{self, Mode};
use super::exec;
use super::paths::RunDir;
use super::proto::{self, Identity, RunHeader, RunReply};
use crate::cli_io;
use crate::Cli;

/// How long the CLI waits for a daemon that is still opening the database,
/// or has every request slot taken, before it runs the command itself.
const CLI_STARTING_WAIT: Duration = Duration::from_secs(10);

/// How long the daemon may take to start a command the CLI sent, waiting
/// for the writer lock behind other writes, say; past it the daemon answers
/// that it expired, and has not run it. A read is given up on then too, and
/// runs in the CLI's own process; a write, which may have started, is
/// waited for however long it runs.
const CLI_ANSWER_WAIT: Duration = Duration::from_secs(300);

/// How long a hook's lookup may take: what the hook waits for the child
/// that runs it otherwise. A recall gives its own `--timeout-ms 1800` room.
const LOOKUP_DEADLINE: Duration = Duration::from_millis(2000);
const RECALL_DEADLINE: Duration = Duration::from_millis(2100);

/// How long a hook's boot may take in all, asking again while the daemon
/// opens the database: the first boot of a session may come right after
/// the daemon started.
const BOOT_WAIT: Duration = Duration::from_secs(8);

/// How much longer than its deadline a client waits for the answer, for
/// the reply to cross the socket.
const ANSWER_SLACK: Duration = Duration::from_millis(100);

/// Between two asks of a daemon that is opening the database or has every
/// request slot taken.
const RETRY_EVERY: Duration = Duration::from_millis(50);

/// What a command line sent to the database's daemon came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Forwarded {
    /// The daemon ran it: what it printed, in what order
    /// ([`cli_io::Captured::order`]), and its exit code.
    Served {
        exit: i32,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
        order: Vec<(bool, usize)>,
    },
    /// No daemon answers for the database.
    NoDaemon,
    /// Another process holds a lease on the database, or has it open
    /// without one.
    Leased,
    /// The daemon did not run it and wrote nothing, for this reason
    /// ([`RunReply::NotServed`]).
    NotServed(String),
    /// The client and the daemon don't match: `proto`, `build`, `features`
    /// or `env`.
    Incompatible(String),
    /// The daemon was still opening the database when the wait ran out.
    StartingTimeout,
    /// The daemon could not take it now: `stopping`, `overloaded`,
    /// `unavailable` (opening the database again), `expired` or `error`.
    Refused(&'static str),
    /// The connection broke. `sent` when the whole request had gone out,
    /// so the daemon may have run it.
    Lost { sent: bool },
}

/// How to send a command line.
#[derive(Debug, Clone)]
pub struct Opts {
    /// Whether the command may record a slow query in the database's log.
    pub slow_query_log: bool,
    /// How long each try may take, from sending the request to reading
    /// the answer; past it the daemon does not start the command. `None`
    /// waits as long as the command runs.
    pub deadline: Option<Duration>,
    /// How long to keep asking a daemon that answers it is opening the
    /// database, or has every request slot taken.
    pub starting_wait: Duration,
    /// When the answer must be in by, all tries included: no try's
    /// deadline runs past it.
    pub until: Option<Instant>,
    /// With no `deadline`: how long the daemon may take to start the
    /// command ([`CLI_ANSWER_WAIT`] for the CLI), past which it answers
    /// `expired` without running it. A read's answer is given up on then.
    pub start_wait: Duration,
    /// The command writes. With no `deadline`, its answer is then waited
    /// for however long it runs, once the daemon has it: a client that gave
    /// up could not tell whether it ran.
    pub writes: bool,
}

/// This process's identity, worked out once.
fn identity() -> Option<&'static Identity> {
    static IDENTITY: OnceLock<Option<Identity>> = OnceLock::new();
    IDENTITY.get_or_init(|| Identity::current().ok()).as_ref()
}

fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Whether a socket is where the daemon of the database at `db` listens.
/// No socket is no daemon; one that is there may still be a dead one's.
pub fn may_have_daemon(db: &Path) -> bool {
    cli_io::db_key(db).is_ok_and(|key| std::fs::symlink_metadata(RunDir::of(&key).socket()).is_ok())
}

/// Send the command line `argv` (program name first), run in `cwd` with
/// `stdin` piped in (`None`: stdin is a terminal), to the daemon of the
/// database at `db`, and return what came of it.
pub fn forward(
    db: &Path,
    argv: Vec<String>,
    cwd: &Path,
    stdin: Option<Vec<u8>>,
    opts: &Opts,
) -> Forwarded {
    let Ok(key) = cli_io::db_key(db) else {
        return Forwarded::NoDaemon;
    };
    let run = RunDir::of(&key);
    if std::fs::symlink_metadata(run.socket()).is_err() {
        return Forwarded::NoDaemon;
    }
    let Some(identity) = identity() else {
        return Forwarded::Incompatible("build".into());
    };
    let mut header = identity.header(argv, cwd, stdin.is_some());
    header.slow_query_log = opts.slow_query_log;
    let mut retry_until = Instant::now() + opts.starting_wait;
    if let Some(until) = opts.until {
        retry_until = retry_until.min(until);
    }
    let mut last = None;
    loop {
        let deadline = match opts.until {
            None => opts.deadline,
            Some(until) => {
                let left = until
                    .saturating_duration_since(Instant::now())
                    .saturating_sub(ANSWER_SLACK);
                if left < RETRY_EVERY {
                    return given_up(last);
                }
                Some(opts.deadline.map_or(left, |d| d.min(left)))
            }
        };
        match ask(&run, &mut header, stdin.as_deref(), deadline, opts) {
            Ask::Again(reply) if Instant::now() + RETRY_EVERY < retry_until => {
                last = Some(reply);
                thread::sleep(RETRY_EVERY);
            }
            Ask::Again(reply) => return given_up(Some(reply)),
            Ask::Done(forwarded) => return forwarded,
        }
    }
}

/// What asking came to when the time to ask ran out, after `last` (`None`:
/// before the first try).
fn given_up(last: Option<RunReply>) -> Forwarded {
    match last {
        Some(RunReply::Starting) => Forwarded::StartingTimeout,
        Some(RunReply::Overloaded) => Forwarded::Refused("overloaded"),
        Some(_) => Forwarded::Refused("unavailable"),
        None => Forwarded::Refused("expired"),
    }
}

enum Ask {
    /// The daemon is opening the database, is opening it again (after a
    /// change under its handle, `unavailable`), or has every slot taken.
    /// Each passes: a daemon that can't open its database stops.
    Again(RunReply),
    Done(Forwarded),
}

/// One try: connect, send, read the answer. With no `deadline`, the
/// daemon is given [`Opts::start_wait`] to start the command, and a write's
/// answer is waited for without a limit (see [`Opts::writes`]).
fn ask(
    run: &RunDir,
    header: &mut RunHeader,
    stdin: Option<&[u8]>,
    deadline: Option<Duration>,
    opts: &Opts,
) -> Ask {
    let start_by = deadline.unwrap_or(opts.start_wait);
    header.deadline_ms = Some(epoch_ms() + u64::try_from(start_by.as_millis()).unwrap_or(0));
    let wait = start_by + ANSWER_SLACK;
    // A socket nobody listens on, or one not to be trusted: the command
    // runs here, and its open says what is wrong when anything is.
    let Ok(mut stream) = proto::connect(run.socket(), wait) else {
        return Ask::Done(Forwarded::NoDaemon);
    };
    let sent = proto::write_json(&mut stream, &proto::Op::Run(header.clone()))
        .and_then(|()| stdin.map_or(Ok(()), |bytes| proto::write_frame(&mut stream, bytes)));
    if sent.is_err() {
        return Ask::Done(Forwarded::Lost { sent: false });
    }
    // The daemon answers `expired` for a write it has not started by then,
    // and otherwise once the write is done, however long that takes.
    if deadline.is_none() && opts.writes && stream.set_read_timeout(None).is_err() {
        return Ask::Done(Forwarded::Lost { sent: true });
    }
    let Ok(reply) = proto::read_json::<RunReply>(&mut stream) else {
        return Ask::Done(Forwarded::Lost { sent: true });
    };
    Ask::Done(match reply {
        RunReply::Served { exit, .. } => {
            match (
                proto::read_frame(&mut stream),
                proto::read_frame(&mut stream),
            ) {
                (Ok(stdout), Ok(stderr)) => Forwarded::Served {
                    exit,
                    stdout,
                    stderr,
                    order: reply.order(),
                },
                _ => Forwarded::Lost { sent: true },
            }
        }
        RunReply::Starting | RunReply::Overloaded => return Ask::Again(reply),
        RunReply::NotServed { ref reason, .. } if reason == "unavailable" => {
            return Ask::Again(reply)
        }
        RunReply::NotServed { reason, .. } => Forwarded::NotServed(reason),
        RunReply::Incompatible { reason } => Forwarded::Incompatible(reason),
        RunReply::Leased => Forwarded::Leased,
        RunReply::Stopping => Forwarded::Refused("stopping"),
        RunReply::Expired => Forwarded::Refused("expired"),
        RunReply::Error { .. } => Forwarded::Refused("error"),
    })
}

/// The CLI's side: send `cli`, the command line this process was given, to
/// the daemon of its database, print what the daemon's run printed and
/// return its exit code. `None` when the command is to run in this process:
/// `AXIL_DAEMON` is `off`, no database resolves, the daemon does not run
/// the command, or none answers. Stdin read to send is given back to the
/// command then.
pub fn forward_cli(cli: &Cli) -> Option<i32> {
    // A hook's lookup child: the hook asked the daemon already.
    if control::mode() == Mode::Off || crate::hook_brain::hook_time_left().is_some() {
        return None;
    }
    exec::route(&cli.command).ok()?;
    let cwd = std::env::current_dir().ok()?;
    let db = match &cli.db {
        Some(db) => cwd.join(db),
        None => crate::find_axil_dir_from(cwd.clone())?,
    };
    if !may_have_daemon(&db) {
        return None;
    }
    // Sent as the daemon parses it, which only text can be.
    let argv: Vec<String> = std::env::args_os()
        .map(|arg| arg.into_string().ok())
        .collect::<Option<_>>()?;
    // The daemon doesn't look the project up again.
    let argv = match &cli.project {
        Some(_) => crate::projects::argv_on(argv, &db)?,
        None => argv,
    };
    let stdin = if control::reads_stdin(&cli.command) && !cli_io::stdin_is_terminal() {
        let bytes = cli_io::read_stdin_ahead(proto::MAX_FRAME).ok()?;
        if bytes.len() > proto::MAX_FRAME {
            // More than a request carries: the command runs here, on all of
            // it.
            cli_io::put_back_stdin(bytes);
            return None;
        }
        Some(bytes)
    } else {
        None
    };
    let opts = Opts {
        slow_query_log: std::env::var("AXIL_SLOW_QUERY_LOG").map_or(true, |v| v != "0"),
        deadline: None,
        starting_wait: CLI_STARTING_WAIT,
        until: None,
        start_wait: CLI_ANSWER_WAIT,
        writes: exec::writes(&cli.command),
    };
    match forward(&db, argv, &cwd, stdin.clone(), &opts) {
        Forwarded::Served {
            exit,
            stdout,
            stderr,
            order,
        } => {
            cli_io::write_process_in_order(&stdout, &stderr, &order);
            Some(exit)
        }
        // The daemon may have run it: running it again could write twice.
        Forwarded::Lost { sent: true } if exec::writes(&cli.command) => {
            write_unknown("daemon connection lost; write status unknown")
        }
        // The daemon ran it, and could not send back what it printed.
        Forwarded::NotServed(reason) if reason == "too_large" && exec::writes(&cli.command) => {
            write_unknown("daemon output over the 32 MiB frame limit; write status unknown")
        }
        _ => {
            if let Some(bytes) = stdin {
                cli_io::put_back_stdin(bytes);
            }
            None
        }
    }
}

/// Say that a write sent to the daemon may have run, and fail.
fn write_unknown(why: &'static str) -> Option<i32> {
    errln!("{}", crate::format_cli_error(&anyhow::anyhow!(why)));
    Some(crate::EXIT_ERROR)
}

/// How long a hook waits for the daemon's answer about the queue.
const QUEUE_ASK_WAIT: Duration = Duration::from_millis(500);

/// Whether the daemon of the database at `db` runs the writes this process
/// queues: `Some(true)` when it would serve this process's commands (see
/// [`Identity::mismatch`]), `Some(false)` when a daemon answers that would
/// not, `None` when none answers or `AXIL_DAEMON` is `off`. A daemon drains
/// the queue only for a process it serves; it leaves the jobs of another to
/// that process's own drainer.
pub fn queue_served(db: &Path) -> Option<bool> {
    if control::mode() == Mode::Off || !may_have_daemon(db) {
        return None;
    }
    let run = RunDir::of(&cli_io::db_key(db).ok()?);
    let cwd = std::env::current_dir().ok()?;
    let header = identity()?.header(vec!["axil".to_string()], &cwd, false);
    let answer: serde_json::Value =
        proto::call(run.socket(), &proto::Op::Check(header), QUEUE_ASK_WAIT).ok()?;
    (answer["op"] == "check").then(|| answer["mismatch"].is_null())
}

/// Tell the daemon of the database at `db` that a job was queued. True when
/// it said it drains the queue.
pub fn poke(db: &Path) -> bool {
    let Ok(key) = cli_io::db_key(db) else {
        return false;
    };
    let answer: Result<serde_json::Value, _> =
        proto::call(RunDir::of(&key).socket(), &proto::Op::Poke, QUEUE_ASK_WAIT);
    answer.is_ok_and(|a| a["op"] == "poke" && a["ok"] == true)
}

/// A hook's lookup `args` (`recall …`, `boot …`), on the database at `db`:
/// `Some` with what the daemon's run answered (`Some(stdout)` when it ran
/// and exited 0, `None` for no context), `None` when the hook is to run the
/// lookup in a child process as it does with no daemon.
pub fn forward_lookup(db: &Path, args: &[&str], until: Instant) -> Option<Option<String>> {
    if control::mode() == Mode::Off || !may_have_daemon(db) {
        return None;
    }
    let mut argv = vec![
        "axil".to_string(),
        "--db".to_string(),
        db.to_str()?.to_string(),
    ];
    argv.extend(args.iter().map(|a| a.to_string()));
    let cwd = std::env::current_dir().ok()?;
    let (deadline, starting_wait, until) = match args.first().copied() {
        Some("recall") => (RECALL_DEADLINE, Duration::ZERO, until),
        Some("boot") => (
            LOOKUP_DEADLINE,
            BOOT_WAIT,
            until.min(Instant::now() + BOOT_WAIT),
        ),
        _ => (LOOKUP_DEADLINE, Duration::ZERO, until),
    };
    // A hook's read must not write, even a slow-query entry, under the
    // harness's kill timeout.
    let opts = Opts {
        slow_query_log: false,
        deadline: Some(deadline),
        starting_wait,
        until: Some(until),
        start_wait: CLI_ANSWER_WAIT,
        writes: false,
    };
    match forward(db, argv, &cwd, None, &opts) {
        Forwarded::Served {
            exit: 0, stdout, ..
        } => Some(Some(String::from_utf8_lossy(&stdout).into_owned())),
        // A daemon of another build or environment: the child runs the
        // lookup as this hook would, leasing the database as any command
        // does.
        Forwarded::NoDaemon | Forwarded::NotServed(_) | Forwarded::Incompatible(_) => None,
        Forwarded::Served { .. }
        | Forwarded::Leased
        | Forwarded::StartingTimeout
        | Forwarded::Refused(_)
        | Forwarded::Lost { .. } => Some(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    /// A database file of its own, with its run directory.
    fn new_db() -> (tempfile::TempDir, PathBuf, RunDir) {
        let tmp = tempfile::Builder::new().prefix("c").tempdir().unwrap();
        let db = tmp.path().canonicalize().unwrap().join("memory.axil");
        std::fs::write(&db, b"").unwrap();
        let run = RunDir::of(&db);
        run.create().unwrap();
        (tmp, db, run)
    }

    /// What a daemon does with one connection.
    #[derive(Clone)]
    enum Then {
        /// Answer with this reply, and frames when it is `Served`.
        Reply(RunReply, Vec<u8>),
        /// Read the request, then close without a word.
        Hang,
        /// Read the request, and say nothing for a long while.
        Stall,
        /// Read the request, and answer this after so long.
        Late(Duration, RunReply, Vec<u8>),
    }

    /// A daemon on `run`'s socket answering its connections in turn, the
    /// last answer over and over, and keeping each request it read.
    fn daemon(run: &RunDir, answers: Vec<Then>) -> Arc<Mutex<Vec<RunHeader>>> {
        let listener = UnixListener::bind(run.socket()).unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        thread::spawn(move || {
            for (n, stream) in listener.incoming().enumerate() {
                let Ok(mut stream) = stream else { break };
                let Ok(proto::Op::Run(header)) = proto::read_json::<proto::Op>(&mut stream) else {
                    continue;
                };
                if header.has_stdin {
                    let _ = proto::read_frame(&mut stream);
                }
                seen.lock().unwrap().push(header);
                let answer = |mut stream: std::os::unix::net::UnixStream, reply, out: Vec<u8>| {
                    let served = matches!(reply, RunReply::Served { .. });
                    let _ = proto::write_json(&mut stream, &reply);
                    if served {
                        let _ = proto::write_frame(&mut stream, &out);
                        let _ = proto::write_frame(&mut stream, b"");
                    }
                };
                match answers[n.min(answers.len() - 1)].clone() {
                    Then::Reply(reply, out) => answer(stream, reply, out),
                    Then::Late(after, reply, out) => {
                        thread::spawn(move || {
                            thread::sleep(after);
                            answer(stream, reply, out);
                        });
                    }
                    Then::Hang => drop(stream),
                    Then::Stall => {
                        thread::spawn(move || {
                            thread::sleep(Duration::from_secs(10));
                            drop(stream);
                        });
                    }
                }
            }
        });
        asked
    }

    fn argv(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    fn cli_opts() -> Opts {
        Opts {
            slow_query_log: true,
            deadline: None,
            starting_wait: Duration::from_secs(5),
            until: None,
            start_wait: CLI_ANSWER_WAIT,
            writes: false,
        }
    }

    /// No socket, or one nobody listens on: no daemon, found at once.
    #[test]
    fn with_no_daemon_nothing_is_sent() {
        let (_tmp, db, run) = new_db();
        let cwd = std::env::current_dir().unwrap();
        let started = Instant::now();
        let send = || forward(&db, argv(&["axil", "boot"]), &cwd, None, &cli_opts());
        assert_eq!(send(), Forwarded::NoDaemon);
        assert!(!may_have_daemon(&db));
        drop(UnixListener::bind(run.socket()).unwrap());
        assert!(may_have_daemon(&db));
        assert_eq!(send(), Forwarded::NoDaemon);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// A daemon still opening the database is asked again until it serves,
    /// within the wait; past it the client gives up.
    #[test]
    fn a_starting_daemon_is_asked_again_within_the_wait() {
        let (_tmp, db, run) = new_db();
        let cwd = std::env::current_dir().unwrap();
        let asked = daemon(
            &run,
            vec![
                Then::Reply(RunReply::Starting, Vec::new()),
                Then::Reply(RunReply::Overloaded, Vec::new()),
                Then::Reply(
                    RunReply::Served {
                        exit: 3,
                        order: vec![(proto::Stream::Out, 3)],
                    },
                    b"out".to_vec(),
                ),
            ],
        );
        let got = forward(&db, argv(&["axil", "boot"]), &cwd, None, &cli_opts());
        assert_eq!(
            got,
            Forwarded::Served {
                exit: 3,
                stdout: b"out".to_vec(),
                stderr: Vec::new(),
                order: vec![(false, 3)],
            }
        );
        assert_eq!(asked.lock().unwrap().len(), 3);

        let (_tmp, db, run) = new_db();
        let _asked = daemon(&run, vec![Then::Reply(RunReply::Starting, Vec::new())]);
        let opts = Opts {
            starting_wait: Duration::from_millis(200),
            ..cli_opts()
        };
        let started = Instant::now();
        let got = forward(&db, argv(&["axil", "boot"]), &cwd, None, &opts);
        assert_eq!(got, Forwarded::StartingTimeout);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// The request carries what the client was given: its command line,
    /// stdin, the slow-query switch and a deadline.
    #[test]
    fn the_request_carries_the_clients_command() {
        let (_tmp, db, run) = new_db();
        let cwd = std::env::current_dir().unwrap();
        let asked = daemon(&run, vec![Then::Reply(RunReply::Leased, Vec::new())]);
        let opts = Opts {
            slow_query_log: false,
            deadline: Some(Duration::from_secs(2)),
            starting_wait: Duration::ZERO,
            until: None,
            start_wait: CLI_ANSWER_WAIT,
            writes: true,
        };
        let argv = argv(&["axil", "store", "decisions", "-"]);
        let got = forward(&db, argv.clone(), &cwd, Some(b"{}".to_vec()), &opts);
        assert_eq!(got, Forwarded::Leased);
        let header = asked.lock().unwrap().pop().unwrap();
        assert_eq!(header.argv, argv);
        assert_eq!(header.cwd, cwd.to_string_lossy());
        assert!(header.has_stdin && !header.slow_query_log);
        let deadline = header.deadline_ms.unwrap();
        assert!(deadline > epoch_ms() && deadline <= epoch_ms() + 2000);
    }

    /// With no deadline of its own, a request may start within the start
    /// wait, past which the daemon answers `expired` instead of running
    /// it. A write is then waited for however long it runs: the client
    /// can't tell one that started from one that didn't. A read is given
    /// up on, and runs in the client's own process.
    #[test]
    fn a_write_is_waited_for_past_the_start_wait() {
        let served = RunReply::Served {
            exit: 0,
            order: vec![(proto::Stream::Out, 4)],
        };
        let cwd = std::env::current_dir().unwrap();
        let opts = |writes| Opts {
            start_wait: Duration::from_millis(300),
            writes,
            ..cli_opts()
        };
        let late = Then::Late(Duration::from_millis(1500), served, b"done".to_vec());

        let (_tmp, db, run) = new_db();
        let asked = daemon(&run, vec![late.clone()]);
        let store = argv(&["axil", "store", "decisions", "{}"]);
        let sent = epoch_ms();
        let got = forward(&db, store, &cwd, None, &opts(true));
        assert!(
            matches!(&got, Forwarded::Served { stdout, .. } if stdout == b"done"),
            "{got:?}"
        );
        let start_by = asked.lock().unwrap().pop().unwrap().deadline_ms.unwrap();
        assert!(
            start_by >= sent + 300 && start_by <= epoch_ms(),
            "{start_by}"
        );

        let (_tmp, db, run) = new_db();
        let _asked = daemon(&run, vec![late]);
        let got = forward(&db, argv(&["axil", "boot"]), &cwd, None, &opts(false));
        assert_eq!(got, Forwarded::Lost { sent: true });
    }

    /// A connection that breaks once the request is out leaves it unknown
    /// whether the daemon ran it.
    #[test]
    fn a_connection_lost_after_the_request_went_out_is_lost() {
        let (_tmp, db, run) = new_db();
        let cwd = std::env::current_dir().unwrap();
        let _asked = daemon(&run, vec![Then::Hang]);
        let got = forward(&db, argv(&["axil", "boot"]), &cwd, None, &cli_opts());
        assert_eq!(got, Forwarded::Lost { sent: true });
    }

    /// What a hook's lookup gets for each answer: the output of a run that
    /// exited 0, no context when the daemon ran it otherwise or is not free
    /// to, and its own child when the daemon does not run the command.
    #[test]
    fn a_lookup_answers_or_leaves_it_to_the_child() {
        let not_served = RunReply::NotServed {
            reason: "command".into(),
            detail: String::new(),
        };
        let incompatible = RunReply::Incompatible {
            reason: "build".into(),
        };
        let cases = [
            (
                RunReply::Served {
                    exit: 0,
                    order: Vec::new(),
                },
                Some(Some("ctx".to_string())),
            ),
            (
                RunReply::Served {
                    exit: 1,
                    order: Vec::new(),
                },
                Some(None),
            ),
            (RunReply::Leased, Some(None)),
            (RunReply::Starting, Some(None)),
            (RunReply::Stopping, Some(None)),
            (RunReply::Expired, Some(None)),
            (
                RunReply::NotServed {
                    reason: "unavailable".into(),
                    detail: String::new(),
                },
                Some(None),
            ),
            (not_served, None),
            (incompatible, None),
        ];
        for (reply, want) in cases {
            let (_tmp, db, run) = new_db();
            let asked = daemon(&run, vec![Then::Reply(reply.clone(), b"ctx".to_vec())]);
            let got = forward_lookup(&db, &["recall", "auth"], far());
            assert_eq!(got, want, "{reply:?}");
            let header = asked.lock().unwrap().pop().unwrap();
            assert!(!header.slow_query_log);
            assert_eq!(header.argv[..3], ["axil", "--db", db.to_str().unwrap()]);
        }
        let (_tmp, db, _run) = new_db();
        assert_eq!(forward_lookup(&db, &["boot"], far()), None);
    }

    /// Stdin is read ahead only for a command that reads it: `store` given
    /// `-`, and `checkpoint` given `-` or no JSON; not for a `-` another
    /// argument happens to be.
    #[test]
    fn stdin_is_read_ahead_only_for_a_command_that_reads_it() {
        use clap::Parser;
        // Parsed on a stack as large as the CLI's own.
        let reads = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            thread::Builder::new()
                .stack_size(32 * 1024 * 1024)
                .spawn(move || {
                    let cli = crate::Cli::try_parse_from(args).unwrap();
                    control::reads_stdin(&cli.command)
                })
                .unwrap()
                .join()
                .unwrap()
        };
        assert!(reads(&["axil", "store", "decisions", "-"]));
        assert!(!reads(&["axil", "store", "decisions", "{}"]));
        assert!(!reads(&["axil", "get", "-"]));
        assert!(!reads(&["axil", "list", "-"]));
        assert!(!reads(&["axil", "boot"]));
        if cfg!(feature = "checkpoint") {
            assert!(reads(&["axil", "checkpoint"]));
            assert!(reads(&["axil", "checkpoint", "-"]));
            assert!(!reads(&["axil", "checkpoint", "{}"]));
            assert!(!reads(&["axil", "checkpoint", "show"]));
        }
    }

    /// A deadline far enough off not to matter.
    fn far() -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    /// A boot asks again while the daemon opens the database, but is done
    /// by the hook's deadline, the try it is waiting on included; and by
    /// its own wait when the hook has longer.
    #[test]
    fn a_boot_lookup_is_done_by_the_hooks_deadline() {
        let starting = || Then::Reply(RunReply::Starting, Vec::new());
        let (_tmp, db, run) = new_db();
        let asked = daemon(&run, vec![starting(), starting(), Then::Stall]);
        let started = Instant::now();
        let until = started + Duration::from_millis(1500);
        let got = forward_lookup(&db, &["boot"], until);
        let took = started.elapsed();
        assert_eq!(got, Some(None));
        assert!(took < Duration::from_millis(1600), "{took:?}");
        let last = asked.lock().unwrap().pop().unwrap();
        let by = epoch_ms() + 1600 - u64::try_from(took.as_millis()).unwrap();
        assert!(last.deadline_ms.unwrap() <= by);

        let (_tmp, db, run) = new_db();
        let _asked = daemon(&run, vec![starting()]);
        let started = Instant::now();
        assert_eq!(forward_lookup(&db, &["boot"], far()), Some(None));
        let took = started.elapsed();
        assert!(took >= BOOT_WAIT - Duration::from_millis(500), "{took:?}");
        assert!(took < BOOT_WAIT + Duration::from_millis(500), "{took:?}");
    }
}
