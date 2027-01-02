# Warm Daemon

`axil daemon` runs one long-lived process per database. It keeps the database
open, with the embedding model and the graph loaded, and runs the hot commands
(`recall`, `boot`, `recall-for-file`, `code-search`, `fts`, `since`, `store`,
`checkpoint`) sent to it over a local socket, so a command neither opens the
database nor loads a model on each call. It also runs the hooks' queued
writes on the same handle, and serves the commands those are made of when
typed too: `auto-capture`, `extract-entities`, `auto-link`, `worker run`,
`beliefs --generate`, `session-heal`, `maintain` and `deps refresh`, in the
forms listed [below](#the-hooks-queued-writes). Unix only.

> **Started by hand only.** Once one runs, the hot commands and the queued
> writes' commands you type, the hooks' lookups and the hooks' queued writes
> go to it
> ([below](#how-commands-reach-it)). Every other command still runs in its own
> process and leases the database from the daemon
> ([below](#leasing-the-database)), which opens it again afterwards.

## Commands

```bash
axil daemon start [--idle-timeout 30m] [--wait 30]   # start in the background
axil daemon status [--json]                         # what it is doing, or how it ended
axil daemon logs [-n 50]                            # the end of its log
axil daemon stop [--wait 15]                        # stop it and wait until it has exited
```

`start` does nothing when a daemon already serves the database, and waits for
one that is still starting, or for one still shutting down to go. It prints
the daemon's pid and build id as JSON, and whether a command typed in the
shell it ran in is served (`"this_shell"`): one of another build or
environment is not. `stop` waits for the daemon to exit and
says whether it closed the database (`"clean"`); one that couldn't (see below)
leaves the next open to repair it. A daemon that holds the lock but answers
nothing is sent SIGTERM, once `stop` has checked that the process is this
database's daemon. `status` works whether or not a daemon runs: it reads what
the last one recorded and probes the lock and the socket. While one runs it
adds whether a command from this shell is served (`this shell: not served,
its environment differs from the daemon's in one of …`), the idle time left,
the requests in flight, the requests refused and why (`refused: 4 (incompatible
env 3, leased 1)`), each command's p50/p95 latency over its last 256
requests, the reloads and why, the processes holding a lease, what it has done
with the hooks' queue ([below](#the-hooks-queued-writes)), and the state of the
engines and the graph.

`AXIL_DAEMON=off` keeps `start` from starting one.

## How commands reach it

A hot command typed with a daemon running goes to it: `axil` sends the
command line, its working directory and, for a command that reads it, its
stdin (`store <table> -`, `auto-capture -`, `extract-entities -`,
`checkpoint -`, `checkpoint` with input piped), and
prints what the daemon's run printed, to stdout and stderr in the order it
printed it, exiting with its code. A command given
more than 32 MiB of stdin runs in its own process instead. Nothing reaches
the daemon with `AXIL_DAEMON=off`, or when no database is found from the
working directory or `--db`. When the daemon doesn't run the command (no
daemon, another build, a command or store it lacks), the command runs in the
process as it would with no daemon, and its open leases the database. A
daemon still opening the database, opening it again after a lease or a
change, or with every request slot taken is waited for, up to 10 s.

A command the daemon has not started within 300 s (a write waiting behind
others for the writer lock, say) is answered as expired, not run, and runs in
the process instead. A write the daemon has started is waited for however
long it runs; a read is given up on after the 300 s and runs in the process.
If the connection breaks after the command was sent, a write is not run
again, since the daemon may have run it:
`{"error":"daemon connection lost; write status unknown"}` is printed and the
command exits 1. A read runs in the process instead. The same goes for a
command whose output is over the 32 MiB a reply can carry, which the daemon
ran: a write prints
`{"error":"daemon output over the 32 MiB frame limit; write status unknown"}`
and exits 1, and a read runs in the process.

A hook's lookup (the prompt's recall, the session's boot, a file's memories,
a search) goes to the daemon first, with the slow-query log off and a
deadline: 2.1 s for a recall, 2 s for the rest. A boot asks again while the
daemon is still opening the database, as at the start of a session, for up
to 8 s in all. The hook uses what a run that exited 0 printed. It injects
nothing when the run failed, the database is leased or opening, the daemon
is shutting down or the deadline passed. With no daemon, a command it
doesn't run, or a daemon of another build, the hook runs the lookup in a
child process as before, which leases the database; the child does not ask
the daemon to run it again.

Each hook has a budget inside the timeout `axil install` gives its
event: 2.5 s for a prompt, 4 s for a post-tool or session-end hook, 9 s for
a session start or pre-tool hook, 14 s for a stop. No deadline above runs
past it, a lookup's child waits for a lease only as long as the budget has
left, and a child still running when it runs out is killed, so the hook
prints what it has instead of being killed by the harness.

## The hooks' queued writes

Hooks queue their writes as job files in `.axil/hook-queue/`, for a drainer
to run. Each database has a queue of its own: a database file other than
`memory.axil` (a branch, or one `AXIL_DB` names) queues in
`hook-queue.<file name>/` beside it, so a drainer or daemon for one database
never runs another's jobs. While a daemon runs, it is that drainer. Its drain
thread holds the queue's `drain.lock`, the OS lock `axil hook drain` takes,
from the moment it first gets it until the daemon stops. Like `hook drain`, it
runs the jobs one at a time, in the order they were queued, each renamed to
`.running` once its first write starts and removed after, a failed one logged
in `drain.log`. A `.running` job a killed drainer left behind is moved to
`interrupted/` and never run again; a job still waiting to start when its
drainer was killed is still `.job`, and the next drainer runs it. A step run
in a process of its own that finds the database busy (another process holds
it) is retried for up to 120 s, then given up: the job goes back to the queue
as `.job`, in its place, recording the steps that ran, and the next drainer
resumes it at the step that gave up, never running one of those again. A job
given up that way by three drainers in turn is moved to `interrupted/` and
logged instead. No job is deleted unrun.

Each job also names the database file it was queued for, and a drainer moves
one queued for another to `interrupted/`, with a line in `drain.log`, and does
not run it. Jobs an older axil queued name no database. Every database in a
directory queued in `hook-queue/` then, so such a job there runs on
`memory.axil` only while no other database sits beside it in `.axil/` (a
branch such as `memory.axil.branch.<name>`, another `*.axil`, or any other
file redb wrote); otherwise it is moved to `interrupted/` and logged, since it
may be any of theirs.

A hook asks the daemon, before it queues, whether it serves the hook's
process. When it does, the hook pokes it and starts no drainer. When it
doesn't (another build or environment), isn't asked (`AXIL_DAEMON=off`) or
doesn't answer in time, the job is marked for the hook's own `hook drain`:
the daemon lets go of the queue at that job, even while it is not serving (a
lease, a reload), and takes it back once that drainer is done. With
`AXIL_DAEMON=off`, that drainer's write finds the database busy while the
daemon holds it, as any command run with the daemon off does: `hook drain`
waits up to 120 s for it, then gives the step up, and the job goes back to the
queue, no longer marked for that drainer. The write runs once a drainer finds
the database free: the daemon, which takes the queue back and runs the job on
its open handle, or a later hook's drainer. For it to run without that wait,
leave `AXIL_DAEMON` unset for the hooks while a daemon runs, or stop the
daemon before turning it off. When no drainer takes the job within 5 s, the
daemon runs it itself. A job it can't read (one a newer build queued) is
moved to `interrupted/` and logged, never deleted.

These steps run on the open handle, as these forms do when typed: `store`,
`auto-capture`, `extract-entities`, `auto-link` (which, without a vector
store, fails on the open handle as the one-shot command does), `worker
run` (not in a build with the `decide` feature, whose review loads a model),
`beliefs --generate`, `session-heal` (not `--dry-run`, and with an absolute
`--problems-file` if any), `deps refresh` with an absolute `--path`, and
`maintain` in the foreground, which is what the hook's
`maintain --in-background` runs. Before running a step it doesn't run, the
daemon lets go of the database as for a lease, one of its own (`leased to: the
hook queue's own steps`). It then runs the step as `hook drain` would, in a
process of its own with `AXIL_DAEMON=off`. It keeps the database closed for the
steps after it that also run that way, and opens it again at the next step it
runs or once the queue is empty.

A job starts only while the daemon serves. During a lease, a reload or the
opening, the queue waits between jobs, and a job's step waits for the database
to open again. Writes sent by clients go ahead of the queue's between its steps.
When the daemon stops, it finishes the job running, if a write of it has
started, the steps left each in a process of their own once it has closed the
database; a job that was only waiting (for the writer lock, say) is left
queued whole. It then lets go of the queue and starts `hook drain` for the
jobs left, before it exits, so `daemon stop` waits for that job too. A daemon
that can't close the database (a request still holds it) exits without
finishing the job; one that was only waiting is still queued for the next
hook's drainer.

`daemon status` reports it: `hook queue: drained here; 12 jobs run (0 failed),
steps: 30 on the open handle, 0 in a process of their own (the database let go
of 0 times); 0 jobs left to the drainer of a hook not served`.

## Leasing the database

Only one process can have a database open, and a running daemon has its
database open. So every other `axil` process asks the daemon to let go before
it opens the database (or reads the vector store ahead of the open): the
daemon stops serving, answering commands sent meanwhile `leased`, waits for
the requests it is running and for its warm-up, closes the database, and the
process goes on to open it as if no daemon ran. A command that needs a store
the daemon's handle lacks (`fts` with no full-text index yet, `since` with no
time-series store, `store --embed` with no vector store) is handed back
unrun; run in its own process, it leases the database and creates the store,
and the daemon serves the command once it has opened the database again.

The lease lasts as long as the process. It holds a connection to the socket
that it never reads again and that the programs it starts don't inherit, so
it ends when the process exits, however it exits: killed with SIGKILL, say.
250 ms after the last lease ends, the daemon opens the database again and
warms it up, unless another process asked for a lease meanwhile. `axil serve`
holds its lease for its whole life, and `axil mcp` only while it answers a
request; `daemon status` lists the holders (`leased to: pid 4242 for 30s`).

While a lease is held, the process holding it has the database open, as
without a daemon: a hook's recall finds it held and returns no context at
once, and another command waits for it as it would for any process. Once the
last lease ended, a command sent is told the database is opening, and waits
for the daemon as at its start.

A process that opens the database without a lease (a build from before
leases, or one run with `AXIL_DAEMON=off`) may take it between a lease's end
and the daemon's open, or a backup renamed over the database before the
daemon reopens it. The daemon then waits for that process for as long as it
holds the database, and a command sent meanwhile runs in its own process at
once, as beside a lease holder: it finds the database busy, as it would
without a daemon. `daemon status` says so (`another process has it open
without a lease`).

A daemon that can't let go within 10 s, because a request it runs takes
longer, says so (`lease_timeout`) and serves on; the process prints one line
saying the daemon has the database open and that `axil daemon stop` frees
it, then opens the database as it would beside any process that has it
open: a write waits up to 10 s for the lock, and a read retries briefly and
then reports it busy. A process asks once per database while its lease
holds: again once the daemon that granted it has exited (another may have
started since), 30 s after a refusal, and at every open while no daemon
runs.

A lease runs nothing for the process that asks, so it is granted whatever the
asker's build, features or environment, with the same socket checks as a
command (see below). A daemon too old to know leases is asked to stop
instead. With `AXIL_DAEMON=off` no lease is asked for, and a command finds a
running daemon's database busy. `compact --drop-engine`, `reembed` and
`branch delete` move or remove files before anything opens the database, so
they ask first; a store removed by anything else is found gone, and the
daemon reloads.

## Files

Everything sits in a directory of the database's own under `run/` beside it
(`.axil/run/memory.axil/`), so two databases in one directory, such as a
branch beside its trunk, each have their own daemon. Both directories are
created `0700` and refused if another user owns them:

| File | What it is |
|------|------------|
| `daemon.lock` | Held by the daemon for its whole life. Of several started at once, one gets it; the others exit. |
| `axil.sock` | The socket (`0600`). When its path would be 100 bytes or more, too long for a socket address, it moves to `axil-<uid>/<hash>.sock` in this user's own temporary directory on macOS (the one `getconf DARWIN_USER_TEMP_DIR` prints), in `/run/user/<uid>` on Linux when that is the user's and private, and in `/tmp` otherwise. None of it comes from the environment, so every client finds the same socket. |
| `daemon.json` | What the daemon last recorded about itself: pid, build, state (`starting`, `ready`, `reloading`, `leasing`, `leased`, `stopping`, `stopped`), and why it stopped. |
| `daemon.log` | Its own output, rotated to `daemon.log.1` at 1 MiB. A command's output goes to the client that sent it; only the few warnings printed inside recall's ranking (such as `recall ran without vector search`) land here instead. |
| `daemon.blocked` | Why it would not serve the database. `start` tries again; a daemon that then serves removes it. |
| `spawn.stamp` | When `start` last spawned one. |

## What it serves, and to whom

A client connects only to a socket in a directory of its own user's that no
one else can enter, and only to a daemon running as that user; the daemon
drops a connection from anyone else. A command is served only to a client of the exact same binary (path, inode,
size and modification time), with the same compiled features and the same
values of the environment variables that change what a command prints or
reads: `AXIL_ENC_KEY`, `AXIL_ENC_KEY_FILE` (and the key file's size and
modification time), `AXIL_LLM_API_KEY`, `AXIL_VERBOSE`, `AXIL_EMBED_SESSIONS`,
`HOME`, `USERPROFILE`, `APPDATA` and `ORT_DYLIB_PATH`. A variable only
commands the daemon doesn't run read (`XDG_CONFIG_HOME`, for `workspace`)
doesn't count. `CARGO_HOME`, `GOPATH` and `GOMODCACHE`, where `deps refresh`
reads dependency sources, count for that command alone: each request carries
the client's values, and `deps refresh` from a client whose values differ
from the daemon's is handed back (reason `env`) while everything else is
still served. A hook's queued `deps refresh` records the hook's values, and
the daemon runs it in a process of its own, with them, when they differ from
its own. The daemon clears `AXIL_VERBOSE` and
`AXIL_EMBED_SESSIONS` from its own environment, so a client with either set
runs the command itself. Anything else, or a command the daemon doesn't run,
is handed back to the client unrun, and the client runs it and leases the
database. A command typed into a development build beside an installed
build's daemon so runs on the code it was typed into.

A vector search the daemon runs ranks as the one-shot command does: up to
100,000 live vectors it scans every vector, as a one-shot command does,
instead of building the approximate graph a long-lived process builds once.
`worker run` is the exception. Run in its own process it counts as
long-lived, and scans only up to 20,000 vectors, above which it builds the
graph. So on a store of 20,000 to 100,000 vectors, a `worker run --brain`
the daemon serves finds near-duplicates by an exact scan where its own
process would search the approximate graph, and the clusters it reports can
differ. (The hooks' queued `worker run`, without `--brain`, searches no
vectors.) Neither threshold changes for the daemon: the one-shot ceiling is
what keeps the other served commands ranking as their one-shot runs.

A served `worker run` can also report `vectors_compacted` above 0 where the
same run in its own process would report 0. The vector index counts the
vectors removed or re-added since it was loaded, and compacts once those
are more than `[healing]`'s `vector_rebuild_threshold` share of it. A process of its own
loads the index fresh, with none counted; the daemon's handle has counted
those of every write it served since it opened the database.

## When it reloads, and when it stops

Before a request, again before a write once it is next in line, and once a
second, the daemon checks whether the files behind its open handle changed
without it: the config file it reads, the inode of the database or of any
companion store (a backup renamed over it, a store removed by `compact
--drop-engine` or created by another command), the plugins directory, and the
project manifests entity extraction reads its known names from (`Cargo.toml`
and its workspace members', `package.json`, `pyproject.toml`). Any change, a
graph that failed to load, or a `deps refresh` it ran that changed the
database's dependencies makes it finish the requests running on the old
handle and open the database again, so the names a new dependency adds are
known to the commands after it. Until it has, every command is
handed back unrun, so a write never lands in a file that is no longer the
database.

A store written over in place, its inode kept (`cp backup.axil
.axil/memory.axil`), can't be reopened: the daemon stops at the next check
without closing the database, since closing would write its view of the old
file over the copy. The check compares each store's size and modification
time while no command runs, so a copy made while one runs can be missed, and
a read that comes within 250 ms of the last check may run on the copy before
it is found. **Stop the daemon before restoring a backup in place**
(renaming one over the database is always noticed).

It stops by itself after its idle timeout with no command to run (counting
time the machine slept), on SIGTERM, SIGINT or SIGHUP, and when its
executable changes on disk: a new build installed over it, or the path it was
started by, a symlink say, now leading to another build. Stopping records
`stopping`, removes the socket, waits up to 10 s for the requests running and
for a warm-up or reload in progress, and closes the database. If something
still holds it then, the daemon exits without closing it, and says so in
`daemon.json` and to `stop`; the next open repairs it.

It refuses to serve, and says why in `daemon.blocked`, a database whose open
prints a warning, opens with an engine missing or read-only, or whose warm-up
prints one: each command then runs in its own process and shows the warning
every time, until it is fixed. A store left needing repair by a killed process
is repaired at open, and the repair goes to the daemon's log. After a command
panics the daemon exits without closing the database, as a crashed one-shot
command would; the next open repairs it.
