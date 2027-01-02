"""The model reads and searches the repository during a review, as in Python."""

import json

import pytest

from conftest import PYTHON, renamed
from test_cli import QUIET, checkout, git, github, review  # noqa: F401
from test_server import DIFF, REPLY, serve, walkthrough  # noqa: F401

KEY = "ghp_" + "a1B2" * 9
CLEAN = '{"comments": []}'


def settings(sim, llm=None, **changes):
    model = {
        "model": "reviewer",
        "base_url": sim.api + "/v1",
        "api_key_env": "TEST_MODEL_KEY",
        "retry_min_wait": 0,
        "max_retries": 1,
    }
    rules = {**QUIET, "agentic_tools": True, "walkthrough": False}
    return {"llm": {**model, **(llm or {})}, "review": {**rules, **changes}}


def use(call, *tools, content=None, **more):
    """Answer with these tool calls, each a name and its arguments."""
    calls = [
        {
            "id": f"call-{n}",
            "type": "function",
            "function": {
                "name": name,
                "arguments": args if isinstance(args, str) else json.dumps(args),
            },
        }
        for n, (name, args) in enumerate(tools)
    ]
    message = {"role": "assistant", "content": content, "tool_calls": calls, **more}
    choice = {"message": message, "finish_reason": "tool_calls"}
    usage = {"prompt_tokens": 10, "completion_tokens": 5}
    call.response.put((200, {"choices": [choice], "usage": usage}))


def refuse(call, text, status=400):
    call.response.put((status, {"error": {"message": text}}))


def read(path, **lines):
    return "read_file", {"path": path, **lines}


def grep(pattern, **more):
    return "grep_repo", {"pattern": pattern, **more}


def answers(call):
    return [m["content"] for m in call.body["messages"] if m["role"] == "tool"]


@pytest.fixture
def shop(checkout):  # noqa: F811
    """A branch whose repository has more to look at."""
    files = {
        "src/total.rs": "fn total() {\n    cart()\n}\n",
        "tests/total_test.rs": "fn check() { total(); }\n",
        "vendor/total.rs": "total\n",
        "docs/total.md": "The total, " + "long " * 80 + "\n",
        "long.txt": "".join(f"row {n}\n" for n in range(1, 2001)),
        "wide.txt": "x" * 13000 + "\nend\n",
        "bin.dat": "total\0",
    }
    files.update({f"many/f{n:02}.py": f"many = {n}\n" for n in range(60)})
    for path, text in files.items():
        (checkout / path).parent.mkdir(exist_ok=True)
        (checkout / path).write_text(text)
    git(checkout, "add", *files)
    git(checkout, "commit", "-m", "Add more")
    (checkout / "src/total.rs").write_text("UNCOMMITTED\n")
    return checkout


LOOKS = [
    [
        read("src/total.rs"),
        read("src/total.rs", start_line=2, end_line=2),
        read("src/total.rs", start_line="2", end_line=99),
        read("src/total.rs", start_line=3, end_line=1),
        read("src/total.rs", start_line=50),
        read("src/total.rs", start_line=-1, end_line=None),
        read("long.txt"),
        read("long.txt", start_line=1000),
        read("wide.txt"),
        read("bin.dat"),
        read("total.rs"),
        read("nowhere"),
        read("STYLE.md"),
        read("../../etc/passwd"),
        read(""),
        ("read_file", "not json"),
        ("delete_file", {"path": "x"}),
    ],
    [
        grep("total"),
        grep(r"fn \w+\("),
        grep("total", path_glob="docs/*"),
        grep("many"),
        grep("nothing here"),
        grep("nothing here", path_glob="src/*"),
        grep("total", path_only=True),
        grep("f0[1-3]", path_only=True, path_glob="many/*.py"),
        grep("f(", path_only=True),
        grep("absent", path_only=True),
        grep("."),
        grep(""),
    ],
]


def matches(message):
    """The matching lines a search found."""
    return message["content"].partition("\n\n")[0].split("\n")[1:]


