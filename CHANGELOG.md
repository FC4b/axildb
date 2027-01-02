# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [4.16.0](https://github.com/FC4b/axildb/compare/axildb-v4.15.0...axildb-v4.16.0) - 2027-01-02

### Added

- hooks for the Antigravity CLI 1.6.7
- Axil's reading MCP tools run in Codex without a question

### Fixed

- hooks and commands work while an agent runs Axil's MCP server
- hooks in Codex on Windows no longer wait for background work

## [4.15.0](https://github.com/FC4b/axildb/compare/axildb-v4.14.0...axildb-v4.15.0) - 2027-01-02

### Added

- questions in nine other languages find code

### Fixed

- hooks start on Windows when axil isn't on the PATH

## [4.14.0](https://github.com/FC4b/axildb/compare/axildb-v4.13.0...axildb-v4.14.0) - 2027-01-02

### Added

- code hints in very large projects, and quicker index runs

### Other

- exact comments on fact counts and the time of file rows

## [4.13.0](https://github.com/FC4b/axildb/compare/axildb-v4.12.0...axildb-v4.13.0) - 2027-01-02

### Added

- find code by its words before the vectors are made

### Fixed

- later vectors only for a model with a name, one background run, patient opening

### Other

- measured times of a first index

## [4.12.0](https://github.com/FC4b/axildb/compare/axildb-v4.11.0...axildb-v4.12.0) - 2027-01-02

### Added

- say at the prompt when no place in the code stands out

### Other

- when it is known that no place in the code stands out

## [4.11.0](https://github.com/FC4b/axildb/compare/axildb-v4.10.0...axildb-v4.11.0) - 2027-01-01

### Added

- more code hints in larger projects

## [4.10.0](https://github.com/FC4b/axildb/compare/axildb-v4.9.0...axildb-v4.10.0) - 2027-01-01

### Added

- code hints in small projects

### Other

- what the hints in small projects save, with its data; tests for the new limits

## [4.9.0](https://github.com/FC4b/axildb/compare/axildb-v4.8.0...axildb-v4.9.0) - 2027-01-01

### Added

- show beside a prompt only the memories that fit it
- shorter texts in front of an agent

## [4.8.0](https://github.com/FC4b/axildb/compare/axildb-v4.7.0...axildb-v4.8.0) - 2026-12-31

### Added

- *(indexer)* more right code hints at a prompt

### Fixed

- *(indexer)* read the file of a web address without its query
- *(indexer)* clean a prompt line by line, without following code fences
- *(indexer)* keep code blocks and addresses with a line of a prompt

### Other

- ask an agent 24 new reports with the new hints

## [4.7.0](https://github.com/FC4b/axildb/compare/axildb-v4.6.1...axildb-v4.7.0) - 2026-12-31

### Added

- *(indexer)* better code hints in TypeScript, JavaScript and Rust projects
- *(indexer)* find the methods of TypeScript classes, and name Rust methods by their type

### Fixed

- *(indexer)* no headings of CHANGELOG and CONTRIBUTING as code hints

### Other

- measure what Axil saves in TypeScript, JavaScript and Rust projects
- *(vector)* give a processor few long texts at once

## [4.6.1](https://github.com/FC4b/axildb/compare/axildb-v4.6.0...axildb-v4.6.1) - 2026-12-31

### Fixed

- a build in the background looks at the project when its turn has come
- a row that has a vector counts as a memory, whatever its table
- background work that made the AI tool wait

### Other

- the time that bug reports take with Axil, measured again

## [4.6.0](https://github.com/FC4b/axildb/compare/axildb-v4.5.0...axildb-v4.6.0) - 2026-12-31

### Added

- show the right code for long prompts such as bug reports

### Fixed

- leave the lock to the run that has it, and other small faults
- hold a real lock while a background run works
- one build of the call graph at a time, and none that is cut off
- read the names and lines of a prompt more exactly
- answer prompts that begin with a dash or are very long

### Other

- say what Axil saves of the whole use, not only of the search

## [4.5.0](https://github.com/FC4b/axildb/compare/axildb-v4.4.0...axildb-v4.5.0) - 2026-12-30

