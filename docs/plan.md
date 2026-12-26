# Plan

This list comes from the first reviews by the Rust server, after it replaced Python on
2026-12-26, and from the reviews Python did before. Work from the top.

Mithrandiff has to **take over an installation of the Python version**: its database, configuration,
webhook URLs and MCP clients. It may change the database, as nobody has to go back.
[How the port went](port.md) lists every intentional difference.

## Small fixes

1. **Done.** **Files that were not reviewed fail the merge check.** With a minimum confidence of 5,
   that first review passed at 5/5 after reading only a JSON file, because both Rust files
   were over `review.max_file_size`. Files left out by `filter.max_files` were not even
   reported. Python does the same. Without a minimum, the check still passes and gives the
   number of files.
2. **Done.** **Waiting reviews show a queued check.** With `max_concurrent_reviews`, nothing on the
   pull request says that a review is coming. The queued check becomes the review's own. It
   moves to the new commit on a push, and closes on a merge or shutdown.
3. **Done.** **Learnings written by a person come first.** Ten reach the prompt, sorted by the
   number of comments behind them. That is zero for written ones, so approving Mithrandiff's
   suggestions pushes them out.

## Settings

4. **Done.** **Edit every review setting in the dashboard.** The page takes types and
   limits from the API. It shows 37 settings and leaves out the ones Rust ignores:
   `overlap`, `max_chunks_per_review`, `ensemble_runs`, `ensemble_temperature`,
   `jit_java_go` and `python_call_verification`. A test compares the page with
   `options.json`. The database, keys, model endpoint and command permissions stay in the
   file. The page no longer works with the Python server.
5. **Done.** **[Thinking per step](guide.md#thinking-mode).** The security pass, the
   self-check and the walkthrough have their own level. By default, nothing changes. The
   MCP tool `set_models` leaves them as they are.

## One list of rules

6. **Merge rules and learnings.** Global rules, repository rules and learnings are three
   tables and two pages for the same thing: text added to the prompt. The self-check
   already joins them. What differs is where they apply and who wrote them:

   | | All repositories | Title | Suggested by Mithrandiff, needs approval | Limit |
   | --- | --- | --- | --- | --- |
   | Global rules | Yes | Yes | No | 20 |
   | Repository rules | No | Yes | No | None |
   | Learnings | No | No | Yes | 10 |

   Keep one list, where each rule applies to one or all repositories, was written by a
   person or suggested by Mithrandiff, and is suggested, active or off. Suggestions still need
   approval. The prompt gets one section, with written rules first. Consider dropping the
   suggestions that only say a category is well received ("continue flagging issues in
   this category"), as they tell the model nothing new. Conventions stay separate, since
   they are read from the repository's own files.

   This changes the database. Rust now creates and updates its own tables, starting from an
   empty database or from Python's, so add a migration. Copy the old rows and leave the
   old tables. Keep the MCP learning tools working.

## Better reviews

7. **Keep dropped findings and why.** The last 12 reviews by Python drafted 44 findings
   and kept 6. Nothing says whether the other 38 were wrong. Rust does not even store the
   number of drafts. Store each one with what dropped it and show them in the dashboard.
8. **Recognise moved code.** In that first review, 1,360 of the 1,390 added lines in the
   new module were also among the removed lines. Mark moved blocks in the prompt so the
   model spends its time on what changed.
9. **A test set from past pull requests.** Replay accepted and rejected findings to
   compare models, thinking levels and prompts. Do this before tuning any of them.
10. **Done.** **[Second look](guide.md#let-the-model-look-around).** Unlike Python, the
    request keeps the tools for reading and searching, so that a model server can reuse
    what it already processed of the conversation.
11. **Files cut to fit the context.** A single file larger than `max_context_tokens` loses
    its last hunks, yet counts as reviewed. Split it over several requests.

## Embeddings: not now

- Grouping chunks: recent reviews fit in one chunk. For larger ones, the index already
  knows which files import and call each other.
- Choosing rules: all of them fit in the prompt.
- Finding similar rejected findings is the best use. Look at it again after 7, which
  collects the examples.

## Other Git platforms

GitLab, Forgejo and Bitbucket were not ported. The [record of the port](port.md#7--remaining-git-platforms)
says what each one needs.