def test_search_reads_every_file(review, github, shop):  # noqa: F811
    with review(base="main", config=settings(github)) as run:
        use(github.call(), grep("many = 59"), grep("cart\\(\\)"), grep("many ="))
        call = github.call()
        late, around, capped = answers(call)
        assert "many/f59.py:1: many = 59" in late and "not scanned" not in late
        assert "in `total`:\n```\n    1  fn total() {\n    2      cart()\n    3  }\n```" in around
        assert "showing first 30 of 60" in capped and "```" not in capped
        use(call, ("submit_review", CLEAN))
        run.finish()


def test_a_search_says_why_it_found_nothing(review, github, shop):  # noqa: F811
    git(shop, "mv", "wide.txt", "deep.lock")
    git(shop, "commit", "-m", "Lock")
    with review(base="main", config=settings(github)) as run:
        looks = [
            grep("end", path_glob="*.lock"),
            grep("end", path_glob="*.nothing"),
            grep("fn total", path_only=True),
            grep("fn total", path_glob="total.*"),
        ]
        use(github.call(), *looks)
        call = github.call()
        skipped, nowhere, names, anywhere = answers(call)
        assert skipped == (
            "[no content matches for `end`: searches skip `deep.lock`, use `read_file` instead]"
        )
        assert nowhere == "[no content matches for `end`: no file matches `path_glob`]"
        assert "leave it out to search their content" in names
        assert "src/total.rs:1: fn total() {" in anywhere
        use(call, ("submit_review", CLEAN))
        run.finish()


def test_reads_functions_by_name(review, github, shop):  # noqa: F811
    def named(name, **more):
        return "read_symbol", {"name": name, **more}

    with review(base="main", config=settings(github)) as run:
        looks = [named("total"), named("total", path="tests/total_test.rs"), named("a b")]
        use(
            github.call(),
            *looks,
            named("total", path="nowhere"),
            named("absent"),
            named("total", path=3),
        )
        call = github.call()
        whole, elsewhere, invalid, nowhere, absent, number = answers(call)
        assert "lines 1-3, `total`:\n```\n    1  fn total() {\n    2      cart()\n    3  }" in whole
        assert elsewhere == "[no function or type `total` found; try `grep_repo`]"
        assert invalid.startswith("[error") and nowhere.startswith("[file not found")
        assert absent.startswith("[no function or type")
        assert number == "[error: `path` must be a string]"
        use(call, ("submit_review", CLEAN))
        run.finish()


def test_finds_callers(review, github, shop):  # noqa: F811
    def callers(name, **more):
        return "find_callers", {"name": name, **more}

    with review(base="main", config=settings(github)) as run:
        looks = [callers("total"), callers("total", path=""), callers("total", path="nowhere")]
        use(github.call(), *looks, callers("absent"), callers("total", path=3), callers(""))
        call = github.call()
        found, same, nowhere, absent, number, invalid = answers(call)
        assert found.startswith("`total` is defined at src/total.rs:1.") and same == found
        assert "tests/total_test.rs:1: fn check() { total(); }" in found
        assert nowhere.startswith("[file not found") and invalid.startswith("[error")
        assert absent == "[no use of `absent` found.]"
        assert number == "[error: `path` must be a string]"
        use(call, ("submit_review", CLEAN))
        run.finish()


def test_reads_files_as_they_were(review, github, shop):  # noqa: F811
    def before(path):
        return read(path, before=True)

    with review(base="main", config=settings(github)) as run:
        looks = [before("src/cart.rs"), read("src/cart.rs"), before("src/total.rs"), before("x")]
        use(github.call(), *looks)
        call = github.call()
        old, new, added, absent = answers(call)
        base = git(shop, "show", "main:src/cart.rs")
        shown = [line[7:] for line in old.split("\n")[2:-1]]
        assert "\n".join(shown).strip() == base.strip() and old != new
        assert added == "[the pull request adds `src/total.rs`]"
        assert absent.startswith("[file not found")
        use(call, ("submit_review", CLEAN))
        run.finish()