### Added

- a map of the projects, and --project to ask another one

### Fixed

- say in its documentation that the workspace module is deprecated
- what a third review of the project map found
- what two reviews of the project map found

### Other

- ask the daemon what every build serves
- ask what the daemon serves, and leave maintenance the database

## [4.4.0](https://github.com/FC4b/axildb/compare/axildb-v4.3.0...axildb-v4.4.0) - 2026-12-30

### Added

- look into the code before showing it beside a prompt
- the code itself beside a prompt

### Fixed

- *(mcp)* answer initialize before the requests that follow it
- leave installed packages and build output out of the index

## [4.3.0](https://github.com/FC4b/axildb/compare/axildb-v4.2.0...axildb-v4.3.0) - 2026-12-30

### Added

- the right code at the prompt, and in time
- less text at the prompt and at the session start
- a light installation
- no more search hints beside a shell command
- code search finds private functions and says when a name is unknown
- axil economics shows what your Claude Code sessions took

### Fixed

- search for the question of a prompt only
- what the second review of the search repair found
- the text index loses nothing when a commit is refused
- name the variable axil economics reads in the daemon's list
- what the review of axil economics found

## [4.2.0](https://github.com/FC4b/axildb/compare/axildb-v4.1.0...axildb-v4.2.0) - 2026-12-29

