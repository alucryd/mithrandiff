# Guide

Mithrandiff reviews GitHub and [Forgejo](#use-forgejo) pull requests with an OpenAI-compatible model. It only reports its
results locally until you add [`--publish`](#publish-github-reviews-and-checks). It also
serves the [dashboard](#try-the-dashboard) and
[tools for coding agents](#connect-coding-agents-over-mcp). Storage defaults to SQLite. Set `DATABASE_URL` to use PostgreSQL.

Coming from the Python version? The server
[takes over its database](#set-up-the-database), and the [checklist](../packaging/arch/TRIAL.md)
covers the switch. "As in Python" in this guide refers to that version.

## Run a read-only server

Start with a test repository and its own webhook. Mithrandiff sends the title, description and
selected diffs of pull requests to your configured model. Treat the endpoint and deployment
file as trusted.

1. Copy [serve.example.yaml](../serve.example.yaml) outside the repository. Set
   `llm.base_url` to the API root including any `/v1` suffix, and `llm.model`
   to a model available there. If its ID has a slash, see
   [hosted and fallback models](#hosted-and-fallback-models). `review_model` takes precedence. The client
   appends `/chat/completions`. Set `api_key_env` to an environment variable
   name if the endpoint needs a bearer token. Empty or omitted means no key.
2. Set `MITHRANDIFF_WEBHOOK_SECRET` to match GitHub. For a GitHub App, set
   `MITHRANDIFF_GITHUB_APP_ID` and `MITHRANDIFF_GITHUB_PRIVATE_KEY` (PEM or `@/path/to/key.pem`).
   For a repository webhook, set `MITHRANDIFF_GIT_TOKEN` to a read token instead.
   The integration needs read access to pull requests and contents.
3. From the repository root, start the server.

```sh
cargo build --release --locked -p mithrandiff-cli
target/release/mithrandiff serve --config /path/to/mithrandiff.yaml --port 8800
```

4. Check `curl -fsS http://127.0.0.1:8800/health`. It reports process liveness.
   Route GitHub pull request deliveries through your HTTPS reverse proxy to
   `POST /github/webhook` or `/webhook`. The server binds to loopback by
   default. Use `--host` to change it. `--github-api-url` overrides the API
   base for testing. Use only a trusted URL because it receives credentials.
   `--osv-api-url` does the same for vulnerability lookups, without credentials.

Each finished review emits one JSON line on stdout with its PR, run ID and
result. Check `status`, `failed_chunks`, `model_errors`, `findings` and
`token_usage`. Add `--show-findings` to include comment text, suggestions and
the summary. These can contain private code. This option only controls local
output. Only the explicit deployment YAML is used.

To run the server under systemd on Arch Linux, use the
[`mithrandiff` package](../packaging/arch/README.md). It installs beside the Python
service with its own account, configuration and port.

## Preview a confidence check

Set these deployment settings to simulate a minimum score of 4 while keeping
GitHub read-only.

```yaml
review:
  max_concurrent_reviews: 1
  max_concurrent_chunks: 1
  walkthrough: true
  min_merge_confidence: 4
```

Inspect `result.confidence.score`, `result.confidence.gate_failed` and
`result.conclusion` in the local output. A minimum of 0 disables the gate.
Values from 1 to 5 set the lowest passing score. The threshold is independent
of per-comment filtering. Skipped reviews are exempt.

**With a minimum, the check also fails if a file was left out** because of
`review.max_file_size`, `review.max_diff_size` or `filter.max_files`, whatever the score.
Raise the limit, or comment `@mithrandiff review-rest` if the file fits on its own. Files left
out by `filter.exclude_patterns` or because they are generated do not count.

Publishing or setting a positive minimum turns on the walkthrough unless
explicitly disabled. It adds a sequential model call after chunk reviews.
The model returns a PR summary and an integer `confidence_score.score`.
Mithrandiff adjusts this score using retained findings, coverage and unresolved
bot threads. A blocker caps an optimistic score at 2, three warnings cap it at 3, and one or
two at 4, so a minimum of 5 allows no open warning. A missing score,
disabled walkthrough or unavailable thread history fails an enabled gate.

## Use Forgejo

Each server uses one forge. Set the following variables in place of the GitHub App
credentials. The API root must include `/api/v1` and any path prefix your instance uses.
Only use a trusted URL. Mithrandiff sends the bot token there.

```sh
export MITHRANDIFF_FORGEJO_API_URL=https://git.example.org/api/v1
export MITHRANDIFF_GIT_TOKEN=...       # Forgejo bot account token
export MITHRANDIFF_WEBHOOK_SECRET=...  # A separate random secret
export MITHRANDIFF_BOT_NAME=reviewer
mithrandiff serve --config /path/to/mithrandiff.yaml --port 8800
```

1. Give the bot read access to the repository, pull requests and its own user profile.
   For publishing, give it write access for reviews, issue comments, labels and commit
   statuses. Use a dedicated account with access only to the desired repositories.
2. Add a [Forgejo webhook](https://forgejo.org/docs/latest/user/repository/webhooks/)
   pointing to `https://reviews.example.org/forgejo/webhook`. Use POST, JSON and the
   matching secret. Subscribe to pull requests, issue comments and pushes.
3. Open a test PR and check the JSON output. Add `--publish` to enable inline reviews,
   the walkthrough, commit statuses and repository discovery. Check the
   `Mithrandiff` status on a second push before requiring it for merges.

Use `@reviewer help` in the PR conversation to see commands. Forgejo may deny
collaborator permission lookups to a bot with repository write access. In that case
list trusted users in the deployment YAML. This example restricts commands to those
users across all repositories served by this process.

```yaml
commands:
  allowed_users: [alice, bob]
  allow_repo_write_access: false
```

The same `--forgejo-api-url` option or environment variable works for a single PR.
Use `--token` or `MITHRANDIFF_GIT_TOKEN`. Mithrandiff never forwards `GITHUB_TOKEN`
to Forgejo.

```sh
mithrandiff review --pr https://git.example.org/team/project/pulls/42 --dry-run
```

Forgejo reviews use the full PR diff on each push and check earlier findings to
avoid duplicates. The self-check reads CI results from the reviewed commit’s
combined status and excludes Mithrandiff’s own status. Resolve threads in Forgejo. Automatic thread resolution and
inline reply commands are GitHub-only. The commit status shows pending, success
or failure. A superseded or cancelled review finishes with failure on its old SHA.

## Publish GitHub reviews and checks

Use a GitHub App on a test repository with **Pull requests** and **Checks**
write permissions. Start the server with the same environment and config as
before, adding `--publish` only when you want writes.

```sh
target/release/mithrandiff serve --config /path/to/mithrandiff.yaml --port 8800 --publish
```

Mithrandiff starts a check named `Mithrandiff` on the fetched head SHA. It rechecks the head
before posting a comment-only review with inline findings and suggestions.
Low confidence fails the check without casting a changes-requested vote.
A separate walkthrough comment describes the whole pull request.
A review waiting for [others to finish](#controlling-load) shows the same check as
queued, on the latest commit. `review-rest` does not.
To enforce the result, require the `Mithrandiff` check in the target branch's rules.
Verify `check_published` first. A missing permission can leave a review visible
without a check. The local `conclusion` describes the intended result.

- `delivery` distinguishes delivered, partial, failed, unknown and skipped
  writes. On a batch validation rejection (422), Mithrandiff tries individual
  comments. It avoids resending a write whose result is unknown.
- A new push or shutdown cancels outstanding review work and attempts to
  close the check. GitHub may have accepted a write before cancellation.
  Inspect `check_error` and stderr if GitHub did not confirm a check update.
- Mithrandiff suppresses a finding matching an open bot thread by path,
  anchor, severity and title. The model also sees the titles of the 30 latest open and the 30 latest
  resolved findings of the pull request, and is told not to raise them again. The security pass
  and the search for simpler code see them too.
- `@mithrandiff reject: <reason>` also tells the model why, so that it does not come back with the
  same problem in other words. The reason only counts from people who may use `reject`, and
  while the thread is resolved. The model sees its first 400 characters, as a quote. Forgejo has
  no reasons.
- After a push, Mithrandiff reviews the whole diff again, but tells the model which lines are
  new since the last complete review, so that it looks closely at those and at what they
  can break. This needs the shared database. After a rebase, or if somebody asks with
  `@mithrandiff review`, nothing is marked and everything gets the same attention. The step
  "Preparation" in the timeline says which of the two it was.
- Such a review of a push only posts warnings and blockers with a confidence of at least 0.8, and does
  not look for simpler code. `@mithrandiff review` asks for everything again.
- The model reads the pull request's description, and is told not to report a choice or
  limitation it states. It still reports security problems and code that does something
  else. The security pass and the self-check do not see the description.
- A finding can end with a folded prompt for a coding agent that fixes it. The model
  writes it, so read it before you use it.

### Summary and walkthrough

The review starts with a summary of its findings, and a comment on the pull
request holds the walkthrough. A colored box at the top gives the verdict, with the
merge score and its reason. Below are the model's description, a note on each
changed file, and any files that failed or were skipped. The states and scores are
Python's, the layout is our own.

- The logo, the severity badges and the stars for the merge score are images in this
  repository's `.github/assets/review`, as GitHub cannot show them from the binary. If they do
  not load, their text appears instead.

- Each review updates the same comment, including one Python posted with the same
  account. Mithrandiff never edits a comment by someone else.
- The summary takes one more model request and only covers findings that are about
  to be posted. A review without new findings posts no summary, only the
  walkthrough. If the request fails, Mithrandiff keeps the review's first summary.
- The walkthrough is written next to the review once every pass has started, if
  `max_concurrent_chunks` or the [requests at once](#controlling-load) leave room.
- Set `review.include_summary: false` or `review.walkthrough: false` in the YAML
  to skip either.
- Set `review.show_unverified_findings: true` to also list findings the self-check
  could not confirm, and those about a line of a changed file that is not in the
  diff, as GitHub takes no comments there. The latter must meet the usual severity and
  confidence, but the self-check does not see them. Unlike in Python, neither lowers the
  score.
- If the reply has no description, Mithrandiff asks up to twice more. With a minimum
  score, it does the same for a missing score.
- A small folded diagram shows how the changed files relate, unless
  `review.walkthrough_sequence_diagram` is `false`. Mithrandiff only posts flowcharts it
  can rewrite in a form GitHub displays, and drops anything else.
- **Key files to review** lists the model's most critical findings, if they were
  kept, and threads still open from earlier reviews. Unlike Python, Rust does not
  repeat them in the review's own summary.
- **Blast Radius** lists indexed repositories that depend on this one, unless
  `review.blast_radius` is `false`. A review only names private repositories if its own
  repository is private. Mithrandiff learns that a repository became private from its next
  review or when the App is installed on it. **Until then, reviews of public repositories
  can still name it.**
- `review.pr_summary` adds release notes to the pull request's description, with
  one more model request. It is `disable` by default. `append` keeps the author's
  text and updates Mithrandiff's own block. `replace` **overwrites the whole description**.
  `review-rest` leaves the description alone.
- `walkthrough_published` is `false` if GitHub did not accept the comment. The
  reason is on stderr and the check is unaffected.
- Unlike Python, the comment only appears once the review is done. Until then the
  `Mithrandiff` check shows progress. If every chunk fails, the comment is not updated.

## Guide reviews

Set `review.custom_instructions` in the deployment YAML to control the language,
tone and style of everything Mithrandiff writes, for example `Write in French.` The
limit is 4,000 characters. As in Python, the prompt tells the model that these
instructions never change which findings it reports.

With the [shared database](#set-up-the-database), each review also
follows what is set in the dashboard, served by either server.

- Custom instructions on the [Settings page](#change-settings-in-the-dashboard)
  replace the ones in the YAML.
- The active rules on the **Rules** page are added to the review prompt: all those a
  person wrote, for every repository and then for this one, followed by the ten
  [suggested by Mithrandiff](#learn-from-feedback) with the most samples.
  A rule can be limited to [technologies](#rules-for-a-technology).
- The team conventions in the [code index](#keep-the-index-up-to-date), up to 16,000
  characters of each file and 24,000 in total.
- The `AGENTS.md` of every folder above a changed file, the closest first, with the same
  limits. These need no index. Mithrandiff reads them from the base branch, so a pull
  request cannot change the rules it is reviewed with.

Changes take effect on the next review without a restart. If the rules cannot be
read, the review runs without them and stderr says so.
Rules and conventions come on top of `llm.max_context_tokens`, so leave room for long ones.

### Rules for a technology

A rule can be only for some of about 60 languages, frameworks and tools, in every repository
or in one. A review gets it if it changes a file of one of them. Files can belong to several:

| Technologies | Files | Examples |
|---|---|---|
| Languages and file formats | By extension or name | Rust: `.rs` files and `Cargo.toml`. GitHub Actions: `.github/workflows` and `action.yml` |
| Whole projects: dbt, MuleSoft, Helm, Android | Everything in the folder of a known file, and below | dbt: `dbt_project.yml` |
| Frameworks such as Rails, Django or Next.js | Files of its languages in such a folder | Rails: Ruby and templates next to `bin/rails` |

[`technologies.json`](../mithrandiff-core/src/technologies.json) has the complete list.
Frameworks that only show in the contents of a file, such as Spring, are not in it.

Mithrandiff looks for these folders in the base branch and in the pull request itself. The
**Scope** tab of a repository shows what it found in the default branch. An admin can add a
technology there to turn it on or off. On sends its rules to every review, marked with the
technology they are for, and the model decides which files they fit. Off sends them to none.
If the files cannot be listed, stderr says so, and the review gets the rules of every
technology that depends on a folder and is not turned off. The others need no list.

MCP clients can limit a rule too, with `technologies` in `create_learning`.

## Change settings in the dashboard

With the [shared database](#set-up-the-database), values set in the
dashboard replace those in the deployment YAML. Either server can save them.

- **Settings > Review:** every `filter` and `review` option Rust supports. Lists
  replace the YAML's list. **Reset** goes back to the YAML's value. Endpoints,
  credentials and `commands` come only from the YAML. The page needs the Rust server.
- **Settings > Models:** the models for reviews, the security pass and indexing, and the
  [thinking modes](#thinking-mode). The API style is ignored.
- **Review Policy tab of a repository:** its destination branches for automatic
  reviews.
- **Scope tab of a repository:** files that its reviews and index leave out, on top of
  `filter.exclude_patterns`, and its [technologies](#rules-for-a-technology). Use **Update
  Index** to remove files that are already indexed.

Changes apply to the next webhook or review. A new `max_concurrent_reviews`
or `model_slots` applies to reviews already waiting once the next webhook arrives. If the database
is unavailable or a stored value is invalid, Mithrandiff logs it and keeps the last
usable settings, so an outage does not lift the merge gate or the review limit. If it has
not read a repository's excluded files since it started, or they are invalid, reviews and
indexing of that repository fail instead of reading files you excluded.

Like the Python server, Rust does not read `.mithrandiff.yaml` from the repositories it
reviews.

## Resolve fixed threads

Before each review, and after [reading the replies](#reply-to-findings), Mithrandiff asks the
model whether its own unresolved findings are fixed in the current files, then resolves the
confirmed ones. Resolved blockers no
longer lower the merge confidence. Set `review.auto_resolve_conversations: false`
to disable it.

- This adds one model request per open finding, so that the model looks at nothing else.
  They run before the review chunks. `max_concurrent_chunks` or the
  [requests at once](#controlling-load) decide how many run at the same time.
- The model sees the whole file up to 2000 lines, if it fits. Of longer files it sees 50 lines
  on each side of a finding, so a fix further away may leave the thread open.
- `thread_resolution` in the JSON output counts checked, fixed and resolved
  threads and failed requests. Without `--publish` nothing is resolved, so use
  `fixed` to judge the model first.
- Threads stay open if the file is deleted, renamed or unreadable, if a finding does not fit, if
  the model's answer is unusable, or if the head commit changed meanwhile.
- Only comments by the bot account with Mithrandiff's severity badge are considered.

The verdict comes from a model reading untrusted code. Require human review for
changes where a wrongly resolved finding would matter.

## Use pull request commands

Subscribe the GitHub App or webhook to **Issue comments** and **Pull request
review comments**. Mention the bot by
`--bot-name` or by the App's own handle in a pull request comment.

| Command | Effect |
| --- | --- |
| `@mithrandiff review` | Review the current commit. Also retries a failed review. |
| `@mithrandiff review-rest` | Review files that were skipped or failed. The author may use it after a failed review. Needs the shared database. Aliases: `rest`, `continue`. |
| `@mithrandiff pause` | Stop automatic reviews by adding the `mithrandiff-paused` label. |
| `@mithrandiff resume` | Remove the label. The next push is reviewed. |
| `@mithrandiff help` | List the commands. |
| `@mithrandiff <anything else>` | Answer a question about the pull request. |

A manual review joins the same queue and bypasses the author, branch, pause and
`ignore` filters. It is a no-op while that pull request is already under review.
Without `--publish` only the two review commands are accepted, because the
others write to GitHub.

Repository write access is required by default. The author of a pull request may also use
`review-rest` without it, if part of the last review failed, nothing was pushed since, and reviews are not
paused. The deployment YAML accepts the
same `commands` section as Python: `allowed_users`, `blocked_users`,
`allow_repo_write_access` and overrides per command. A failed permission lookup
denies the command. Denials and failures are logged to stderr, not posted.

### Reply to findings

Reply to a finding with `@mithrandiff reject` to resolve its thread. `dismiss`,
`resolve` and `ignore` do the same. Mithrandiff confirms it in the thread and, unlike
Python, updates the score, the walkthrough and the check right away. If the commit has
changed, a review is running, or the last one was not complete, the next review does that. With any other text Mithrandiff answers in the
thread. If it reads the reply as a disagreement, it also resolves the finding,
provided the author may use `reject`. Threads started by people are never
resolved.

Replies that do not mention Mithrandiff are read at the start of the next review, unlike in
Python. For each thread, the model checks the explanation against the code:

- If the code confirms it, Mithrandiff says so. It also resolves the thread if everybody who
  replied may use `reject`. Otherwise it asks a maintainer to do that, as an author must not
  talk it into passing their own pull request.
- If not, it says why and the thread stays open.
- It says nothing if somebody only says that they fixed it. The
  [check for fixed threads](#resolve-fixed-threads) decides that from the code.

This takes one conversation with the model for each such thread, at most 10 per review. It
skips outdated threads, bots and `blocked_users`, and answers each reply once. It needs
`--publish` and `review.auto_resolve_conversations`.

With the [shared database](#set-up-the-database), replies appear in
the Python dashboard and each rejection is stored with the finding's category,
severity and title, so that the finding does not count as [accepted](#learn-from-feedback)
after the merge.

Questions and replies need `--publish` and the `ask` permission. They use the
review model one at a time, so allow for one request on top of the
[review limits](#controlling-load). A diff that exceeds `max_context_tokens` is
cut at the end, and excluded files are left out of it. Everything Mithrandiff posts in answer to a comment carries a hidden
`<!-- mithrandiff:reply -->` marker, which keeps it from answering itself when it runs
with a personal token.

## Learn from feedback

With `--publish` and the [shared database](#set-up-the-database),
Mithrandiff suggests rules based on what people wrote in their reviews. Each waits in the dashboard until
an admin approves it. Subscribe to **Pull requests** so merges reach the server.

- When a pull request is merged, findings nobody rejected count as accepted.
  Comments people left on the diff are stored too, except answers to Mithrandiff's findings,
  which would only teach it what it already found.
- Unlike Python, counting rejections leads to no rules. A rule against a whole category
  or folder would hide right findings too. Suggestions from older versions stay until
  an admin decides on them or deletes them.
- Once an admin approved or rejected a suggestion, new feedback does not change its text.
- An admin can delete a rule in its panel on the Rules page, or all those listed with the
  status **Off**. A deleted suggestion does not come back: the database keeps it, hidden, with
  the state `deleted`. Reviews no longer follow it. Only the request that looks for patterns in
  human comments still names it, as rejected, so that the model does not suggest it again.
- If the merge added human comments, the review model looks for patterns in the
  50 most recent ones. This is one request, queued with
  [questions and replies](#reply-to-findings). Older comments are left out if they
  exceed `llm.max_context_tokens`.
- Set `llm.include_author_metadata: false` to keep comment authors out of that
  prompt.

A merge is recorded once. If GitHub cannot be read, nothing is recorded and
stderr says so. Author and branch filters do not apply to learning.

## Record statistics

With `--publish` and the shared database, Mithrandiff records what the dashboard's
contributor and review pages show, in the same rows as Python. Subscribe to **Pull
requests**, **Pull request reviews** and **Pushes**.

- Pull requests count when Mithrandiff reviews them automatically, and again when merged.
  Their state and requested reviewers follow every event, whatever the filters.
- Reviews by people count, except on their own pull requests. An approval without
  a real comment is marked as such. Unlike Python, it is not if GitHub fails to
  list the comments.
- Commits count once they are pushed to the default branch, unless
  `filter.allowed_authors` or `filter.blocked_authors` excludes who pushed them.
- A repeated delivery is counted once. A failed write is logged on stderr.

Activity from before Mithrandiff was installed is read from GitHub when a repository is added,
and for every repository when an admin presses **Refresh from GitHub** on the reviewers
page. The App needs read access to **Contents** and **Pull requests**.

- Repositories take turns in the background. Nothing shows the progress. If something could
  not be read, stderr says that the history is incomplete.
- Each pull request takes two or three requests to GitHub. Mithrandiff pauses when fewer than 200
  are left in the hour, so large repositories can take hours.
- A restart stops it. Refresh again to finish. Nothing is counted twice.
- GitHub does not say when a pending review was requested, so the pull request's creation
  counts. Unlike in Python, a time known from a webhook stays.

## Keep the index up to date

With `--publish` and the shared database, a push to the default branch updates the
code index of a repository that was indexed before. Subscribe to **Pushes**. The App
needs read access to **Contents**. Admins start the first index
[in the dashboard](#index-repositories-from-the-dashboard).

- Mithrandiff reads the changed files at the branch's latest commit, asks the model for
  summaries and describes their folders again. Files without changes, or with less
  than 100 characters, need no model request.
- More than 50 changed files, or a forced push, compare the whole repository, from
  one download.
- Files that could not be read or summarized keep their old entries, and the next push
  tries them again. The list of repositories shows **Incomplete** until then, with the number
  of files. After a restart during a run, the next push checks every file.
- The model also lists the functions and types of a file, and what they use in other files.
  In **Rust, TypeScript, JavaScript and Python** files, both come from the code instead, and the
  model only describes them. A call such as `store.save()` does not say where `save` is, so
  there the model's answer counts, if the file has such a call.
  - A Rust crate is found by the name of its folder.
  - In TypeScript, `@/` and `~/` are the source folder. For other aliases and for packages of
    the same repository, the model's answer counts. Links stop at a file with `export *`.
  - A file with `require` or `module.exports` keeps the model's answer.
  - Strings with SQL link to the tables they name. If a pull request changes a table in a
    `.sql` file, the review sees which functions have queries on it.
  - A file that was indexed before an upgrade gets this when it changes, or when an admin
    [summarizes every file again](#index-repositories-from-the-dashboard).
- Repositories take turns. Summaries can run next to reviews and add up to
  `index.llm_concurrency` model requests, 8 by default. **For a local model, set
  [the requests at once](#controlling-load) instead.**
- Requests use the dashboard's indexing model and temperature, then
  `llm.indexing_model`, then `llm.model`. `index.max_file_size` and
  `filter.exclude_patterns` apply too.
- A summary can use 16,384 output tokens, or `llm.max_tokens` if that is higher. A model
  Mithrandiff knows gets its own limit instead, up to 32,768. Local models that always think
  may need more: raise `llm.max_tokens` if `missing_files` says "cut off by the output limit".
- Each run prints one JSON line with the numbers of updated, removed and missing files.
  `missing_files` gives the reason for each.
- Mithrandiff lists the packages in manifests and lockfiles of up to 16 MiB, whatever
  `filter.exclude_patterns` says. This needs no model request.
- Team conventions come from `AGENTS.md`, `CONTRIBUTING.md`, `CONVENTIONS.md`,
  `STYLE.md`, `STYLEGUIDE.md`, `.github/copilot-instructions.md` and `.cursorrules`.
- [Reviews use the index](#what-reviews-learn-from-the-index), also without `--publish`.

### What reviews learn from the index

If the index covers a changed file, its folder or code that uses it, the review
request also has:

- Summaries of these folders, of the changed files and of files they import.
- Functions and types from the changed files, and the functions that use them,
  directly or through one other file. Mithrandiff reads up to 20 files at the reviewed
  commit for this. If not all of it fits, functions that the diff touches come first, then
  what uses the changed files, then the rest of the changed files, and tests last.
- Other repositories that depend on this one, under the same privacy rule as the
  walkthrough.

This takes up to `review.context_token_budget` tokens, 8,000 by default, but at most a quarter of
`llm.max_context_tokens`, and only what the diff and the rules leave of `llm.max_context_tokens`. Requests to a small
local model therefore stay within the limit, though they **get longer and slower**. Set
`review.code_context` to `false` to turn it off. The security pass and the
walkthrough do not get this context. If the index cannot be read, the review runs
without it and stderr says so.

### Leave compile errors to CI

If the reviewed commit has CI checks when the review starts, the request lists their names, and
tells the model to leave it to them whether the code compiles. Models are often wrong about that,
and spend much time on it. A check that does not build the changed code can hide such an error from
the review if its name suggests that it does. Without CI checks, nothing changes.

### Let the model look around

As in Python, the model can read and search files of the repository at the reviewed
commit before it submits its review, for example to check who calls a function that
changed. This needs no index, and works for `mithrandiff review --base` too. It is **on by
default and takes several model requests** for each part of a diff, one after the other.

- Unlike in Python, a search looks at every text file and shows the functions around the
  matches. The first search of a review downloads the repository once and keeps it in memory
  until the review ends, up to 256 MiB of text. If that fails, a search reads the 40 files that
  fit best, and says so.
- It can also read a function or type by its name, wherever it is defined, and a file as it
  was before the pull request.
- It can also ask what uses a function or type. In Rust, TypeScript, JavaScript and Python this
  tells apart functions of the same name, by what each file imports. Uses that stay unclear,
  such as `cart.add()` without the type of `cart`, are listed apart, and so are those in other
  languages. This reads the reviewed commit, not the index.
- It only sees this repository, not the code of its libraries. Searches skip lockfiles, images
  and folders such as `vendor/`. A search that finds nothing says why, so that the model can
  correct it.
- `review.agentic_max_hops` is how often the model may ask, 10 by default. After that it
  has to submit what it has.
- `review.security_agentic: false` turns this off for the security pass only, and
  `review.agentic_tools: false` for all. So does `review.code_context: false`.
- `review.second_look: true` asks once more, in the same conversation, for problems the
  model noticed but held back. It finds more, but some of it is noise, and takes one more
  request for each part of a diff. If it fails, the review stands. It is off by default
  and does not apply to the security pass or to reviews without tools.
- The files take up to 80,000 characters, but only what is left of
  `llm.max_context_tokens`. Set that to what your model can take. If nothing is left, the
  review is a single request.
- The endpoint must support tool calls. With vLLM, that takes
  `--enable-auto-tool-choice` and a `--tool-call-parser`. If it refuses tools, Mithrandiff says
  so on stderr, reviews in a single request and does not try them again until it restarts.
- Common credential patterns in the files are masked, as in the diff.

### Scan indexed packages for vulnerabilities

With `--publish`, Mithrandiff looks up the packages of every indexed
repository on [OSV.dev](https://osv.dev) at startup, every hour, and for one repository
after its manifests changed. The dashboard's vulnerability pages show the result.

- As in Python, **the names and versions of all these packages leave your network**, except
  those an npm or Cargo file marks as coming from elsewhere. Set
  `MITHRANDIFF_VULN_POLL_INTERVAL=0` to turn scans off, or to another number of seconds.
  `review.osv_scan` only controls [the lookup in reviews](#vulnerability-lookup).
- The version in a lockfile counts, not the range in the manifest. Without a lockfile, Mithrandiff
  looks up the version in the range, which can report a vulnerability you do not have. An
  exact version in a manifest also counts if the lockfile belongs to another folder.
- Alerts disappear when the version is no longer used or OSV.dev no longer lists it. If a
  lookup fails, they stay and stderr says that the scan is incomplete.
- Several lockfiles in one repository all count. Python reads one of them outside npm, so
  running both servers can make these alerts come and go.

### Index repositories from the dashboard

This needs `--publish` too. Without it, indexing stays with Python and the dashboard
does not offer it.

- When the App is installed or gets more repositories, open dashboards ask admins
  whether to index them and show an estimated cost. GitHub sends these events to
  every App.
- Mithrandiff also compares its list with GitHub at the start, and when an admin opens the
  dashboard. This adds repositories it missed while it was stopped. Only the dashboard's
  comparison takes repositories off the list, and only if GitHub's list could be read
  completely. **Their reviews and index stay in the database.** Older activity of
  repositories added this way needs a refresh on the reviewers page.
- When a repository is renamed, its settings, rules, reviews and index move to the new
  name, once a running index has finished. This needs the App's **Repository** event. If
  Mithrandiff was stopped at that moment, redeliver the event from the App's settings on GitHub.
  Nothing moves if both names already have data for the same pull request or file.
- A repository's page can update its index, or summarize every file again. An update also
  summarizes unchanged files that have no summary yet, for example because an older version
  left out files with less than 600 characters. Pushes do not. Until a new
  summary is stored, the old one stays.
- Cancelling keeps the finished files. If it was the first index, the repository counts
  as skipped until someone indexes it from its page.
- If some files fail, the page says how many. The next push or update adds them. If all
  of them fail, the repository is marked as failed and pushes do not index it.
- After a restart during a first index, the repository still shows as indexing. The next
  push or update continues it.
- When the App is uninstalled, the dashboard asks whether to keep or delete the data. As
  in Python, deleting takes the repositories off the list and clears their skipped
  webhooks. **Their reviews and index stay in the database.**

### Analyze existing code

Reviews only look at what a pull request changes. The **Analysis** tab of a repository, for
admins, looks for problems in the code that is already there.

1. Enter a folder, or leave it empty for the whole repository, and select **Check size**. It
   shows how many files and at least how many tokens that takes. A whole repository can keep
   a local model busy for hours.
2. Select **Start analysis**. It reads the latest commit of the default branch in batches, with
   the passes, rules, technologies and self-check of reviews. Findings show up after each batch
   and stay if you cancel or the server stops. An analysis does not continue after that, and
   loses the batches it was working on.
3. Choose the findings to **open issues** for. Nothing is written to GitHub before.
4. **Mark as fixed** or **Dismiss** the others. They move to **Show closed**, where you can
   reopen them. A new analysis starts with an empty list and can find them again.

- It covers the files the index would, so excluded files are left out, and the model cannot
  open them either. Unlike in reviews, that includes an excluded `AGENTS.md`. Files above `index.max_file_size` are only counted.
- Security findings of a public repository stay in the dashboard, as an issue would reveal
  them before they are fixed. So do others with words such as "SQL injection", "insecure" or
  "missing validation". That does not catch everything, so read a finding before you open
  its issue.
- A finding that seems to match an issue from an earlier analysis links to it. It compares the
  file with the title, or with the category and the lines nearby, so check before you open
  another one.
- The GitHub App or token needs permission to write **Issues**. One analysis runs at a time,
  over all repositories. Several batches run next to each other, and together they share the
  [requests at once](#controlling-load) with reviews like one review.

### See what is running

The Activity page starts with everything that waits or runs: reviews, index runs, answers to
comments and lessons from merges. Each has a line with its current steps, for example
"Review + Security", and the model requests, tokens, files read, searches and time so
far. "Found nothing" counts the reads and searches that came back empty. It refreshes every
three seconds. When a review ends, the graph and the table below reload too.

- Several steps can be active, as the security pass runs alongside the review.
- A review that waits for `max_concurrent_reviews` or `model_slots` is listed as waiting.
- A restart clears the list. Reviews from the command line are not on it.
- `GET /api/activity/running` returns the same list. Why a step failed is only in there for
  admins.

When a review ends, its steps are stored with it. Open a pull request on the Activity page to
see how long each step took, with the model, thinking level, requests and tokens. If the model
server reports them, it says how many of the tokens were cached and how many went into thinking.
The last part of the review also says how many findings the second look added to all parts, and
how many of those passed the filters and the self-check. For admins,
it also says what failed, what had to be repeated, for example because a reply was cut off, and
which reads and searches found nothing.

- Reviews that stopped for a newer commit, or failed before posting, are in the timeline too.
  A pull request without any finished review is not listed.
- Only a server with `--publish` stores the steps. Reviews from before the upgrade have none.

## Send webhooks

With `--publish` and the shared database, Mithrandiff tells other services when a review
completes, fails or finds a blocker or warning, and when an admin's index finishes. Add the
addresses under **Settings › Webhooks**. Slack, Discord's `/slack` addresses and Microsoft
Teams get a message, and others get JSON. Python's webhooks keep working.

- Mithrandiff only connects to public addresses. List internal hosts, such as a chat server, in
  `MITHRANDIFF_WEBHOOK_ALLOWED_HOSTS`, separated by commas. IP addresses and `localhost` cannot be
  listed. Unlike Python, this also applies to `100.64.0.0/10`, which some VPNs use.
- Proxy settings are ignored, because a proxy would look the host up again.
- Reviews started with a comment count too, which they do not in Python.
- The JSON is the same as in Python without `outcome.diagnostics`, which holds model names,
  file paths and errors.
- If the connection fails or the server answers with a 5xx error, Mithrandiff tries once more. If
  there is no answer within 10 seconds, it does not, as the message may have arrived.
- A failure is logged on stderr. A restart loses messages that are under way.
- **Send test** also works without `--publish`.

## Try the dashboard

The Rust server can serve the built dashboard, sign people in and show
repositories, reviews, activity, statistics and reviewers. Admins can change
settings, models, rules, branch policies and outgoing webhooks, index repositories and
edit relationships. Build the pages first, then put them into the binary with the `ui`
feature. Set `ADMIN_PASSWORD` for the first start on a new database.

```bash
(cd ui && npm ci && npm run build)
cargo build --release --locked -p mithrandiff-cli --features ui
target/release/mithrandiff serve --config /path/to/mithrandiff.yaml
```

- The binary holds the pages as they were when it was compiled. After a change in
  `ui`, run both commands again.
- `MITHRANDIFF_UI_DIST` serves the pages from a directory instead, with or without the feature.

- Signing in, sessions, themes, password changes, user management and MCP keys work
  and share Python's rows. Someone signed in to one server is signed in to the other
  if both use the same host name.
- At startup, Mithrandiff protects the weak password hashes of early Python versions.
  **Python and older Mithrandiff versions refuse those users' passwords** until they
  sign in here once.
- The overview, the activity page, the list of repositories and each repository's
  details read the database.
- Settings, models, rules and branch policies can be changed by admins. Anyone signed
  in can suggest a rule, which waits for an admin. Give both servers the same `filter`, `review` and `llm` settings in
  their YAML, or each shows its own defaults.
- Saving settings or a branch policy fails if Rust could not use the value in a
  review, for example an invalid branch pattern. Python accepts some of these.
- The API style can be saved for Python, but Rust always uses Chat Completions.
- The list of models comes from `{llm.base_url}/models`. If that fails, Mithrandiff offers
  the models it knows.
- The packages page finds repositories by package and version. Unlike in Python, `_`
  and `%` stand for themselves.
- Relationships and the blast radius are found like in Python. **Links that admins
  confirm, dismiss or add are not shared with Python** after the initial SQLite import.
  For PostgreSQL, enter them again in Rust. No page brings back a dismissed link, but
  `DELETE /api/relationships/overrides?source_repo=…&target_repo=…` does.
- With hundreds of large repositories, the relationships page can take many seconds.
- The overview does not show indexing in progress on the Python server.
- The reviewers page and each contributor's details work for admins. Refreshing them
  from GitHub needs `--publish`.
- With `--publish`, webhooks that Rust skips are listed under skipped webhooks with
  the same reasons as in Python.
- Everything else under `/api/` answers 501. The pages do not
  always show that as an error. **They can look empty.**
- Built without the feature and started without `MITHRANDIFF_UI_DIST`, the server only takes
  webhooks. Unlike Python, it does not look for the pages elsewhere.
- Signing in and everything people change in the dashboard write to the database
  even without `--publish`.
- Behind HTTPS, have the proxy set `X-Forwarded-Proto` so the cookie is `Secure`.
- After 10 wrong passwords within 15 minutes, an address has to wait for the rest of that
  time. This covers signing in, changing a password and creating an MCP key. **Have the proxy set `X-Forwarded-For`**, or all its clients share one limit.
  Mithrandiff takes the last address in it, and only from a proxy with a private address.
  A restart forgets the count.

## Connect coding agents over MCP

`--mcp read-only` or `MITHRANDIFF_MCP=read-only` serves the same tools as Python at `/mcp`,
`list_vulnerabilities`, `list_findings` and those for an [analysis](#analyze-existing-code).
It uses the same database as the dashboard and works without the dashboard pages.

- Send `Authorization: Bearer <key>` with a key from either dashboard's **MCP API
  keys** page. The [main README](https://github.com/alucryd/mithrandiff/blob/98a1749d52a60b251a64c92b5cc783a117293a30/README.md#mcp-for-coding-agents) shows how to set
  up a client.
- `read-write` adds the tools that change learnings, settings, models and the findings of an analysis. They need an
  admin's read-write key, and write to the database even without `--publish`.
- Behind HTTPS, have the proxy keep `Host` and set `X-Forwarded-Proto`. Only clients
  that send an `Origin` header need this.
- A learning is a [rule](#guide-reviews) of one repository. Rules for all repositories
  are only in the dashboard. Rejecting a learning and disabling it are the same.
- `list_vulnerabilities` lists what [the scans](#scan-indexed-packages-for-vulnerabilities)
  found, for all repositories or one, and by severity.
- `list_findings` lists what the latest reviews of a repository found, posted or not: the
  confidence, the pass that found it, the grade of the self-check, and what became of it. Use it
  to see whether a setting such as `filter.confidence_threshold` stops the right findings. A
  finding counts as rejected once somebody [rejects it](#reply-to-findings), and as accepted if the pull
  request is merged without that, so an ignored one counts as accepted too.
- `get_analysis` shows the last [analysis](#analyze-existing-code) of a repository and its
  findings, also while it runs, so that an agent can check them against the code. It needs an
  admin's key and includes the security findings that stay in the dashboard. With `read-write`,
  `close_findings` marks findings as fixed or dismissed, with a reason, and `open_issues` opens
  issues for them, with the limits of the dashboard.
- `list_review_logs` shows no hops for reviews made by Rust, because it does not
  record them. `steps` has the time, tokens and model of each part of a review.

### Over standard input and output

`mithrandiff mcp` serves the same tools to one local agent, by calling a dashboard at `--url`
or `MITHRANDIFF_URL` (`http://127.0.0.1:8000` by default). The dashboard can be Rust or
Python, and `/mcp` can stay off. Options and variables are the same as
[in Python](https://github.com/alucryd/mithrandiff/blob/98a1749d52a60b251a64c92b5cc783a117293a30/README.md#local-stdio).

```toml
[mcp_servers.mithrandiff]
command = "/path/to/mithrandiff/target/release/mithrandiff"
args = ["mcp", "--url", "http://127.0.0.1:8000"]
env_vars = ["MITHRANDIFF_SESSION"]
```

- Set `MITHRANDIFF_SESSION` to the value of the dashboard's `mithrandiff_session` cookie, or set
  `MITHRANDIFF_USERNAME` and `MITHRANDIFF_PASSWORD` to sign in at the start and out at the end. MCP
  API keys only work with `/mcp`.
- `--allow-writes` adds the tools that change learnings, settings and models.
- It answers one request at a time.

## Set up the database

Both drivers ship in the same binary. The server creates or updates the tables on
startup. Back up existing data first.

- **SQLite** is the default when `DATABASE_URL` is unset or blank. It stores everything
  in `./data/indexes/_app.db` relative to the working directory. To choose another
  directory, set `MITHRANDIFF_INDEX_DIR` (formerly `MIRA_INDEX_DIR`). Use a private,
  writable local directory. SQLite creates WAL and shared-memory files there too.
- **PostgreSQL** is selected by `DATABASE_URL` or `--database-url` starting with
  `postgresql://` or `postgres://`. The user must own the tables and be able to
  create more. A bad URL or failed connection stops startup. Changing backends
  switches data stores without copying data between them.
- **First admin**. Set `ADMIN_PASSWORD` for a new PostgreSQL database or when starting
  the dashboard or MCP for the first time on SQLite. The server creates `admin`
  only if there is no administrator. Remove the variable afterwards. A webhook-only
  SQLite server can start without it.
- **Moving from Python SQLite**. Stop Python and back up the directory, including
  any WAL files. On first startup Mithrandiff upgrades `_app.db` in place, preserving
  accounts, and imports `_relationships.db` and the repository databases under the
  index directory, including nested platform directories. With neither directory
  variable set, Python kept the repository and relationship files in `/data/indexes`.
  Those source files stay unchanged. Subsequent writes go to `_app.db` only. Review IDs
  may change to avoid collisions between repositories. Keep the backup for rollback.
- `review` and `bench` use the configured PostgreSQL database or the local SQLite
  file if it exists. They still work standalone without a local database.
- Python's global rules, repository rules (also called review context) and learnings
  become one list of rules. Python's tables stay, but nothing reads them anymore.
- If an update fails, nothing changes and the server does not start. It also refuses a
  database that a newer version has updated.
- `mithrandiff review` never changes the tables. Start the server on the database first.

With `--publish`, each finished review adds its outcome, findings and file progress in one
transaction. `review-rest` continues from it, also after a review by Python.

- With `--publish`, both servers must use the same GitHub App. Opening the dashboard takes
  repositories off the list that the App cannot see. For a trial with another App, use
  [a copy](../packaging/arch/TRIAL.md).
- Without `--publish`, reviews write nothing to the database. Only the tables are updated,
  and what people change in the dashboard is saved.
- A failed write does not undo the review. Check `history_saved` in the JSON
  output and stderr.
- A push or shutdown that interrupts delivery itself leaves no record, even if
  GitHub accepted some findings. Comment IDs are stored as 0.
- `last_reviewed_sha` moves only after a complete, delivered review. Python then
  re-reads more code after a partial review, but never skips unreviewed changes.

### Security pass

As in Python, Mithrandiff reads each diff a second time, looking only for
vulnerabilities. Tests, docs, styles and lockfiles are left out unless nothing
else changed. Findings join the review and go through the same filters.

- Set `llm.security_model`, or choose a model in the dashboard, to use another
  model. If it fails, Mithrandiff tries once more with the review model.
- If the pass fails, the review and its check are marked incomplete and the
  merge score is at most 3. `model_errors` has the reason. Use the `review`
  command to retry, because `review-rest` only covers failed review chunks.
- The pass adds at least one model request to every review. These count towards
  `max_concurrent_chunks` or the [requests at once](#controlling-load), so with a limit of one
  they run after the review. More follow
  if the model [looks around](#let-the-model-look-around).
- Set `review.security_pass: false` in the YAML, or turn it off in the
  dashboard, to skip it.

### Quality pass

Set `review.quality_pass: true` in the YAML, or turn it on in the dashboard, to have
Mithrandiff read each diff once more, looking only for code that is not needed or could be
smaller: a helper that already exists, options nobody sets, dead code, near-copies. It is
off by default, and Python has nothing like it.

- It posts at most three findings per review, labelled "Could be simpler". They are always
  suggestions and do not change the merge score. With `filter.min_severity: warning`, none
  are posted.
- It uses the review model, which can [look around](#let-the-model-look-around) to check
  who calls the code. Without that, it finds little.
- It sees your rules, the team conventions and earlier findings, so it should not argue
  with a decision you wrote down.
- The [self-check](#check-findings-before-posting) grades these findings too. It keeps
  plausible ones with a confidence of at least 0.75.
- Tests, docs, styles and lockfiles are left out, and a pull request with nothing else gets
  no such request. Otherwise it adds at least one. If it fails, `model_errors` says so and the review still counts as complete.

### Secrets scan

As in Python, Mithrandiff searches added lines for well-known key formats and for
passwords and tokens in quotes. No model is involved.

- Findings are blockers and never quote the credential. Each kind is reported
  once per file, up to five kinds.
- Only reviewed files are scanned. Excluded and skipped files are not.
- Unlike Python, the self-check cannot drop these findings. Known credentials
  are hidden from its prompt, so it could not confirm them.
- Set `review.secrets_scan: false` in the YAML to skip it.

### Dependency review

As in Python, a pull request that changes a dependency file such as `Cargo.toml`
or `package.json` gets one more model request. It flags added packages that
duplicate one the repository already uses.

- With a database, the request lists the packages Python's indexer found.
  Otherwise the model only sees the changed files.
- A failure is listed in `model_errors` and does not make the review incomplete.
- Set `review.dependency_overlap: false` in the YAML, or turn it off in the
  dashboard, to skip it.
- Unlike Python, it uses the review model rather than the indexing model.

### Vulnerability lookup

As in Python, Mithrandiff looks up the packages a pull request adds or updates on
[OSV.dev](https://osv.dev) and comments on those with known vulnerabilities. No
model is involved. The names and versions of these packages leave your network,
including those of private packages.

- It reads `Cargo.toml`, `package.json`, `pyproject.toml`, `requirements*.txt`,
  `composer.json` and `go.mod`. Unlike Python, it does not read lockfiles.
- Cargo and npm packages are only looked up if the file names an exact version,
  such as `=1.2.3` for Cargo. For Python and Composer ranges, Mithrandiff looks up the
  version in the requirement and reports at most a warning.
- An exact version with a critical or high advisory is a blocker. Anything else
  is a warning.
- A failed lookup is logged on stderr and does not make the review incomplete.
- Set `review.osv_scan: false` in the YAML to skip it.

### Moved code

If a pull request moves code, the diff shows it as removed and added lines. Mithrandiff finds
blocks of at least five such lines that did not change, except for their indentation, and
lists them in the prompt with their old and new place. The model is told not to review them as
new code, and to look at the lines around them and at what the move can break. The diff itself
stays complete. This also works if the file they came from is excluded from the review.

### Check findings before posting

As in Python, a second model call grades each finding against the diff around
it. It runs after the chunk reviews, only when there are findings. The team's
rules are included, so findings that enforce them are not graded as style.

- Unlike in Python, each finding gets a request of its own, in which the model can
  [read and search the repository](#let-the-model-look-around) before it decides. So it can see
  that code elsewhere rules a problem out. They run side by side, within the
  [requests at once](#controlling-load). This takes at least one request for each finding. With
  `review.agentic_tools: false`, one request grades them all against the diff alone.
- Proven findings are kept and unsupported ones are dropped. Plausible ones are
  kept if they are warnings or blockers with a confidence of at least 0.75.
- A warning about a rare problem becomes a suggestion, so it needs proof and does not count
  towards the three warnings that limit the merge score to 3. Rare means that it takes two or
  more unusual events at nearly the same time, such as a database that fails within
  milliseconds of a save. Not rare is what one failure, normal load or an attacker can cause.
  Blockers and security findings keep their severity. With `filter.min_severity: warning`, rare problems are not posted.
- Dropped findings are not posted or counted in the merge score.
  `review.show_unverified_findings` lists the plausible ones in the walkthrough.
- Under each posted finding, the dashboard shows its confidence and the grade and reason of
  the self-check, for reviews since this is recorded.
- The dashboard lists every finding that was not posted under its review, with what stopped it:
  the self-check and its reason, a low confidence or severity, a duplicate, the maximum of
  comments, a place outside the diff, or an open thread that already says it.
- Unlike in Python, it also sees the names and results of the commit's GitHub checks, as they
  are once the findings are drafted. If CI builds the code and passes, a finding that says it
  does not compile, or fails a test, is graded as unsupported. A check with a general name, such
  as `check` or `CI`, is taken to build the code and run its tests, so give one that does less a
  name that says so, such as `lint`. Checks that failed or still run do not count against a
  finding, and results only reported as commit statuses are not read.
- If there are findings and CI still runs, it waits up to `review.ci_wait_minutes`, 15 by
  default and at most 60. Set 0 to take the results as they are. The review keeps its place
  among the [reviews at once](#controlling-load) meanwhile. A check that waits for a person
  is not waited for, nor is anything on the command line.
- Unlike in Python, reviews do not mention missing tests, as the self-check dropped those
  findings anyway. Add a rule if you want them.
- If the call for a finding fails or returns no grade, Mithrandiff keeps the finding and adds
  a `self_critique` entry to `model_errors`.
- Set `review.self_critique: false` in the YAML, or turn it off in the dashboard,
  to skip it.
- Unlike Python, it uses the review model rather than the indexing model, and
  also grades findings that are already open on GitHub.

### Thinking mode

As in Python, reviews, walkthroughs and questions ask the model to think with
`reasoning_effort: medium`. Set `llm.review_reasoning_effort` to `low`, `high`,
`xhigh`, `max` or `off`, or choose a mode in the dashboard. Fix verification,
thread replies and rule learning never ask for thinking.

Four steps can have their own mode, also in the dashboard:

| Setting under `llm` | Step | Default |
| --- | --- | --- |
| `security_reasoning_effort` | Security pass | Same as reviews |
| `critique_reasoning_effort` | [Self-check](#check-findings-before-posting) | `off` |
| `walkthrough_reasoning_effort` | Walkthrough and merge score | Same as reviews |
| `indexing_reasoning_effort` | Summaries for the code index | `off` |

- `llm.temperature` is not sent while thinking, because some models refuse it.
- If the endpoint answers 400 and mentions reasoning, Mithrandiff logs it and continues
  without thinking for that model and mode until it restarts.
- Thinking uses up `llm.max_tokens`. A reply cut off by
  a budget below 16,384 tokens is retried once at 16,384. From 16,384 up, or if
  thinking took nearly all of the budget, it is retried once with `low`. Thinking is
  never turned off for the retry. If that is cut off too, the step fails, because a
  model that repeats itself until the limit would most likely do so again. If reviews
  often fail with "cut off by the output limit", raise `llm.max_tokens`, or try
  another model or thinking mode. If an endpoint does not stream, thinking must
  also fit in [the timeout](#slow-local-models).

### Hosted and fallback models

Mithrandiff uses Python's [provider table](../mithrandiff-server/src/providers.json), matched by
`llm.base_url`, for the model name, headers, output budget field, thinking mode
and Anthropic prompt caching through OpenRouter. The code under review goes to
whatever endpoint you set. Unlike Python, the server has no default endpoint, and its
key only comes from the variable named in `llm.api_key_env`.

- As in Python, everything up to the first `/` in a model name is dropped, except
  on OpenRouter. For a local model whose ID has a slash, add a prefix:
  `local/Qwen/Qwen3-32B` is sent as `Qwen/Qwen3-32B`.
- `llm.fallback_model` is asked on the same endpoint when a model stays
  unavailable or its reply is unusable. A refused request, such as a wrong key,
  does not use it. Each switch is logged on stderr.
- If the endpoint refuses `llm.max_tokens`, Mithrandiff uses the limit it names, or 4,096
  tokens, for that model until it restarts.
- Set `llm.prompt_caching: false` to turn caching off.
- The Responses API, Bedrock, Codex CLI and a provider table of your own are not
  supported yet.

### Slow local models

`llm.request_timeout` is in seconds, 120 by default. It is the longest time without
anything new from the model. Mithrandiff streams, so an answer that keeps coming may take
as long as it needs, up to a day. The longest silence is usually before the first token,
while the server reads the prompt or finishes other requests. If that takes longer than two
minutes, allow for it:

```yaml
llm:
  request_timeout: 900
```

An endpoint that does not stream sends its whole answer at once, so all of it must fit in
that time, including thinking. Divide `llm.max_tokens` by the tokens per second your model
writes: at 25 tokens per second, the default 16,384 tokens take about 11 minutes. If an
endpoint refuses to stream, Mithrandiff asks that model without it until it restarts.

If the time runs out, the diagnostics say `model timeout`. Unlike Python, Mithrandiff does not
send the same request again, as it would most likely take as long. It asks
`llm.fallback_model` if there is one. Failed connections and server errors are still
retried, up to `llm.max_retries` attempts.

`model HTTP 504` means that a proxy in front of the model server gave up first, and is not
retried either. Give the proxy more time than `llm.request_timeout`. In nginx that is
`proxy_read_timeout`, which also counts the time without anything new. Add
`proxy_buffering off`, so that nginx passes each part on at once.

### Controlling load

A local model server such as gufo or llama.cpp handles a fixed number of requests at once and
queues the rest. Set **Requests at once** in the dashboard, or `review.model_slots` in the YAML,
to that number, up to 20:

- A review, an analysis or an index run on its own can use every slot. A free slot goes to
  whatever has the fewest, so several of them share the slots evenly. Running requests are
  never interrupted.
- As many reviews run as there are slots. Others wait, and show a queued check. One index
  run goes on next to them, so that a long one does not hold up reviews.
- Answers to comments get the next free slot.
- `llm.request_timeout` starts when a request gets its slot. Times in the dashboard include
  the wait. Requests at the same time can make each one slower, so allow for that.
- It replaces `max_concurrent_reviews`, `max_concurrent_chunks` and
  `index.llm_concurrency`. With 0, the default, those apply as described below. The dashboard
  only shows the first two if somebody set them there before and this is 0.
- Mithrandiff does not see requests from other programs, or from its own command line. If they
  use the same server, leave them some slots. All models share one number, even on
  different servers.

The example permits **one review and one chunk at a time**. With both limits
positive, the model can receive up to their product in simultaneous requests.
An omitted or zero `max_concurrent_reviews` means unlimited reviews. The
default chunk cap is five. `max_retries` counts total attempts per request.
A model must support JSON object responses and return a `comments` array. Failed
chunks yield an incomplete review.

Files that fit half of `llm.max_context_tokens` together share a request, or chunk. The rest is
for related code, up to a quarter, and what the model looks up. The security and quality passes
get no related code, so there a diff may take three quarters. With `review.code_context: false`, or a context
of less than 16,000 tokens, a diff may take more. Unlike in Python, which left out the end, a file that is larger on its own gets several requests. Each says
which part it is, and lines keep their numbers. If one of them fails, the file counts as not
reviewed and `review-rest` retries it.

Open and reopen events request a review. A changed head cancels the previous
worker even with `review_on_synchronize: false`. Closing the HTTP request frees
the client slot after worker cleanup. A model server may continue generating
if it ignores disconnects. Merges remove queued reviews. Workers fetch current
state on admission and recheck the SHA before reporting findings. Queued work
and duplicate delivery IDs live in memory. Shutdown cancels active workers and
discards the queue.

## Review one pull request from the terminal

`mithrandiff review --pr` runs the same review as the server, once, without a webhook.

```sh
export MITHRANDIFF_GIT_TOKEN=... OPENROUTER_API_KEY=...
target/release/mithrandiff review --pr https://github.com/owner/repo/pull/1 --dry-run
```

**Without `--dry-run`, it posts the review to GitHub**, as in Python: the check, the
comments and the walkthrough. It also resolves threads that are fixed. `owner/repo#1`
works as an address too. For [Forgejo](#use-forgejo), set the API URL and use the PR’s `/pulls/1` address.

- The token comes from `--token`, `MITHRANDIFF_GIT_TOKEN`, `--github-token` or `GITHUB_TOKEN`.
  GitHub only lets Apps create checks, so a personal token logs that the check is
  unavailable. The rest of the review is not affected.
- Settings come from `--config`, or else the closest `.mithrandiff.yaml` in this directory or
  above. Without a model endpoint, OpenRouter is used, as in Python.
  `--model`, `--max-comments`, `--confidence` and `--no-walkthrough` win over the file.
- With a server database, the review uses the server's rules, index and dashboard settings.
  The file and the options win over the dashboard, except that the dashboard's models win
  over the file's. The review is added to the history unless it is a dry run.
- `--output json` prints the findings for programs. Problems go to stderr. The exit code
  is 1 for a blocker, a failed review, or findings that could not be posted. A review in
  which some model requests failed says so and exits with 0, as in Python.

A repository can contain a `.mithrandiff.yaml`, so that file is not trusted. As in Python, the
provider, command permissions, custom instructions, minimum score and review limit in it
are ignored. Unlike Python, a file that sets `llm.base_url` or `llm.api_key_env` is
refused, because it could send your API key and code elsewhere. For your own file, use
`--config FILE --trust-execution-settings`.

Other differences from Python: `--model` also wins over `review_model` and the dashboard,
a pull request that is not open can only be reviewed with `--dry-run`, a dry run is not
added to the history, and `--verbose` does not exist.

### Review a branch before pushing it

```sh
target/release/mithrandiff review --base main
```

This reviews what is committed on the current branch since it left `main`. Changes that
are not committed are left out. The team conventions come from the same commit. Nothing is
posted, and no Git token is needed. The settings, options and output are the same as above.

As in Python, the server's database, rules and index are not used, even if `DATABASE_URL`
is set, and packages are not looked up on OSV.dev. The model can
[look at other files](#let-the-model-look-around) of the same commit. Python can also check
calls between Python files (`review.python_call_verification`), which is not ported yet.

### Review any diff

```sh
git diff | target/release/mithrandiff review --stdin
```

This sends the diff to the model and posts nothing. Mithrandiff does not know which repository the
diff belongs to, so there are no team conventions, repository rules or index. With
a server database, the dashboard's settings and models apply, as in Python. If the database
cannot be read, the command fails instead of using other settings. Add `--recording` to
[replay a review](#replay-a-single-review) without a model.

## Compare models on past reviews

`mithrandiff bench` shows whether another model, thinking level or prompt would have done better on
pull requests you already merged. It posts nothing.

```sh
export MITHRANDIFF_GIT_TOKEN=...
target/release/mithrandiff bench collect owner/repo > cases.json
target/release/mithrandiff bench run cases.json --config a.yaml
target/release/mithrandiff bench run cases.json --config a.yaml --model another
```

`collect` looks at the last 50 merged pull requests, or `--limit`, and finds the findings that
Mithrandiff or the Python version posted. Each reviewed commit becomes a case with its diff.
**The file contains your code.** Each finding has a label, which you can correct by hand:

| Label | Meaning |
|---|---|
| `accepted` | The code under it changed before the merge |
| `rejected` | Somebody replied with `reject`, `dismiss`, `resolve` or `ignore`. With a server database, also those dismissed in a discussion |
| `ignored` | Merged without either. It says little |

`run` reviews the cases one after the other, with the settings of `--config`. It is your own
file, so it may contain the model's address. The model can read files at the reviewed commit.
For each case and in total, it prints how many findings of each label came back, how many are
new, the time and the tokens. It also lists the accepted ones it missed, with the reason if it
drafted them and dropped them, and the rejected ones it repeated. `--output json` has
everything.

- A good change finds more of the accepted ones and fewer of the rejected ones.
- A finding counts as found again if a new one is within three lines of it. That can be
  another problem in the same place.
- Models do not give the same answer twice. Do not read much into a difference of one or two.
- The index, the rules and the vulnerability lookup are not used, so the live server knows
  more. With a server database, `run` uses the settings of its dashboard.
- Cases whose review fails are listed but not counted.

## Replay a single review

Run this from the repository root with stable Rust and Cargo. The example uses
a [synthetic cart diff](../compat/example.diff) and a [recorded model response](../compat/example.json).

```sh
cargo run --locked -p mithrandiff-cli -- \
  review --stdin --output json --recording compat/example.json \
  < compat/example.diff
```

The JSON should contain a warning on line 9 of `src/cart.rs`. Rust constructs
the prompts and processes the recorded finding. No inference takes place.
Use matching synthetic inputs only. A recording alone cannot detect defects in
another diff.

- `replies` contains one raw response string per chunk in request order.
  Use JSON `null` to simulate a failed chunk. Missing or extra replies are errors.
  Optional `summary` and `token_usage` supply recorded summary text and counters.
  The parity suite also supplies `expected_requests` to check every prompt.
- `--config` reads an explicit YAML file. Only first-pass file limits,
  filtering, chunk limits, context size and prompt options are used. CLI
  `--confidence` and `--max-comments` override the filter settings.
  The secrets scan runs. Walkthroughs, the security pass, the dependency review,
  the self-check and dashboard settings are disabled.
- A blocker returns exit code 1 with a JSON result. An input error returns
  a nonzero code and a diagnostic on stderr. Inspect the summary for partial
  failures even on exit code 0, as in Python.

The [review engine](../mithrandiff-core/src/review/mod.rs) is independent of the CLI.
`Plan::prepare` takes the diff, policy and the adapter's token counter. The
offline driver estimates one token per four characters. `Plan::execute` accepts
an async callback and bounds concurrent requests by `review.max_concurrent_chunks`.
The caller can cancel the review by dropping the future. Transports must keep
work inside the future or provide explicit cleanup for external resources.

The engine embeds the Jinja templates next to it. The static vocabulary in `data.json`
holds the language tables, guidance and filtering rules.

## Try a burst of pull requests

Run from the repository root with stable Rust and Cargo. The first build may
download dependencies. Replay itself uses no credentials, model, database or network.

```sh
cargo run --locked -p mithrandiff-replay -- \
  --config compat/deployment.yaml < compat/burst.json
```

[The scenario](../compat/burst.json) starts GitHub PR 7 with one review slot.
GitLab MR 7 waits. A new GitHub push cancels run 1 and queues its replacement.
The GitLab merge drops only the waiting MR. Run 2 starts when run 1 reports
that cleanup finished. Check `steps` for one action list per input event.

The four independent `verdicts` show how a minimum of 4 handles an open blocker
(score 2, fail), a suggestion (4, pass), an incomplete security pass (3, fail)
and a skipped review (no score, pass). These are confidence decisions only.
Coverage, delivery and provider status still need separate handling.

## Experiment with policy

`mithrandiff-replay` reads a JSON object on stdin. Both arrays are optional. Use
`{}` to inspect the effective settings. File arguments apply in this order.

1. `--config` loads deployment YAML.
2. `--overrides` overlays a dashboard settings object in JSON or YAML.
3. `--repo-config` applies permitted repository YAML settings.

| Key under `review` | Default | Repository override | Used in replay |
| --- | --- | --- | --- |
| `max_concurrent_reviews` | 0, unlimited | No | Initial scheduler capacity |
| `min_merge_confidence` | 0, disabled | No | Required score from 1 to 5 |
| `max_concurrent_chunks` | 5 | Yes, 1 to 20 | Reported only |
| `review_on_synchronize` | true | Yes | Reported only |

Other keys are ignored, including `model_slots`. This tool cannot validate a full Mithrandiff deployment.
Use synthetic inputs. Repository settings are untrusted.

- [Scheduler](../mithrandiff-core/src/scheduler.rs) events use the platform, full repository
  path and positive PR number as identity. Send `request` only for an eligible review.
  A worker reports `head` after fetching the current SHA. A `push` invalidates an
  older run independently of whether a new `request` follows. A `closed` event
  removes a waiter and stops a running review. Send `finished` once the worker and its children have stopped.
  A `resize` changes the limit without preempting existing work.
- [Findings](../mithrandiff-core/src/confidence.rs) take an optional initial score,
  retained comment severities, open thread severities and coverage flags.
  Exclude resolved and outdated threads before replay.

## Names from before

Mithrandiff was called Mira. These old names still work:

| Now | Before |
| --- | --- |
| `MITHRANDIFF_*` environment variables | `MIRA_*`, used if the new one is not set |
| `.mithrandiff.yaml` | `.mira.yaml`, used if the same directory has no new one |
| `mithrandiff-paused` label | `mira-paused`. `resume` removes both. |
| MCP keys starting with `mithrandiff_mcp_` | `mira_mcp_` |
| `mithrandiff_session` cookie | `mira_session` |
| Hidden `<!-- mithrandiff… -->` markers in comments and descriptions | `<!-- mira… -->` |

These do not:

- The command is `mithrandiff` instead of `mira`. Change scripts and MCP clients that start it.
- Without `MITHRANDIFF_BOT_NAME`, comments have to mention `@mithrandiff` instead of
  `@miracodeai`. The name of your GitHub App always works. To keep the old name, set
  `MITHRANDIFF_BOT_NAME=miracodeai`.

## Verify the workspace

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
uv sync --frozen --project compat
compat/.venv/bin/pytest -q compat
```

The tests in [compat](../compat) run the built binary with synthetic GitHub data, model
answers and credentials, on temporary loopback ports. No external accounts or running models
are needed. Many compare the answers with the last Python version, which `uv` installs from a
[pinned commit](../compat/pyproject.toml). When Mithrandiff should differ from it on purpose, replace
the comparison with the expected result.

The [SQLite tests](../compat/test_sqlite.py) use temporary directories. The
[PostgreSQL tests](../compat/test_store.py) start a temporary cluster and are skipped
locally if the PostgreSQL server binaries are missing.