def test_same_conversation_as_python(review, github, shop):  # noqa: F811
    talks, results = [], []
    for command in (None, PYTHON):
        config = settings(github)
        with review("--output", "json", base="main", config=config, command=command) as run:
            for looks in LOOKS:
                use(github.call(), *looks, content="Looking", reasoning_content="thought")
            last = github.call()
            talks.append(last.body)
            use(last, ("submit_review", REPLY))
            out, err = run.finish()
        results.append(json.loads(out[out.index("{\n") :]))
    ours, theirs = talks
    for mine, expected in zip(ours["messages"], renamed(theirs["messages"]), strict=True):
        # Symbolic links are listed in Python, which then cannot read them.
        if "STYLE.md" in str(mine["content"]) and mine["role"] == "tool":
            assert "not found" in mine["content"] or "failed to read" in mine["content"]
            continue
        if mine["role"] == "tool" and "ontent matches" in mine["content"]:
            # Python stops after 40 files, and shows no code around the matches.
            assert mine["tool_call_id"] == expected["tool_call_id"]
            found, theirs_found = matches(mine), matches(expected)
            assert found[: len(theirs_found)] == theirs_found
            continue
        if mine["role"] == "tool" and "no path matches" in mine["content"]:
            # Ours also says what `path_only` does.
            assert mine["content"].startswith(expected["content"].removesuffix("]"))
            continue
        assert mine == expected
    assert ours["tools"] == theirs["tools"] and ours["tool_choice"] == "auto"
    assert "response_format" not in ours
    assert results[0]["token_usage"].pop("attempts") == 3
    assert results[0] == results[1] and len(results[0]["comments"]) == 1
    text = str([m["content"] for m in ours["messages"] if m["role"] == "tool"])
    assert "UNCOMMITTED" not in text and "root:" not in text
    assert "vendor/total.rs:" not in text


def test_running_out_of_turns(review, github, shop):  # noqa: F811
    """Both ask for a review of what was seen, and then once more."""
    talks = []
    for command in (None, PYTHON):
        config = settings(github, agentic_max_hops=2)
        with review(base="main", config=config, command=command) as run:
            use(github.call(), read("src/total.rs"))
            use(github.call(), read("long.txt"))
            call = github.call()
            # Ours keeps the prompt cache at first.
            named = {"type": "function", "function": {"name": "submit_review"}}
            assert call.body["tool_choice"] == (named if command else "required")
            call.reply("I found nothing.")
            call = github.call()
            assert call.body["tool_choice"] == named
            talks.append(call.body["messages"])
            use(call, ("submit_review", CLEAN))
            assert "No issues found." in run.finish()[0]
    assert talks[0] == renamed(talks[1])


OTHER = json.dumps(
    {
        "summary": "More.",
        "comments": [
            {
                **json.loads(REPLY)["comments"][0],
                "line": 8,
                "title": "Held back",
                "category": "style",
            }
        ],
    }
)


def test_second_look_like_python(review, github, shop):  # noqa: F811
    """Everything it asked for is answered first, also next to the submission."""
    talks, results = [], []
    for command in (None, PYTHON):
        config = settings(github, second_look=True)
        with review("--output", "json", base="main", config=config, command=command) as run:
            use(github.call(), read("src/total.rs"), ("submit_review", REPLY))
            call = github.call()
            named = {"type": "function", "function": {"name": "submit_review"}}
            assert call.body["tool_choice"] == (named if command else "required")
            talks.append(call.body["messages"])
            use(call, ("submit_review", OTHER))
            out, _ = run.finish()
        results.append(json.loads(out[out.index("{\n") :]))
    ours, theirs = talks[0], renamed(talks[1])
    # Python answers the submission last. Each answer names its call.
    assert ours[:-3] == theirs[:-3] and ours[-1] == theirs[-1]
    assert all(message in theirs for message in ours) and len(ours) == len(theirs)
    results[0]["token_usage"].pop("attempts")
    assert results[0] == results[1]
    assert sorted(c["title"] for c in results[0]["comments"]) == [
        "Cart total adds the quantity",
        "Held back",
    ]


