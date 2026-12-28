<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset=".github/assets/mithrandiff-dark.webp" />
    <img src=".github/assets/mithrandiff-light.webp" width="100%" alt="Mithrandiff — Bugs shall not pass." />
  </picture>
</h1>

<p align="center">
  <a href="#start">Quick start</a> ·
  <a href="docs/guide.md">Guide</a> ·
  <a href="#how-it-fits-together">Architecture</a> ·
  <a href="#compared-with-mira">Compared with Mira</a> ·
  <a href="docs/plan.md">Roadmap</a>
</p>

**Mithrandiff reviews GitHub and Forgejo pull requests with a model you choose.** Run it on your own
hardware or connect to an OpenAI-compatible endpoint. One Rust binary serves the dashboard
and runs the reviews.

- **Repository context.** Mithrandiff checks the diff against the code index and your team's
  conventions. It also scans for secrets, security issues and vulnerable dependencies.
- **Verified findings.** A second pass checks each finding before posting it. Findings below
  the confidence threshold stay in the dashboard.
- **Merge checks.** Set a minimum confidence score for a pull request to pass.
- **Local model support.** Limit how many reviews run at once. A new push cancels the review
  of the previous commit.
- **Team rules.** Mithrandiff suggests rules based on your feedback. You decide which to adopt.
- **CLI and MCP.** Run `mithrandiff review` before pushing a branch or give coding agents access to
  review data through MCP.

## Start

You need an OpenAI-compatible model endpoint and a GitHub App, GitHub token or Forgejo token.
The same binary uses [SQLite by default or PostgreSQL](docs/guide.md#set-up-the-database)
when you set `DATABASE_URL`.
To build it, you need Rust and Node.js.

```sh
(cd ui && npm ci && npm run build)
cargo build --release --locked -p mithrandiff-cli --features ui
cp serve.example.yaml mithrandiff.yaml   # Set llm.base_url and llm.model.

# SQLite stores data in ./data/indexes/_app.db. For PostgreSQL, uncomment this line.
# export DATABASE_URL=postgresql://user:password@localhost/mithrandiff
export ADMIN_PASSWORD=...         # For the first start only.
export MITHRANDIFF_WEBHOOK_SECRET=...
export MITHRANDIFF_GITHUB_APP_ID=... MITHRANDIFF_GITHUB_PRIVATE_KEY=@/path/to/key.pem
target/release/mithrandiff serve --config mithrandiff.yaml --port 8800
```

Open `http://localhost:8800` and send the App's webhooks to `/github/webhook`. Nothing is
posted to GitHub until you add `--publish`.

For [Forgejo](docs/guide.md#use-forgejo), replace the GitHub App variables with
`MITHRANDIFF_FORGEJO_API_URL=https://git.example.org/api/v1` and
`MITHRANDIFF_GIT_TOKEN`. Point the webhook at `/forgejo/webhook`.

For a systemd service, see the [Arch Linux package](packaging/arch/README.md).
If you used it when it was called Mira, [most old names still work](docs/guide.md#names-from-before).

## How it fits together

![GitHub sends webhooks to the queue, which starts a review when a slot is free. The review sends the diff and files to your model, looks up package versions on OSV.dev, posts findings and a check to GitHub and stores its history in SQLite or PostgreSQL. A push also updates the code index, which asks the model for summaries. The browser uses the dashboard API, and coding agents reach the same API through the MCP server. A terminal can run a single review. The queue, review, index, API and MCP server are one program.](docs/diagrams/architecture.svg)

## Compared with Mira

Mithrandiff started as a fork of [Mira](https://github.com/miracodeai/mira). This compares it
with Mira's code of 20 December 2026, the last one the fork took over. **Mira may have changed
since.**

| | Mira | Mithrandiff |
| --- | --- | --- |
| Platforms | GitHub, GitLab, Forgejo, Bitbucket Cloud | GitHub, Forgejo |
| Database | SQLite or PostgreSQL | SQLite or PostgreSQL |
| Models | OpenAI-compatible endpoints, Responses API, AWS Bedrock, Codex CLI | OpenAI-compatible endpoints |
| Installation | Docker image, with Railway, Fly.io and Render configs | One binary, Arch Linux package |
| Reviews at the same time | No limit across pull requests | A limit you set, the others wait in a queue |
| Push during a review | The old review goes on | The old review is cancelled |
| Merge check | Shows whether the review completed | Can also require a minimum confidence |
| File too large for one request | The end is left out | Reviewed in parts |
| Moved code | The model works it out from the diff | The model is told which lines only moved |
| Findings that are not posted | Not in the dashboard | In the dashboard, with the reason |
| Coding agents | No MCP server | MCP server |
| Comparing models | Benchmark on public pull requests | `mithrandiff bench` on your own past reviews |

Mira can also warn about other open pull requests that touch the same code, and review each
part several times to keep what most runs agree on. Mithrandiff does neither.

Choose Mira if you need another platform or Docker. Mithrandiff works with GitHub or Forgejo
and a model on your own hardware.

## Origin

Mithrandiff is a Rust rewrite of Mira. Its dashboard and prompts build on the work of the
Mira contributors. The name combines *Mithrandir*, one of Gandalf’s names, with *diff*.

[How the port went](docs/port.md) lists what differs in detail. The last version
in Python, which already had the queue, the minimum confidence and MCP, is commit
[`98a1749`](https://github.com/alucryd/mithrandiff/tree/98a1749d52a60b251a64c92b5cc783a117293a30).

Licensed under [Apache 2.0](LICENSE). This project is not affiliated with Mira's authors, nor
with the Tolkien Estate or Middle-earth Enterprises.
