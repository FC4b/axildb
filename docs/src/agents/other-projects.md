# Your Other Projects

You work in `web`, and you ask your agent how the `api` project checks a token.
Without help it has to find that project first, then read through it. If Axil is
installed in both, it asks the database of `api` instead:

```bash
axil code-search "check token" --project api
axil recall "why do tokens expire after an hour" --project api
```

## The map

Axil keeps one small file for you, the map of your projects with Axil:

```bash
axil projects          # one line each: name, language, folder, what it is
axil projects --json
```

```text
api (@acme/payments) · typescript · D:/work/api · Takes the money
web · typescript · D:/work/web · The shop
```

A project gets on the map by itself: when you run `axil install` in it, or when
an AI session starts in it. The map holds names and folders, no memories and no
code. Those stay in each project's own database.

| System | File |
|---|---|
| Linux | `~/.config/axil/projects.toml` (or below `$XDG_CONFIG_HOME`) |
| macOS | `~/Library/Application Support/axil/projects.toml` |
| Windows | `%APPDATA%\axil\projects.toml` |

It is on your computer only. Axil sends it nowhere.

## How the agent finds out

When your prompt names another project of the map, the prompt hook adds one line:

```text
[axil] The project api is in D:/work/api and has an index and a memory of its own.
Ask it from here: axil code-search "<name or words>" --project api, …
```

It comes once in a session for each project, and for at most two projects a
prompt. A name that is also an everyday word, such as `api` or `docs`, counts
only beside a word like "project" or "repo", or in quotes.

An agent without prompt hooks reads about `axil projects` in the instructions
that `axil install` writes. Over [MCP](mcp.md), the tools `recall` and
`code_search` take a `project`.

## `--project`

`--project` takes the name of the project's folder, the name in its
`Cargo.toml`, `package.json`, `pyproject.toml` or `go.mod`, or the path of its
folder. It works with the commands that look something up: `recall`, `code-search`,
`recall-for-file`, `fts` and `get`. The paths in an answer are relative to that
project, whose folder is told on stderr.

One project is asked at a time. An MCP server that runs in the other project
holds its database. The command then says so, and names the folder, so that the
agent can read the files there. A project with
[encrypted records](../advanced/encryption-at-rest.md) answers only with its key
in the environment.

## Keep a project out

```bash
axil projects hide           # this project; or: axil projects hide <name>
axil projects share          # back on the map
axil projects forget <name>  # one that you moved or deleted
```

`hide` puts a file `private` into the project's `.axil` folder, so the project
stays off the map until you share it again. It is no lock: whoever can read the
folder can still open the database there.

To have no map at all, set `AXIL_PROJECTS=off`. Set it to a whole path to keep the map
in another file.

A temporary folder and a second working copy (`git worktree`) are never put on
the map.

## Coming from workspaces

Up to 4.4, you listed your projects in an `.axil-workspace.toml`. That isn't
needed any more, and its commands are gone:

| Before | Now |
|---|---|
| `axil workspace init`, `add`, `status` … | nothing to do; `axil projects` shows the map |
| `axil recall-across "…" --across api` | `axil recall "…" --project api` |
| `axil consent …` | `axil projects hide` for a whole project |
| `axil bridge …`, `axil trace-record` | gone, with nothing in their place |
| MCP `recall` with `across` | MCP `recall` with `project` |

Your databases stay as they are. A record whose read consent you set to private
isn't shown to other projects. The Rust module `axildb::workspace` is still
there, but deprecated.