@pytest.mark.parametrize("answer", ["empty", "prose", "lookup", "failure"])
def test_second_look_never_costs_the_review(review, github, shop, answer):  # noqa: F811
    config = settings(github, second_look=True, agentic_max_hops=1)
    with review(base="main", config=config) as run:
        use(github.call(), read("src/total.rs"))
        use(github.call(), ("submit_review", REPLY))  # Out of turns.
        call = github.call()
        assert call.body["messages"][-2]["content"].startswith("Submitted review:")
        if answer == "empty":
            use(call, ("submit_review", CLEAN))
        elif answer == "prose":
            call.reply("Nothing else.")
        elif answer == "lookup":  # It may only submit now, so name that tool.
            use(call, read("src/total.rs"))
            again = github.call()
            assert again.body["messages"] == call.body["messages"]
            assert again.body["tool_choice"]["function"] == {"name": "submit_review"}
            use(again, ("submit_review", CLEAN))
        else:
            refuse(call, "private-canary", 500)
        out, err = run.finish()
    assert "Cart total" in out and "canary" not in out + err
    assert ("second look failed" in err) == (answer == "failure")
    assert github.calls.empty()


def test_security_pass_has_no_second_look(serve):  # noqa: F811
    rules = {"agentic_tools": True, "security_pass": True, "walkthrough": False}
    rules |= {"second_look": True, "max_concurrent_chunks": 1}
    with serve(review=rules, files={"a.rs": "x\n"}) as sim:
        sim.webhook(1)
        for _ in range(3):  # The review, its second look and the security pass.
            use(sim.call(), ("submit_review", CLEAN))
        assert sim.result()["result"]["status"] == "completed"
        assert sim.calls.empty()


def test_refused_choice_and_failure_after_evidence(review, github, shop):  # noqa: F811
    with review(base="main", config=settings(github)) as run:
        use(github.call(), read("src/total.rs"))
        refuse(github.call(), "private-canary", 500)
        refuse(github.call(), "Thinking is not possible if tool_choice forces a tool")
        call = github.call()
        assert call.body["tool_choice"] == "auto" and "cart()" in answers(call)[0]
        use(call, ("submit_review", REPLY))
        out, err = run.finish()
    assert "Cart total" in out and "canary" not in out + err


def test_cut_off_submission_is_repeated_with_less_thinking(review, github, shop):  # noqa: F811
    with review(base="main", config=settings(github, {"review_reasoning_effort": "high"})) as run:
        use(github.call(), read("src/total.rs"))
        call = github.call()
        assert call.body["reasoning_effort"] == "high"
        call.reply("Still thinking", finish="length")
        call = github.call()
        assert call.body["reasoning_effort"] == "low" and "cart()" in answers(call)[0]
        use(call, ("submit_review", REPLY))
        assert "Cart total" in run.finish()[0]


def test_second_cut_off_ends_the_review(serve):  # noqa: F811
    """A model that thinks until the limit is not asked to submit after that."""
    rules = {"agentic_tools": True, "walkthrough": False}
    with serve(review=rules, files={"a.rs": "x\n"}) as sim:
        sim.expected_error = "retrying with less thinking"
        sim.webhook(1)
        use(sim.call(), read("a.rs"))
        for _ in range(2):
            sim.call().reply("Still thinking", finish="length")
        result = sim.result()["result"]
        assert result["status"] == "incomplete"
        assert "cut off by the output limit" in json.dumps(result)
        assert sim.calls.empty()


def test_cut_off_without_a_retry_still_asks_for_the_review(serve):  # noqa: F811
    """Without thinking and with enough room there is nothing to change."""
    rules = {"agentic_tools": True, "walkthrough": False}
    llm = {"review_reasoning_effort": "off"}
    with serve(review=rules, llm=llm, files={"a.rs": "x\n"}) as sim:
        sim.webhook(1)
        use(sim.call(), read("a.rs"))
        sim.call().reply("Very long", finish="length")
        use(sim.call(), ("submit_review", CLEAN))
        assert sim.result()["result"]["status"] == "completed"
        assert sim.calls.empty()


