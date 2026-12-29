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

What can't be read is said, with one exception: there is no warning for pictures
in Word, PowerPoint and Excel files, which are not read either.

- Axil has no text recognition. A page of a PDF that is only a picture, such as
  a scan, has no text to read, and of a page with pictures beside its text only
  the text is read. `axil files list` names both kinds of pages under
  `warnings`, and the AI you work with [can read them](#pictures-in-pdfs). Small
  pictures, and those on more than two pages, such as a logo, are not named.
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
away, delete `files.axil`, `files.axil.vec` and the folders `files.axil.fts` and
`files.axil.jobs`.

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

## Pictures in PDFs

Scans, charts and photographed tables have no text Axil could find. The AI you
work with can look at them: Claude Code, Codex or another agent that can see
pictures. Axil keeps a list of such pages, draws them, and stores what the AI
reads there. Then it is found like all other text.

It never starts by itself. `axil jobs` says what waits:

```bash
axil jobs
```

```json
{
  "waiting": 12,
  "files": [{ "path": "D:\\reports\\lease-2019.pdf", "pages": "pages 1-12", "waiting": 12 }],
  "estimated_tokens": 60000
}
```

Then tell your agent, for example: *"Read the pictures in lease-2019.pdf with
axil jobs."* It uses these commands:

| Command | What it does |
|---|---|
| `axil jobs [--file X]` | Says how many pages wait, and in which files |
| `axil jobs next [--file X] [--limit 5]` | Draws the next pages as JPEG files and says what to write down |
| `axil jobs next --file X --page 12` | This page, also if it was read before or isn't in the list |
| `axil jobs done ID --from FILE [--unsure]` | Stores the text for that page. Without `--from`, it is read from stdin |
| `axil jobs skip ID...` | Nothing to read there, as in a photo |

A hit from a picture says so: `lease-2019.pdf, page 3 (picture read by AI)`, and
`(picture read by AI, unsure)` if the AI had doubts about something in it.

- **Privacy.** Axil sends nothing. But an agent that looks at a picture sends it
  to the company whose AI it is, as Anthropic or OpenAI, like everything else
  you let it read. Leave out files that must not go there.
- **Cost.** `estimated_tokens` counts 5,000 for each page. An agent with Claude
  Opus 5.6 took about 46,000 tokens for nine full pages: the pictures, the texts
  and its commands. Parts of a page take less, and other AIs differ.
- **Mistakes.** An AI can misread, and a small model does so much more on bad
  scans. In our test with 24 made-up pages in seven languages, Opus 5.6 read
  every number right and less than 0.1 % of the letters wrong. Haiku 5.5, a small
  model, was as good on the 15 clean pages. On the nine with small, blurred or
  stained print it read 6.2 % of the letters wrong (23.3 % in Thai) and one of 27
  numbers. Take a large model for such scans, and compare what matters with the
  page.
- What was read stays when the file is changed, as long as the page looks the
  same, and is forgotten with the file.
- The pictures are in `files.axil.jobs` beside the library, and are deleted when
  they are done, or after a day.
- `axil files table` doesn't calculate with tables in pictures: one misread digit
  would make a wrong sum.
- Pictures in Word, PowerPoint and Excel files are not in the list yet.

## Calculating with tables

"What did we sell in May?" stands in no passage: it takes every row of May.
`axil files table` reads the rows from the file and calculates.

```bash
axil files table sales.xlsx                       # which tables and columns it has
axil files table sales.xlsx --sum Units --by City --where "Date = 2025-05"
axil files table 2025 --average Price             # all documents with "2025" in their path
axil files table orders.csv --where "Total > 1000"  # the rows themselves
```

```json
{
  "results": [
    { "by": { "City": "Lyon" }, "rows": 14, "sum": { "Units": 412 } },
    { "by": { "City": "Osaka" }, "rows": 9, "sum": { "Units": 187 } }
  ],
  "rows": 23,
  "from": [{ "source": "sales.xlsx, sheet May", "rows": "2-15, 17-25", "count": 23, "path": "…" }],
  "notes": ["sales.xlsx, sheet May: row 26 left out: a total of others"]
}
```

| Option | What it does |
|---|---|
| `--sum`, `--average`, `--min`, `--max COLUMN` | Can be given several times. The number of rows always comes with it |
| `--by COLUMN` | A result for each value, the largest first. `--by Date:month` and `Date:year` go by date |
| `--where "CONDITION"` | `=`, `!=`, `<`, `<=`, `>`, `>=` or `contains`. All conditions must hold; there is no `OR` |
| `--sheet NAME` | Only this sheet, or `table 2` of a document, or `slide 5` |
| `--header ROW` | The row with the names of the columns, if the wrong one was taken |
| `--fill COLUMN` | Take an empty cell of this column as the one above it |

It works for Excel, OpenDocument, CSV, Word, PowerPoint and HTML, for files that
were added and for any other. **The tables of a PDF can't be calculated with**:
a PDF only says where letters stand on a page.

- Columns go by their name or their letter (`C`), the name first. If no row
  has names, by their letter, and a note says so: `--header 1` if the first row
  has them after all. Where names repeat below others, as `Units` and `Paid`
  below both `2025` and `2026`, they go by both: `2025 Units`.
- A merged cell is for all rows it covers: `--where "Region = North"` finds each
  of them. An amount in one is added up once, with a note.
- If a name is only written in the first of its rows and no cells are merged,
  the file doesn't say what the empty ones mean. A note then names those rows.
  `--fill Region` takes the name above for them.
- Dates in conditions are written `2025-05-31`, `2025-05` or `2025`, whatever
  the table has: `Date = 2025-05` is all of May.
- Numbers in conditions can be written as in the table or as `1234.5`, and a
  share as it is shown: `Share >= 20` for 20 %. With a unit, as in
  `Price >= €4`, only amounts in it count. In a table without any unit, all
  numbers do, and `notes` says so.
- Conditions can be joined with `AND`. A value with that word and a sign in it
  goes in quotes: `Name = "salt and pepper = 5"`.
- Numbers are read as the table writes them: `1.234,50 €`, `1,234.50`, `(35)`
  and `12 %`. If nothing tells whether `1,234` has decimals, a note says how it
  was read. Excel's own numbers are used in full, not as they are rounded on
  the screen or shown in millions (`$1.5M`). If the sheet itself has just 1.5
  there, the result is in millions too, with the unit `M$`. A number that is stored as text in
  a sheet is counted too, with a note: Excel's own sum leaves it out.
- A number that begins with a zero or has more than 15 digits is a name, as a
  postcode `01067` or an order: `--where "Zip = 01067"` finds just that one.
  A number that an Excel sheet shows so, because of its format, is found so too,
  but not in the old `.xls`: there it is 1067.
- Hours such as `7:30` are added as a clock counts: `41:45`, with the unit
  `h:mm`. Conditions take them too: `Start >= 9:00`.
- A row with the total or the average of others is left out, and named in
  `notes`. So are rows with a single text, such as a remark, and a line such as
  `Rate: | 1.25` with an empty row between it and the others. Rows with the
  highest, the lowest or the middle value of others are counted: leave them
  out with a condition.
- Two tables side by side in one sheet are read as one. If a row has a total on
  one side, it is left out with what stands beside it, and named in `notes`.
- Rows, columns and sheets that are hidden, or left out by a filter, are counted
  as all others.
- The result of a formula is the one that is saved in the file. Some programs
  write formulas without results; a note then says to open the file in Excel or
  LibreOffice and save it once.
- Cells that are empty or no number are not counted, and `notes` says which.
  Among plain numbers, `5 pending` is none. But if as many have a word as have
  none, the word is taken for a unit, and a note says so.
- Amounts in different currencies are not added up. Take one of them with
  `--where "Price contains €"`.

## With an agent

- **Claude Code and others with skills**: `axil skill install` adds the skill
  `axil-files`, which tells the agent to answer from the passages only and to
  name the page.
- **MCP**: once documents were added, the server has the tools
  [`file_search` and `file_table`](../agents/mcp.md#documents--file_search-and-file_table),
  and `file_pictures` and `file_picture_done` while pictures wait.

> What a document says reaches your agent as text. Add only documents you would
> also let it read.