**New: the AI you work with reads the pictures in your PDFs.** Axil finds no text in scans, charts and photographed tables. Add your files with `axil files add ./reports`, then tell Claude Code, Codex or another agent that can see pictures: *"Read the pictures in lease-2019.pdf with axil jobs."* After that, `axil files search "..."` finds those pages too, and says that an AI read them. The guide is [Pictures in PDFs](https://github.com/FC4b/axildb/blob/main/docs/src/cli/files.md#pictures-in-pdfs).

- It only runs when you ask for it. Axil itself sends nothing, but the agent sends the pictures to the company whose AI it is.
- `axil jobs` says before how many pages wait and about how many tokens they cost.
- Take a large model for blurred or small print: a small one misread many letters there in our test, above all in Thai.

Update as usual: your databases and the other commands stay the same.

### Added

- *(files)* `axil jobs` lists the pages of your PDFs that are pictures or have pictures beside the text. `jobs next` draws them for the agent, `jobs done` stores the text it read, and `jobs skip` leaves a page out.
- *(files)* a hit from a picture says so in its source: `(picture read by AI)`, or `(picture read by AI, unsure)`.
- *(files)* what was read stays when a file is changed, moved or copied, as long as the page looks the same.
- *(mcp)* the tools `file_pictures` and `file_picture_done`, offered while pictures wait.

### Changed

- *(files)* text that stays the same in a changed file isn't embedded again.
- *(files)* `axil files add` keeps its list of warnings short for folders with many scans.
- the program is about 8 MB bigger, for the part that draws PDF pages. A build without the feature `files` leaves it out.

## [4.1.0](https://github.com/FC4b/axildb/compare/axildb-v4.0.0...axildb-v4.1.0) - 2026-12-28

**New: questions about your own files.** `axil files add ./reports` reads a folder, `axil files search "..."` finds the passages that answer a question, and `axil files table` calculates with tables. It all runs on your computer. The guide is [Questions About Your Files](https://github.com/FC4b/axildb/blob/main/docs/src/cli/files.md).

Update as usual: your databases and the other commands stay the same.

### Added

- *(files)* `axil files` reads PDF, Word, Excel, PowerPoint, OpenDocument, HTML, CSV and text files. It finds passages by their meaning and by their words, each with its file and its page, sheet or section. The question can be in another language than the document.
- *(files)* `axil files table` sums, averages, counts, groups and filters the rows of a table. Rows with totals are left out, and `notes` says which rows were not counted and why.
- *(files)* what can't be read is named: scanned pages, pictures in PDF files, files with a password and damaged files. There is no text recognition.
- *(files)* documents have a database of their own, `files.axil`, and never turn up in `axil recall`.
- *(mcp)* the tools `file_search` and `file_table`, and the skill `axil-files`.
- *(vector)* the embedding model `bekko-embedding-v1-a25m` for many languages. The first `axil files add` downloads it (223 MB).

### Changed

- the default build has the feature `files`. On Windows the program is about 19 MB bigger with it. A build without it leaves it out.

## [4.0.0](https://github.com/FC4b/axildb/compare/axildb-v3.0.0...axildb-v4.0.0) - 2026-12-27

**If you only use the `axil` program,** update it as usual: the commands and your database stay the same.

**If you use Axil as a Rust library,** replace `axil-core`, `axil-vector` and the other packages with `axildb`:

- `axil_core::` becomes `axildb::`, `axil_vector::` becomes `axildb::vector::`, `axil_graph::` becomes `axildb::graph::`, and so on. `axil_decide` is now `axildb::judge`, and `axil_docs` needs the feature `deps`.
- Write `default-features = false` and name the parts you need, e.g. `features = ["vector", "graph"]`. The default set brings the program's dependencies too.
- The old packages stay on crates.io at 3.0.0 and get no new versions.

### Changed

- [**breaking**] Axil is one package, `axildb`, instead of 19: one version and one thing to install.
- [**breaking**] *(mcp)* a search across the projects of a workspace uses the embedding model too. It matched keywords only.

### Fixed

- *(ingest)* a database that `axil ingest` creates can be searched. Before, everything was stored but no search found it.
- *(ingest)* a second run skips files that didn't change. Before, it stored them again unless you gave `--resume`. Copies that earlier runs left are removed.
- *(ingest)* a changed file keeps its old text until the new text is stored, so a failed run no longer leaves it empty.
- *(ingest)* files that are gone from the folder are counted, and `--prune` removes their text. Files that can't be read are named, and PDF and Excel files, which it can't read yet, are counted.
- *(cli)* `axil store` says when it makes a database that can't be searched.
- *(cli)* `axil features` installs `axildb`. It named a package that doesn't exist.
- `cargo install axildb --features wasm-host` builds from crates.io.
- `--features core,http` and `--features core,scip` compile.

### Other

- *(bench)* LongMemEval on 3.0.0: Recall-QTC 96.3%, fusion 92.7%

## [3.0.0](https://github.com/FC4b/axildb/compare/axildb-v2.3.1...axildb-v3.0.0) - 2026-12-26

### Added

- every crate that needs axil-core 3 goes to 3.0.0
- *(hooks)* before an edit, memories about the function being edited
- *(cli)* recall-for-entity finds memories that name the code
- *(cli)* maintain links new memories to code and packs the graph file
- *(scip)* [**breaking**] an ingest makes the code graph match the index
- *(cli)* doctor warns when agent hooks run an axil too old for the database
- *(cli)* check the vector store's model on every open; reembed rebuilds every owner
- *(rerank)* blend the cross-encoder at weight 0.3 by default
- *(daemon)* serve deps refresh warm
- *(daemon)* serve foreground maintain warm
- *(daemon)* serve session-heal warm
- *(daemon)* serve beliefs --generate warm
- *(daemon)* serve worker run warm
- *(daemon)* serve auto-link warm
- *(daemon)* serve auto-capture and extract-entities warm
- *(daemon)* drain the hook queue on the open handle
- *(hooks)* ask the daemon before queueing a write
- *(vector)* register granite-embedding-small-english-r2
- *(daemon)* say whether this shell is served, and why requests were refused
- *(daemon)* wait out a daemon opening its database again
- *(daemon)* send the hot commands and the hooks' lookups to the daemon
- *(cli)* compact recall shows the matching piece (not recommended)
- *(recall)* return the piece of a long record that matched
- *(recall)* split long records into recall units per turn or fact
- *(recall)* a record's event_time says where it falls in time
- *(cli)* lease the database from its daemon before opening it
- *(core)* extract commands, and no entity for a whole command line
- *(cli)* the warm daemon core, started by hand
- *(cli)* axil contradictions, and an opt-in decide feature that runs the judge
- *(cli)* run one request in-process on the warm handle
- *(core)* route engine warnings through a settable diagnostic sink
- *(cli)* WarmDb::release, so a host can hand a refused command to a one-shot run
- *(hooks)* inject each record once per session
- *(mcp)* serve a core tool profile by default; --tools full for the rest
- *(cli)* recall uses an already-open database and caps its timeout workers
- *(cli)* hot commands use an already-open database when one is installed
- *(cli)* let an in-process request turn off the slow-query log
- *(core,cli,mcp)* [**breaking**] boot schema 2, one line per item in every section
- *(graph)* compact the graph file in `axil compact` when most of it is free
- *(cli,hooks)* context lines carry the fix, the cause and the reason
- *(indexer,cli)* tag fallback summaries low-confidence; boot skips them
- *(cli)* default boot budget, priority fill, one line per item
- *(vector,core)* embed queries and stored text on their own sides
- *(bench)* a harder recall eval — LongMemEval beyond hit rate, and a dogfood eval on the CLI path
- *(core,cli,mcp)* add axil resolve to close recorded errors

### Fixed

- *(decide)* the contradiction judge only runs where it was measured
- *(hooks,scip)* the second review of the lookups before an edit
- *(hooks,scip)* what a review found in the new lookups
- *(core,cli)* recall keeps the vectors it makes, and maintenance runs on Windows
- *(scip)* a name that several files define no longer joins them
- *(cli)* `scip refresh --if-stale` sees when index.scip is another project's
- *(recall)* find the right file and its nearest symbols
- *(scip)* [**breaking**] only a function, method or macro is called
- *(cli)* keep Resume Here in a read-only boot
- *(checkpoint)* always replay the latest checkpoint, with its age
- *(checkpoint)* keep a checkpoint when its own session closes
- *(fts)* report a held writer lock as busy, so a write waits for it
- *(cli)* doctor leaves a database its hooks' axil can't open unconverted
- *(cli)* the workspace bridge scan converts no member
- hooks never convert or repair a database under their time limit
- *(cli)* convert a legacy table index in the drainer, not a hook's lookup
- *(hooks)* run a queued job only on the database it names
- *(hooks)* queue a job again when its step gives up on a busy database
- *(daemon)* fail a vectorless auto-link on the open handle
- *(hooks)* leave a hook's write to its own drainer unless the daemon serves it
- *(daemon)* never run a queued step again after it panicked
- *(daemon)* reopen the handle when the entity gazetteer's sources change
- *(daemon)* wait for a typed write however long it runs
- *(daemon)* finish or hand back the queued job a stop lands in
- *(daemon)* check CARGO_HOME, GOPATH and GOMODCACHE for deps refresh only
- *(hooks)* give each database file a hook queue of its own
- *(daemon)* clear an earlier daemon's block before reporting ready
- *(daemon)* don't drop a queued step the stopping daemon can't run
- *(daemon)* keep drain.lock fresh while the queue waits
- *(daemon)* leave variables only unserved commands read out of the fingerprint
- *(daemon)* print a forwarded command's output in the order it printed it
- *(daemon)* read stdin ahead only for a command that reads it, up to a cap
- *(daemon)* a write whose output was too large to send is not run again
- *(daemon)* a holder without a lease is waited for, not waited on
- *(daemon)* a request that finds a change reopens in the background
- *(hooks)* a hook's lookup child stays inside the hook's budget
- *(hooks)* a hook's lookups end inside the harness's timeout
- *(daemon)* only a command it runs keeps the daemon from idling out
- *(daemon)* a daemon starting waits for one done shutting down to let go
- *(daemon)* ask for a lease again once the daemon is gone, and say why one was refused
- *(daemon)* compare a non-UTF-8 database path in its display form
- *(daemon)* lease before moving or removing database files
- *(cli)* the leased run reply comes with protocol 2, after the handshake
- *(cli)* a warm-up put off for a lease runs once that lease is refused
- *(cli)* the reopen after a lease never records ready over a shutdown that began
- *(cli)* a lease refused while the database reopens no longer leaves it closed for nobody
- *(cli)* a request during the reopen after a lease never takes the holder's writes for an overwrite
- *(recall)* make the ranking order deterministic
- *(recall)* keep code-index vectors out of memory recall's candidates
- *(cli)* the daemon logs that it opened the database again before it says it is ready
- *(cli)* status reports a daemon that answers while it shuts down as stopping
- *(cli)* a process waits for a daemon shutting down; status says a leased database is closed
- *(cli)* start reports a daemon that would not serve once none is left
- *(cli)* shutting down waits for background work; stop and start wait for a daemon still stopping
- *(cli)* no request runs on a stale handle; a store overwritten in place is left unclosed
- *(cli)* hello and shutdown are answered with every connection taken
- *(cli)* a daemon started through a symlink retires when the symlink moves
- *(cli)* the daemon's idle timeout counts the time the machine slept
- *(cli)* daemon send exits 125 when no daemon answers, reads stdin only when the command would
- *(cli)* a run directory per database; clients trust only their own daemon
- *(core)* GraphState and PrewarmReport are non-exhaustive
- *(core)* read a failed command's output for failures only
- *(cli)* only the daemon process takes signals; record ready before announcing it
- *(cli)* a daemon stopped while opening is not blocked; start waits for one already starting
- *(core)* stop minting entities from quoted phrases
- *(core,cli)* a `..` in a relative database path walks what it names
- *(cli)* a database whose open prints is not served in-process
- *(core,runtime,scip)* every library print goes through the sink; lint it
- *(cli)* a request carries every variable the parser reads, not just AXIL_DB
- *(cli)* a store that reads its record from a terminal is not served
- *(cli)* a request that panics poisons the warm handle; one reopen at a time
- *(cli)* stop context-savings --format clashing with the global --format
- *(cli)* give recall --rerank a candidate pool past --top-k
- *(cli)* a relative --db finds its project root
- *(vector)* pin embedding model downloads by revision, sha256 and size
- *(hooks)* keep recall warnings; name the file index record pre-edit
- *(core,cli)* heal --embed-internal reports rows it could not embed
- *(core,cli)* re-embed records re-inserted while detached; inspection opens apply no notes
- *(cli)* keep a context-block section heading with its first hit
- *(runtime)* a plugin registered into a database holds it weakly
- *(cli)* a recall waiting for a worker slot gives up at its deadline
- *(cli)* build with indexer but without scip
- *(hooks)* reopen files and searches on a session start; ids on every line
- *(indexer,core,cli)* never add code-index vectors implicitly; say why
- *(cli,indexer)* report files left out for size on every path that scans
- *(cli,indexer)* never walk an unmarked or home directory for freshness
- *(core,indexer,cli)* report internal rows without vectors; embed them only on request
- *(cli)* refuse a warm command whose handle lacks what its own open provides
- *(cli)* match a warm handle on its companion files, and open it one way
- *(cli)* a deadline-bounded recall waits for a worker slot until its deadline
- *(core,cli)* doctor reports orphaned vectors; heal --reindex removes them
- *(cli,indexer)* [**breaking**] keep the freshness scan out of the database's files
- *(cli)* end cleanly when the reader closes stdout
- *(boot)* show at most three open errors, so decisions fit the hook budget
- *(core,cli)* fill boot rows in strict priority order
- *(hooks)* log only this project's own edits in the session manifest
- *(cli)* size init/install vector stores for the configured model
- *(core)* catch and repair an _entities key index an older binary left stale
- *(cli)* rank flat boot decisions and errors by decayed importance
- *(hooks)* never judge an OS-lock holder's drain.lock by its age
- *(hooks)* drain lock on Windows and on filesystems without OS locks
- *(hooks)* remind to store on task completion only when nothing was stored
- *(cli)* cut the boot narrative budget on a char boundary
- *(hooks)* hold the drain lock with an OS file lock
- *(cli)* cut the boot narrative budget on a char boundary
- *(cli,hooks)* boot --topic, busy databases in hook lookups, and waiting writers
- *(vector)* keep every model unprompted until recall's rescoring window is fixed
- *(ask)* route through recall; time narrows the window instead of replacing relevance
- *(cli,core)* CLI recall weights sum to 1 and follow --alpha as documented
- *(cli,hooks,rerank,docs)* boot shows newest sessions; no blank recall hits; rerank reads real text
- *(hooks,vector)* hooks never write in the foreground; session state outlives the turn
- *(vector,core,cli,mcp)* never let a broken vector store go silent

### Other

- *(cli)* the full-text lock test waits out a lock another test's child holds
- *(cli)* three tests pass on Windows, one without the graph
- *(daemon)* the fake daemon keeps a lease's end before it replies
- *(daemon)* wait for a lease's connection to end before asking again
- *(cli)* wait out a lock in the slow-query test's reads too
- *(hook)* rename a rewritten stub brain into place
- *(cli)* one helper waits out a lock another test's child holds
- *(cli)* retry the rebuild tests' read of the stored model too
- *(cli)* retry a fixture step or a store read refused as busy
- Merge branch 'feat/insert-cost' into dev
- Merge branch 'integrate/recall-core' into dev
- Merge branch 'feat/daemon-d7' into dev
- mark granite-small experimental wherever the models are listed
- Merge branch 'review/auto-capture-regex' into dev
- *(daemon)* name a stored entity so the warning test's recall reads the graph
- Revert "feat(cli): compact recall shows the matching piece (not recommended)"
- Merge branch 'review/recall-core' into dev
- *(daemon)* say what the daemon serves typed, and where its vector search differs
- *(daemon)* check a session's hook lookups are served by the daemon
- *(daemon)* check each hot command is served exactly when the build serves it
- *(daemon)* a served session leaves what one-shot runs leave
- *(daemon)* a core-only build has no command for the manifest's job
- *(daemon)* wait out an inherited lock handle in the election test
- *(daemon)* jobs left at a stop go to a drainer
- *(daemon)* the hook queue drains in the daemon
- *(daemon)* a session's hooks need no lease
- *(daemon)* pin the hook queue protocol with the drain thread
- *(hooks)* run a queued job's steps through a JobRunner
- *(daemon)* compare the merged streams on the fixture as both runs start it
- *(hooks)* give the killed lookup child time to start on a loaded machine
- *(cli)* no dead-code warnings for daemon-only helpers off unix
- *(daemon)* after the last lease a request is told starting or unavailable
- *(daemon)* a leased hook's recall grants no lease of its own
- *(daemon)* number a run's ids once across its outputs, fixture ids kept
- *(daemon)* name the hook deadline among the variables a served command never reads
- *(daemon)* pin the run replies a daemon gives before the version check
- *(daemon)* tidy the forwarding client
- *(daemon)* a daemon whose executable is touched retires
- *(daemon)* a client of another build runs the command itself
- *(daemon)* a client that leaves early leaves the daemon serving
- *(cli)* stdin given back after a read-ahead is what the command reads
- *(daemon)* the forwarding client, and its output against the one-shot binary
- *(daemon)* three daemon unit tests hold on a core-only build
- *(daemon)* run the daemon tests on a core-only build too
- *(daemon)* AXIL_DAEMON=off asks for no lease
- *(cli)* hold the handle before asking for the lease that must wait for it
- *(cli)* the lease tests allow for a holder not counted out yet; say what reloaded
- *(cli)* commands the daemon does not serve lease the database
- Merge branch 'feat/daemon-d4' into dev
- Merge branch 'feat/entity-recall' into dev
- describe what entity extraction finds now
- Merge branch 'feat/rerank-window' into dev
- *(cli)* the warm daemon page; start reports only its own daemon's block
- *(cli)* drive the daemon as a user does: election, crash, clean exits, retire, reload, log
- *(cli)* daemon core: paths, wire format, state, server (not wired in yet)
- Merge branch 'feat/daemon-d3' into dev
- Merge branch 'feat/decide-review-edge' into dev
- Merge branch 'dev' into feat/daemon-d3
- *(cli)* one table of what each hot command needs from a warm handle
- Merge branch 'fix/cli-bugs' into dev
- Merge branch 'feat/tokens-mcp-entities-dedup' into dev
- Merge branch 'fix/small-fixes' into dev
- Merge branch 'fix/vector-integrity' into dev
- Merge branch 'feat/daemon-d2' into dev
- *(cli)* say which --watch modes stop when stdout closes
- *(cli)* hot commands on a warm handle match the one-shot binary
- drop phase tags and stale text from gate scripts and comments
- *(cli)* split run() into process setup and command dispatch
- *(cli)* route output and stdin through a capturable layer
- Merge branch 'feat/phase-28-boot-budget' into step7-integration
- Merge branch 'feat/phase-28-context-why' into step7-integration
- Merge branch 'feat/phase-28-entity-index-v2' into step7-integration
- Merge branch 'feat/phase-28-graph-adjacency-v2' into step7-integration
- Merge branch 'fix/phase-28-small-bugs' into step7-integration
- *(graph)* say that a hook's first graph read may write
- *(cli,skills)* split memory with Claude Code auto-memory
- *(hooks)* keep the drain lock tests from seeing a spawned child's lock
- Merge branch 'feat/phase-28-hook-fixes' into step6-integration
- *(vector)* scan exactly instead of building the graph in every process

## [2.3.1](https://github.com/FC4b/axildb/compare/axildb-v2.3.0...axildb-v2.3.1) - 2026-09-25

### Other

- update Cargo.lock dependencies

## [2.3.0](https://github.com/FC4b/axildb/compare/axildb-v2.2.1...axildb-v2.3.0) - 2026-09-24

### Added

- *(cli)* stamp git describe into the version string
- *(lifecycle)* per-table lifecycle policy + wire dead healing knobs

### Fixed

- *(core,cli)* report a broken axil.toml instead of silently using defaults
- *(cli)* over-fetch recall for every post-filter, not just --type/--table
- *(cli)* over-fetch recall when --type/--table filters
- *(cli,mcp)* apply axil.toml handle settings on every open path
- *(cli,mcp)* parse --where conditions positionally
- *(cli)* guard add-vector's default space like store --vector
- *(cli)* keep bare heal from purging aged records when auto_compact is off
- *(cli)* make ingest's chunk-insert retry idempotent
- *(cli)* stop reembed and store --vector from destroying the vector store
- *(cli)* stop build.rs from recompiling axildb on every build
- *(core,vector,mcp,memory)* land phase 27 codex-review hardening
- *(cli)* add --limit to `axil since` to match generated docs

### Other

- Merge pull request #34 from FC4b/dev
- *(cli,mcp)* drop the build_configured wrapper now that the builder applies config

## [2.2.1](https://github.com/FC4b/axildb/compare/axildb-v2.2.0...axildb-v2.2.1) - 2026-07-19

### Other

- update Cargo.lock dependencies

## [2.2.0](https://github.com/FC4b/axildb/compare/axildb-v2.1.2...axildb-v2.2.0) - 2026-07-18

### Added

- *(graph,cli,mcp)* lineage chains with per-hop metric deltas
- *(vector,cli,mcp)* user-supplied vectors — store --vector, similar, named spaces
- *(ql,cli,mcp)* AGG aggregations with group-by
- *(cli,mcp)* where-clause AND expressions + contains + query tool
- *(cli)* store --embed auto-creates a missing vector store

### Fixed

- *(vector,ql,ci)* keep the R&D-loop release a minor bump
- *(core,cli,mcp,clients)* second review round — Opencode + Codex findings
- *(cli,mcp,ql,core)* review fixes — quote guard, parent deltas, typed group keys
- *(cli)* probe vector store before attaching engines in open_with_embedder

### Other

- *(cli,mcp,ql,core,vector,clients)* simplify pass over the R&D-loop features

## [2.1.2](https://github.com/FC4b/axildb/compare/axildb-v2.1.1...axildb-v2.1.2) - 2026-07-14

### Fixed

- *(windows)* survive npm .cmd shims, ONNX DLL mismatch, and scip-python crash

## [2.1.1](https://github.com/FC4b/axildb/compare/axildb-v2.1.0...axildb-v2.1.1) - 2026-07-12

### Other

- *(release)* independent per-crate versioning

## [2.1.0](https://github.com/FC4b/axildb/compare/axildb-v2.0.1...axildb-v2.1.0) - 2026-07-11

### Added

- *(cli)* self-verifying import report for embeddings
- *(cli)* typed cache subcommand so it appears in axil --help
- *(cache)* semantic answer cache extension with code-aware invalidation
- *(cli)* portable memory export/import (JSONL, dedup)
- *(cli)* Wave 3 — OpenCode integration via a local plugin (no npm)
- *(cli)* Wave 2 — Antigravity CLI and Qwen Code hook dialects
- *(cli)* Wave 1 — Codex, Copilot CLI, and Droid hook dialects
- *(cli)* axil mcp install + installer hygiene for the terminal-agent waves
- *(cli)* move the brain hook into the binary + AGENTS.md by default

### Fixed

- *(cli)* hook binary handshake, Antigravity injection wiring, import report surface
- *(cli)* register cache feature in the features CATALOG
- *(cli)* Antigravity works — plugin mechanism + stdin/pipe hang fixes
- *(cli)* codex apply_patch edit capture — patch body is at tool_input.command
- *(cli)* address review of the hook-capture probe
- *(cli)* resolve 15 code-review findings across the terminal-agent waves

### Other

- Merge remote-tracking branch 'origin/main' into dev
- *(cli)* golden-fixture gate for hook dialects + run axildb tests in CI
- *(agents)* terminal-agent integrations + axil hook capture probe

## [2.0.1](https://github.com/FC4b/axildb/compare/axildb-v2.0.0...axildb-v2.0.1) - 2026-06-30

### Fixed

- *(vector)* adaptive HNSW search `ef` so recall@10 holds at scale — the nightly
  large-N oracle (N=20000) caught recall dropping to ~0.78 under a fixed `ef`;
  `ef` now widens with the graph population, restoring recall@10 ≥ 0.90 at 20k
- *(release)* prebuilt archives now ship the self-contained binary (onnxruntime
  is statically linked — there is no sidecar lib to bundle); aarch64-linux builds
  on a native ARM runner; a `workflow_dispatch` tag input can (re)build a tag's
  archives when a release-plz tag push doesn't trigger the workflow

## [2.0.0](https://github.com/FC4b/axildb/compare/axildb-v1.2.0...axildb-v2.0.0) - 2026-06-30

### Added

- *(encryption)* wire encryption-at-rest end-to-end via process-wide cipher (T17)
- *(core)* pull-based recall_delta on a durable semantic event log (Phase 26 T14)
- *(cli)* axil ext new scaffold + single-source guest SDK (Phase 26 T10)
- *(core)* single-writer / read-only-reader concurrency contract (Phase 26 T11)
- *(recall)* --type taxonomy filter + function-not-topic guidance

### Fixed

- *(review)* address Phase 26 validation review findings
- *(branch)* point-in-time-consistent branch create from live handle (Phase 26 T15)
- *(cli)* surface the read-only/degraded fallback under writer contention (Phase 26 review #6)
- *(core)* reverse-orphan detector + reembed heal path (Phase 26 T2)

### Other

- *(release)* honest install instructions + kill cargo-dist double-workflow trap (T1)
- *(core)* compute importance decay lazily at read time (Phase 26 T16)
- *(dist)* prebuilt binaries via cargo-dist + cargo-binstall, bundle ONNX, wire CI (Phase 26 T1)

## [1.1.1](https://github.com/FC4b/axildb/compare/axildb-v1.1.0...axildb-v1.1.1) - 2026-06-23

### Other

- release v1.1.0

## [1.1.0](https://github.com/FC4b/axildb/compare/axildb-v1.0.0...axildb-v1.1.0) - 2026-06-23

### Added

- *(code-intel)* Phase 23 CodeGraph gap triage — MCP instructions, boot SCIP nudge, adaptive code-context budget

### Other

- *(release)* centralize internal deps in [workspace.dependencies]; bump 1.0.0 → 1.1.0
- *(code-intel)* route code-graph hint through extension_blocks; dedup budget glue
- recall-quality CI gate, numbers-integrity policy, AGENTS.md drift guard
