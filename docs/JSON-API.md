# CLI JSON contract

Reporting commands emit a common envelope on stdout:

```json
{
  "cmd": "search",
  "db": "/path/to/aemon.db",
  "result": { "query": "connect", "hits": [] }
}
```

This replaces the previous bare-array/bare-object JSON output. Consumers must
read command-specific fields under `result`. Human-readable output is unchanged
apart from corrected freshness warnings and explicit failure exit codes.

| Invocation | Fields under `result` |
| --- | --- |
| `search QUERY --json` | `query`, `hits` |
| `outline QUERY --json` | `query`, `hits` |
| `get ID --json` | entry metadata, `body`, `body_chars`, expansion/budget flags, `freshness` |
| `fresh TARGET --json` | `target`, `freshness`, `guidance` (or close `matches`) |
| `ls --json`, `stats --json` | `corpora`, including per-corpus freshness |
| `resolve QUERY --json` | `query`, `libraries` (or `plan` with `--auto`) |
| `models --json` | `models` (key presence only; never credentials) |
| `crawl status --json` | `sources`, including last status and age in hours |
| `audit --json` | `audit` |
| `sources --format json` | `recipes` |
| `serve --json` | `bind`, `jobs`, `read_only_commands`; exits without listening |

`sources --format json --out FILE` retains its existing bare manifest-file format.
Errors still appear on stderr; a failed command is not guaranteed to emit JSON.

## Routing and coverage

`search --auto --decider SPEC` and `outline --auto --decider SPEC` override the
configured routing-model role for that invocation. Existing named model specs and
provider specs work. An OpenAI-compatible example is
`--decider openai:http://127.0.0.1:8082/model-name`.
The routing override wins over `--rerank` (or outline's legacy `--provider`);
those options still control reranking. `--no-cache` bypasses cached decisions,
query variants and reranks. Decision keys include model endpoint and model name.
An unavailable decider falls back to the heuristic plan, with a stderr warning.

Search appends model-reported missing libraries as `kind: "gap"` rows. These have
`id: 0` and are not fetchable documentation. Real hits precede gap rows, and gap
rows do not count toward a successful search. Outline returns real entries only.
A gap warns that neighboring results do not document the missing library.

## Freshness and exits

Freshness reports `release` and `built_year` when known, plus `age_years` and
`stale`. Staleness means the local ingest year is more than two calendar years
old, not that the upstream release is obsolete. Missing timestamps have no known
age and are not automatically marked stale.

| Exit | Meaning |
| --- | --- |
| 0 | Success (including stale `fresh` without `--check`) |
| 2 | No usable search/outline results, or unknown freshness target |
| 3 | `get` ID does not exist |
| 5 | `fresh --check` found a stale snapshot |

Argument parsing and other operational errors may also be nonzero; inspect stderr.

## HTTP transport

`aemon serve --jobs 4` shares a listener across four workers; `--jobs 0` uses the
available CPU count. There is no authentication: keep the listener on loopback or
a trusted network.

`POST /rpc` accepts `{"args":["search","connect","--json"]}`. Its reply wraps
CLI output as `{"stdout":"...","stderr":"...","code":0}`. Parse stdout again
to read the CLI envelope. HTTP 200 means the CLI executed, not that its exit code
was zero. Malformed argv is HTTP 400, forbidden commands/options are 403, and
bodies over 64 KiB are 413. Search may update model caches, but corpus mutations,
`crawl` commands other than `status`, client-selected databases/remotes, and
`sources --out` are forbidden.

The integration suite builds a synthetic docset in a temporary directory, invokes
the real binary, and uses only loopback HTTP model fixtures. It does not ingest
into the user's corpus or require a running model service. Builds and tests run
in CI.
