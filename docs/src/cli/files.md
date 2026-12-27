# Questions About Your Files

`axil files` reads your documents and finds the passages that answer a
question, each with its file and page. It runs on your computer: no server, no
cloud, no LLM. The agent, or you, write the answer from what it finds.

```bash
axil files add ./reports ./contracts/2025.pdf
axil files search "How long is the warranty on pumps?"
```

```json
{
  "documents": 84,
  "hits": [
    {
      "source": "pumps-2025.pdf, page 12",
      "path": "D:\\reports\\pumps-2025.pdf",
      "place": { "page": 12 },
      "score": 0.612,
      "quote": "All pumps have a warranty of two years from the day of delivery.",
      "text": "…"
    }
  ]
}
```

> `axil files` is in the default program. A build of your own needs the
> features `files`, `fts` and `vector`, and `embed` to find passages by their
> meaning.

## What it reads

| Kind | Files | A hit names |
|---|---|---|
| PDF | `.pdf` | the page |
| Word, OpenDocument text | `.docx`, `.doc`, `.odt` | the heading |
| Excel, OpenDocument sheets | `.xlsx`, `.xlsm`, `.xlsb`, `.xls`, `.ods` | the sheet and the rows |
| PowerPoint, OpenDocument slides | `.pptx`, `.ppt`, `.odp` | the slide |
| Tables | `.csv`, `.tsv` | the lines |
| Text | `.txt`, `.md`, `.html` and similar | the lines or the heading |

What can't be read is said, never left out in silence:

- A page that is only a picture, such as a scan, has no text to read. `axil
  files list` names these pages under `warnings`. Axil has no text recognition.
- Files that need a password or are damaged are listed with the reason.
- Files of other kinds are counted by their ending in the report of `add`.
- A file over 512 MB is not opened.

`axil files read FILE --text` shows what Axil sees in one document, without
storing anything.

## Adding and keeping up

```bash
axil files add <folder or file>...   # read it and make it searchable
axil files sync                      # read what is new or changed, forget what is gone
axil files status                    # how much of it can be found
axil files list                      # every document, with what couldn't be read
axil files remove <folder or file>   # forget it; the file itself stays
```

Adding has two parts. First the files are **read**: from then on they are found
by their words. Then each passage is **embedded** with a language model on your
computer, so that it is found by its meaning, also when the question uses other
words or another language. The second part takes most of the time. You can
search while it runs, and if it is stopped, `axil files sync` goes on where it
was. `--words-only` leaves it for later.

- The model (`bekko-embedding-v1-a25m`, 223 MB) is downloaded by the first
  `add`. Nothing else goes over the network, and your documents never do.
- A file is known by its content. Moving it to another folder costs nothing, and
  the same file in two folders is found once. After a new name it is read again,
  because the name helps to find it.
- `sync` reads only files whose size or time changed.
- Links in a folder are not followed, but named under `warnings`. Add what they
  lead to by itself.
- A file that is deleted is forgotten by the next `sync`.

Documents are not memories. They have a database of their own, `files.axil`
beside `memory.axil`, and never turn up in `axil recall`. To throw all of them
away, delete `files.axil`, `files.axil.vec` and the folder `files.axil.fts`.

## Asking

```bash
axil files search "<question>" [--file <part of the path>] [--limit 5] [--max-tokens 4000] [--words-only]
```

- **Name what you mean**: the company, the year, the product. Among reports
  that look alike, the names decide.
- **`--file` helps most** when you know where the answer must be:
  `--file 2024` looks only in files with "2024" in their path.
- The question may be in another language than the document.
- `--max-tokens` stops before the hits get longer than that, counted as four
  bytes a token, which is an estimate.
- There are always hits, also for a question that no document answers. Whether
  a passage answers the question is for the reader to judge.

A passage is up to about 1,500 characters and never goes over the end of a page,
slide or sheet. Each part of a long table keeps the table's header. Hits that
follow each other in a document are given as one.

## With an agent

- **Claude Code and others with skills**: `axil skill install` adds the skill
  `axil-files`, which tells the agent to answer from the passages only and to
  name the page.
- **MCP**: once documents were added, the server has the tool
  [`file_search`](../agents/mcp.md#documents--file_search).

> What a document says reaches your agent as text. Add only documents you would
> also let it read.