def test_broken_submission_is_repeated(review, github, shop):  # noqa: F811
    with review(base="main", config=settings(github)) as run:
        use(github.call(), ("submit_review", '{"comments": ['), read("src/total.rs"))
        call = github.call()
        assert "not valid JSON" in answers(call)[0] and "cart()" in answers(call)[1]
        # A review that is written instead of submitted counts as well.
        call.reply(REPLY)
        assert "Cart total" in run.finish()[0]


@pytest.mark.parametrize("status", [400, 404, 422])
def test_endpoint_without_tools(serve, status):  # noqa: F811
    """One request then does it all, and later reviews do not try again."""
    with serve(review={"agentic_tools": True, "walkthrough": False}) as sim:
        sim.expected_error = "reviews without tools"
        sim.webhook(1)
        call = sim.call()
        assert call.body["tools"]
        refuse(call, '"auto" tool choice requires --enable-auto-tool-choice', status)
        for n in (1, 2):
            if n == 2:
                sim.webhook(2)
            call = sim.call()
            assert "tools" not in call.body
            assert "submit_review" not in call.body["messages"][0]["content"]
            assert call.body["response_format"] == {"type": "json_object"}
            call.reply()
            assert sim.result()["result"]["findings"] == 1


def test_fallback_without_tools(serve):  # noqa: F811
    llm = {"fallback_model": "vendor/spare", "max_retries": 1}
    with serve(llm=llm, review={"agentic_tools": True, "walkthrough": False}) as sim:
        sim.expected_error = "reviews without tools"
        sim.webhook(1)
        sim.call().reply("", status=504)
        call = sim.call()
        assert call.body["model"] == "spare" and call.body["tools"]
        refuse(call, "tool use is not supported", 404)
        call = sim.call()
        assert "tools" not in call.body
        call.reply()
        assert sim.result()["result"]["findings"] == 1


def test_one_refused_conversation_does_not_end_tools(serve):  # noqa: F811
    """Some servers reject the invalid arguments the model itself wrote."""
    rules = {"agentic_tools": True, "walkthrough": False}
    with serve(review=rules, files={"a.rs": "x\n"}) as sim:
        sim.expected_error = "reviews without tools"
        sim.webhook(1)
        use(sim.call(), read("a.rs"))
        for _ in range(2):  # The next turn and the request to submit.
            refuse(sim.call(), "invalid tool call arguments")
        call = sim.call()
        assert "tools" not in call.body
        call.reply()
        assert sim.result()["result"]["findings"] == 1
        sim.webhook(2)
        call = sim.call()
        assert call.body["tools"]
        use(call, ("submit_review", CLEAN))
        assert sim.result()["result"]["status"] == "completed"


def test_unreachable_model_is_not_asked_twice(review, github, shop):  # noqa: F811
    with review(base="main", config=settings(github)) as run:
        refuse(github.call(), "private-canary", 500)
        out, err = run.finish()
    assert "Review incomplete" in out and "canary" not in out + err
    assert github.calls.empty()


@pytest.mark.parametrize("archive", [200, 500])
def test_reads_the_reviewed_commit_on_github(serve, archive):  # noqa: F811
    rules = {"agentic_tools": True, "walkthrough": False}
    files = {
        "src/cart.rs": "cart\n",
        "src/shop.rs": f"let token = '{KEY}';\ncart();\n",
        "a b/#c.rs": "odd cart\n",
    }
    with serve(review=rules, files=files) as sim:
        sim.archive_status = archive
        if archive != 200:
            sim.expected_error = "searches only some files"
            sim.unreadable.add("src/cart.rs")
        sim.webhook(1)
        use(
            sim.call(),
            read("src/shop.rs"),
            grep("cart"),
            grep("odd"),
            read("a b/#c.rs"),
            read("src/cart.rs"),
        )
        call = sim.call()
        shop, found, _, odd, cart = answers(call)
        assert "[REDACTED]" in shop and KEY not in str(call.body)
        assert "src/shop.rs:2: cart();" in found and "a b/#c.rs:1: odd cart" in found
        assert "odd cart" in odd
        assert (cart == "[failed to read `src/cart.rs`]") == (archive != 200)
        call.reply(CLEAN)
        assert sim.result()["result"]["status"] == "completed"
        asked = [path for path, _ in sim.gets]
        # Everything is read once, and only at the commit under review.
        assert len([p for p in asked if "/contents/" in p]) == (1 if archive == 200 else 3)
        assert [p for p in asked if "/tarball/" in p] == [f"/repos/demo/repo/tarball/{sim.sha}"]
        assert [p for p in asked if "/git/trees/" in p] == [
            f"/repos/demo/repo/git/trees/{sim.sha}?recursive=1"
        ]


