<p align="center">
  <img src=".github/assets/logo.png" alt="" width="120" />
</p>

<h1 align="center">Mithrandiff</h1>

<p align="center"><strong>Bugs shall not pass.</strong></p>

Mithrandiff reviews your GitHub pull requests with a model you choose, such as one running on
your own machine. It is a single program written in Rust, with its dashboard built in.

- **Reviews with context.** It reads the diff, looks around in the repository, knows your code
  from an index and follows your team's conventions. A security pass, a secrets scan and a
  check for vulnerable dependencies come with it.
- **Few, useful comments.** Findings are checked again before they are posted, and those
  without enough confidence are left out.
- **A merge check.** Set a minimum confidence, and pull requests below it do not pass.
- **Gentle on a local model.** Reviews wait in a queue with the limits you set. A new push
  cancels the review of the old commit.
- **Learns.** It suggests rules from the feedback on its comments, and you decide which apply.
- **For coding agents too.** The same data is available over MCP, and `mira review` checks a
  branch before you push it.

## Start

You need a PostgreSQL database, an OpenAI-compatible model endpoint, and a GitHub App or token.
To build it, you need Rust and Node.js.

```sh
(cd ui/mira && npm ci && npm run build)
cargo build --release --locked -p mira-cli --features ui
cp serve.example.yaml mira.yaml   # Set llm.base_url and llm.model.

export DATABASE_URL=postgresql://user:password@localhost/mira
export ADMIN_PASSWORD=...         # For the first start only.
export MIRA_WEBHOOK_SECRET=...
export MIRA_GITHUB_APP_ID=... MIRA_GITHUB_PRIVATE_KEY=@/path/to/key.pem
target/release/mira serve --config mira.yaml --port 8800
```

Open `http://localhost:8800` and send the App's webhooks to `/github/webhook`. Nothing is
posted to GitHub until you add `--publish`.

- [Guide](docs/guide.md): every feature and setting
- [Arch Linux package](packaging/arch/README.md), with a systemd service
- [Plan](docs/plan.md): what comes next

Commands, settings and the service still use the project's earlier name, `mira`.

## How it fits together

![GitHub sends webhooks to the queue, which starts a review when a slot is free. The review sends the diff and files to your model, looks up package versions on OSV.dev, posts findings and a check to GitHub and stores its history in PostgreSQL. A push also updates the code index, which asks the model for summaries. The browser uses the dashboard API, and coding agents reach the same API through the MCP server. A terminal can run a single review. The queue, review, index, API and MCP server are one program.](docs/diagrams/architecture.svg)

## Compared with Mira

Mithrandiff started as a fork of [Mira](https://github.com/miracodeai/mira). This compares it
with Mira's code of 20 December 2026, the last one the fork took over. **Mira may have changed
since.**

| | Mira | Mithrandiff |
| --- | --- | --- |
| Platforms | GitHub, GitLab, Forgejo, Bitbucket Cloud | GitHub |
| Database | SQLite or PostgreSQL | PostgreSQL |
| Models | OpenAI-compatible endpoints, Responses API, AWS Bedrock, Codex CLI | OpenAI-compatible endpoints |
| Installation | Docker image, with Railway, Fly.io and Render configs | One binary, Arch Linux package |
| Reviews at the same time | No limit across pull requests | A limit you set, the others wait in a queue |
| Push during a review | The old review goes on | The old review is cancelled |
| Merge check | Shows whether the review completed | Can also require a minimum confidence |
| File too large for one request | The end is left out | Reviewed in parts |
| Moved code | The model works it out from the diff | The model is told which lines only moved |
| Findings that are not posted | Not in the dashboard | In the dashboard, with the reason |
| Coding agents | No MCP server | MCP server |
| Comparing models | Benchmark on public pull requests | `mira bench` on your own past reviews |

Mira can also warn about other open pull requests that touch the same code, and review each
part several times to keep what most runs agree on. Mithrandiff does neither.

Choose Mira if you need another platform, SQLite or Docker. Mithrandiff is made for GitHub
and a model on your own hardware.

## Origin

Mithrandiff was rewritten in Rust. Its dashboard, prompts and logo come from the Mira
contributors. [How the port went](docs/port.md) lists what differs in detail. The last version
in Python, which already had the queue, the minimum confidence and MCP, is commit
[`98a1749`](https://github.com/alucryd/mira/tree/98a1749d52a60b251a64c92b5cc783a117293a30).

Licensed under [Apache 2.0](LICENSE). This project is not affiliated with Mira's authors, nor
with the Tolkien Estate or Middle-earth Enterprises.
