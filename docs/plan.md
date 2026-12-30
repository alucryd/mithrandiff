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

6. **Done.** **[Merge rules and learnings](guide.md#guide-reviews).** Global rules,
   repository rules and learnings were three tables and two pages for text added to the
   prompt. Now each rule applies to one or all repositories, was written by a person or
   suggested by Mithrandiff, and is suggested, active or off. Written rules come first and
   have no limit, where Python stopped at 20 global ones. Suggestions that only said to
   continue flagging a category are gone, except those somebody approved. Conventions stay
   separate, since they are read from the repository's own files.

## Seeing what it does

12. **Done.** **[What is running](guide.md#see-what-is-running).** The Activity page starts with the reviews,
    index runs, answers and lessons from merges that wait or run, with the current step,
    model requests and duration. Kept in memory only.
13. **Done.** **[How each review went](guide.md#see-what-is-running).** The timeline of a pull
    request shows the steps of each review: how long they took, the model and thinking level,
    requests and tokens, and what failed or had to be repeated. Reviews that were replaced or
    failed are in there too.

## Better reviews

7. **Done.** **[Keep dropped findings and why](guide.md#check-findings-before-posting).** The
   last 12 reviews by Python drafted 44 findings and kept 6. Nothing said whether the other
   38 were wrong. Each one is now stored with what dropped it, and the timeline of the
   pull request lists them.
8. **Done.** **[Recognise moved code](guide.md#moved-code).** In that first review, 1,360 of
   the 1,390 added lines in the new module were also among the removed lines. The prompt now
   says which lines only moved, so that the model spends its time on what changed.
9. **Done.** **[A test set from past pull requests](guide.md#compare-models-on-past-reviews).**
   `mithrandiff bench` collects past findings with what people did about them, reviews the same
   commits again and counts which findings come back. Use it before tuning models, thinking
   levels or prompts.
10. **Done.** **[Second look](guide.md#let-the-model-look-around).** Unlike Python, the
    request keeps the tools for reading and searching, so that a model server can reuse
    what it already processed of the conversation.
11. **Done.** **[Large files in several requests](guide.md#controlling-load).** A single file
    larger than `max_context_tokens` lost its last hunks, yet counted as reviewed. It is now
    split over several requests, also inside a hunk, as a new file is a single one.

14. **Done.** **[Quality pass](guide.md#quality-pass).** The skill used before Mithrandiff
    also looked for code that is not needed. This is a pass of its own, as it needs other
    questions than a search for bugs, and it cannot hold up a merge.
15. **Done.** **[Later reviews know what is new](guide.md#publish-github-reviews-and-checks).**
    Python sent only the new changes after a push, and so missed what they broke in the rest.
    The whole diff stays in the prompt, with a note on the new lines.
16. **Done.** **[Model slots](guide.md#controlling-load).** Limits for reviews, chunks and
    indexing knew nothing of each other, and time in the model server's queue counted as a
    timeout. One number for the server replaces them, divided evenly between what runs.
17. **Done.** **[CI results for the self-check](guide.md#check-findings-before-posting).** A review
    said that code which CI had built does not compile. Asking the reviewer for proof would also
    hide real errors. Running code in a sandbox, as Greptile's TREX does, would catch more, but
    needs isolation and a build environment for each repository. Look at the wrong findings that
    remain before building that.
18. **Done.** **[Replies count](guide.md#reply-to-findings).** A rejection resolved the thread
    but left the failed check, and replies without a mention were never read. Who may not
    reject a finding cannot close it by explaining either.

19. **Done.** **[Wait for CI](guide.md#check-findings-before-posting).** A quick review drafted
    its findings before CI was done, so the self-check had no results to use. It now waits for
    them, for a limited time and only if there are findings.
20. **Done.** **[Analyze a whole repository](guide.md#analyze-existing-code).** Reviews only read
    what a pull request changes, so older problems stayed unseen. A person starts it, sees the
    size first and picks the findings that become issues, as one noisy run could flood a
    repository. Security findings of public repositories stay in the dashboard.
21. **Done.** **[Rare problems](guide.md#check-findings-before-posting).** On this repository's own
    first pull request, each fix brought warnings about ever less likely failures, and three of
    them limit the score. The self-check now makes those suggestions. Lowering the score only for
    blockers after the first review was left out, as it could hide what a fix breaks.

## Looking around in the code

The model can read files and search them. Every turn sends the whole conversation again, so
what it needs to ask twice is slow. Replay past reviews with
[`mithrandiff bench`](guide.md#compare-models-on-past-reviews) after each step, to see fewer turns and no lost findings.

22. **Done.** **[Count what it asks for](guide.md#see-what-is-running).** Each step has its
    searches and reads, and how many came back empty. The instructions also say that one turn
    can hold several calls, which already worked.
23. **Done.** **[Search every file](guide.md#let-the-model-look-around).** A search opened the 40
    files that ranked best, so "nobody calls this" could be wrong, and it showed lines without
    the function around them, so a read followed.
24. **Done.** **[Read a function or type by its name](guide.md#let-the-model-look-around)**,
    instead of guessing its lines.
25. **Call links from the code.** The indexing model lists the calls today, and can miss or
    invent some. First measure how often they are wrong on one repository, as that decides
    whether this is worth it. The model keeps writing the summaries.
    - **Done for [Rust](guide.md#keep-the-index-up-to-date)**, except for calls of methods. Of
      the 427 links by path between the files of this repository that rust-analyzer finds, it
      misses 3.
    - **Done for TypeScript, JavaScript and Python.** Of the 740 links between the files of the
      dashboard that the TypeScript compiler finds, it misses 4, all through `export *`.
    - **Done for SQL.** Queries in the code link to the tables they name, and a review looks for
      the tables that a migration changes, as a new one is not in the index yet.
    - Use the `tree-sitter` crate with a grammar for each language, the most used ones first.
      Other languages keep the links from the model. dbt (`ref`, `source`) and MuleSoft
      (`flow-ref`) only need patterns.
    - Tree-sitter only knows the syntax, not which `save()` a call means. Look in the same
      file, then in imported ones, then for a name that exists once. Leave out what stays
      unclear.
26. **Done.** **[Find callers](guide.md#let-the-model-look-around).** Each use with the function
    around it. This reads the links from the reviewed commit, as the index only has the default
    branch.
27. **Done.** **[Read a file as it was before the pull request](guide.md#let-the-model-look-around)**,
    to compare behaviour. This undoes the diff, as the base branch may have moved on.

Not planned: a shell, running code or web access, as a malicious pull request could misuse
them. Git history rarely decides whether a finding is right, and the self-check already has the
results of CI.

## Embeddings: not now

- Grouping chunks: recent reviews fit in one chunk. For larger ones, the index already
  knows which files import and call each other.
- Choosing rules: all of them fit in the prompt.
- Finding similar rejected findings is the best use. Look at it again after 7, which
  collects the examples.

## Other Git platforms

[Forgejo](guide.md#use-forgejo) is available. GitLab and Bitbucket remain planned. The [record of the port](port.md#7--remaining-git-platforms)
says what each one needs.