def test_push_interrupts_an_investigation(serve):  # noqa: F811
    with serve(review={"agentic_tools": True}, files={"a.rs": "x\n"}) as sim:
        sim.webhook(1)
        use(sim.call(), read("a.rs"))
        old = sim.call()
        sim.sha = "b" * 40
        sim.webhook(1, "synchronize")
        assert old.disconnected.wait(3)
        assert len(sim.call().body["messages"]) < len(old.body["messages"])


def test_security_pass_uses_tools(serve):  # noqa: F811
    rules = {"agentic_tools": True, "security_pass": True, "walkthrough": False}
    llm = {"security_model": "guard"}
    for agentic in (True, False):
        chosen = {**rules, "security_agentic": agentic, "max_concurrent_chunks": 1}
        with serve(review=chosen, llm=llm, files={"a.rs": "x\n"}) as sim:
            sim.webhook(1)
            sim.call().reply(CLEAN)
            call = sim.call()
            assert call.body["model"] == "guard" and ("tools" in call.body) == agentic
            if agentic:
                use(call, read("a.rs"))
                call = sim.call()
                assert call.body["model"] == "guard" and "x" in answers(call)[0]
            call.reply(CLEAN)
            assert sim.result()["result"]["status"] == "completed"


def test_quality_pass_suggests_but_never_blocks(serve):  # noqa: F811
    rules = {"agentic_tools": True, "quality_pass": True, "self_critique": True}
    rules |= {"max_concurrent_chunks": 1, "min_merge_confidence": 5, "second_look": True}
    found = {"path": "src/cart.rs", "line": 8, "severity": "blocker", "category": "bug"}
    found |= {"confidence": 0.8, "title": "Same as `total`", "body": "`src/a.rs` has it."}
    for grade in ("plausible", "unsupported"):
        with serve(publish=True, review=rules, files={"src/a.rs": "x\n"}) as sim:
            sim.webhook(1)
            for _ in range(2):  # The review and its second look.
                use(sim.call(), ("submit_review", CLEAN))
            call = sim.call()
            prompt = call.body["messages"][0]["content"]
            assert "simplicity reviewer" in prompt and "at most 3" in prompt
            use(call, read("src/a.rs"))
            call = sim.call()
            assert "x" in answers(call)[0]
            use(call, ("submit_review", json.dumps({"comments": [found]})))
            walkthrough(sim, score=4)
            check = sim.call()
            assert "category `simplification`" in check.body["messages"][0]["content"]
            use(check, graded(f"{grade.upper()}: `total` differs."))
            result = sim.result()["result"]
            assert result["findings"] == (grade == "plausible")
            # Without other findings, the score is what it is for a clean review.
            assert result["confidence"] == {"score": 5, "gate_failed": False}
            posted = [w[1]["comments"] for w in sim.writes if w[1].get("comments")]
            if grade == "plausible":
                assert "**Could be simpler**" in posted[0][0]["body"]
                assert "suggestion simplification -->" in posted[0][0]["body"]


def graded(summary):
    return "submit_review", json.dumps({"summary": summary, "comments": []})


def test_self_check_looks_up_code(serve):  # noqa: F811
    """Each finding on its own. One without a grade stays."""
    rules = {"agentic_tools": True, "self_critique": True, "walkthrough": False}
    (comment,) = json.loads(REPLY)["comments"]
    titles = ["Alpha overflow", "Beta leaks", "Gamma deadlock"]
    drafts = [
        {**comment, "title": t, "body": t, "category": t, "line": 7 + n}
        for n, t in enumerate(titles)
    ]
    with serve(publish=True, review=rules, files={"src/a.rs": "guard\n"}) as sim:
        sim.checks = [{"name": "Test", "status": "completed", "conclusion": "success"}]
        sim.webhook(1)
        use(sim.call(), ("submit_review", json.dumps({"comments": drafts})))
        checks = {}
        for _ in titles:
            call = sim.call()
            system, user = [m["content"] for m in call.body["messages"]]
            (title,) = [t for t in titles if t in user]
            checks[title] = call
            # All the same up to here, for the prompt cache.
            assert system == checks.setdefault("system", system)
            assert "- Test: success\n" in system and "read_file" in str(call.body["tools"])
        # A grade given along with a read has not seen the file.
        use(checks[titles[0]], read("src/a.rs"), graded("UNSUPPORTED: a guess."))
        call = sim.call()
        assert "guard" in answers(call)[0] and "not submitted" in answers(call)[1]
        use(call, graded("UNSUPPORTED: `guard` rules it out."))
        use(checks[titles[1]], graded("PROVEN: nothing frees it."))
        use(checks[titles[2]], graded("Hard to say."))
        result = sim.result()["result"]
        assert result["findings"] == 2
        assert result["model_errors"] == [{"stage": "self_critique", "reason": "no grade"}]
        (posted,) = [w[1]["comments"] for w in sim.writes if w[1].get("comments")]
        assert not any(titles[0] in c["body"] for c in posted)


def test_failed_quality_pass_does_not_fail_the_review(serve):  # noqa: F811
    rules = {"quality_pass": True, "max_concurrent_chunks": 1, "walkthrough": False}
    with serve(review=rules) as sim:
        sim.webhook(1)
        sim.call().reply(CLEAN)
        sim.call().reply("private-canary", 400)
        result = sim.result()["result"]
        assert result["status"] == "completed"
        assert [e["stage"] for e in result["model_errors"]] == ["quality"]


def test_conversation_fits_the_context(review, github, shop):  # noqa: F811
    # A large diff would be split, to leave room for the files.
    (shop / "small.rs").write_text("fn small() {}\n")
    git(shop, "add", "small.rs")
    git(shop, "commit", "-m", "Add a small file")
    with review(base="HEAD~1", config=settings(github)) as run:
        call = github.call()
        first = call.body["messages"]
        run.process.kill()
        tools = len(json.dumps(call.body["tools"], ensure_ascii=False, separators=(",", ":")))
    limit = (sum(len(m["content"]) for m in first) + tools) // 4 + 1000
    config = settings(github, llm={"max_context_tokens": limit})
    with review(base="HEAD~1", config=config) as run:
        use(github.call(), read("long.txt"), read("long.txt"))
        call = github.call()
        long, spent = answers(call)
        assert 1000 < len(long) < 4000 and "budget exhausted" in spent
        size = sum(len(m["content"]) for m in call.body["messages"]) + tools
        assert size < limit * 4 + 200
        use(call, ("submit_review", CLEAN))
        run.finish()
    # Without room for any answer, the tools are left out.
    config = settings(github, llm={"max_context_tokens": limit - 1500})
    with review(base="HEAD~1", config=config) as run:
        call = github.call()
        assert "tools" not in call.body
        call.reply(CLEAN)
        run.finish()


@pytest.mark.parametrize("off", ["agentic_tools", "code_context", "stdin"])
def test_without_tools(review, github, shop, off):  # noqa: F811
    source = {"diff": DIFF.encode()} if off == "stdin" else {"base": "main"}
    changes = {} if off == "stdin" else {off: False}
    with review(config=settings(github, **changes), **source) as run:
        call = github.call()
        assert "tools" not in call.body
        call.reply(CLEAN)
        run.finish()
