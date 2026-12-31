"""Refresh the static review vocabulary embedded in mithrandiff-core."""

import json
import re
from pathlib import Path

from mira.analysis import severity
from mira.config import FilterConfig
from mira.core import engine, file_filter, file_types, passes, priority
from mira.index import indexer, manifests
from mira.llm import agentic_tools
from mira.llm.prompts import footguns
from mira.llm.tool_schemas import SUBMIT_REVIEW_TOOL
from mira.security import secrets_scan

DATA = Path(__file__).parents[1] / "mithrandiff-core/src/review/data.json"

# Python has none for Rust.
RUST = [
    "**Panic on input** — `unwrap()`, `expect()`, `[i]` and `unreachable!()` on a value from a file, the network or a user turn bad input into a crash. Return an error. They are fine for invariants the code itself upholds.",
    "**Guard held across `.await`** — a `std::sync::MutexGuard`, `RefCell` borrow or database connection kept over an await point can deadlock or starve other tasks. A temporary in a `match` or `if let` head lives longer than it looks.",
    "**Swallowed `Result`** — `let _ = f()`, `.ok()`, `unwrap_or_default()` and `a.and(b)` drop an error. `filter_map(Result::ok)` silently skips items, and never ends on an iterator that repeats its error.",
    "**`?` skips the cleanup** — an early return in a loop or before the last step leaves the remaining items, temporary files or a half-written output behind.",
    "**`as` truncates and wraps** — `len as u32` and `x as usize` never fail, they change the value. Use `try_from`. Plain `+`, `-` and `*` wrap in release builds: use `checked_*` or `saturating_*` on sizes and offsets from outside.",
    "**Byte offsets in `str`** — `&s[..n]` panics inside a multi-byte character. Use `char_indices`, `get(..n)` or `floor_char_boundary`.",
    "**Allocation from a declared size** — `vec![0; n]`, `with_capacity(n)` or `read_to_end` on a decoder, with a size from a header, lets a small file use all memory. Cap it first.",
    "**Blocking work in async code** — `std::fs`, heavy computing or a synchronous client in an async function stalls every task on that worker thread. Use `spawn_blocking`.",
    "**Cancelled halfway** — a future dropped by `select!` or a timeout stops at its last `.await`, so state changed before it stays half done. Dropping a `JoinHandle` does not stop its task and hides its panic.",
    "**`read` and `write` may do less** — both return how many bytes they handled. Use `read_exact` and `write_all`, and `flush` a `BufWriter`, as its drop ignores errors.",
    "**`unsafe` without a reason that holds** — check the stated invariant against every caller: aliasing, alignment, initialized memory, lifetimes of raw pointers, and a manual `Send` or `Sync`.",
    "**`Eq`, `Hash` and `Ord` that disagree** — a manual `PartialEq` next to a derived `Hash`, or a `cmp` that ignores a field, loses entries in maps, sets and `dedup`.",
]

_suffix = passes._tools_system_suffix


def tools_suffix(turns):
    """Python's text, but it says that a turn can hold several calls and what is out of reach."""
    helpers = {
        "You have two helpers": "You have four helpers",
        "checks: `read_file(path, start_line?, end_line?)` and `grep_repo(": "checks: "
        "`find_callers(name, path?)`, `read_symbol(name, path?)`, `read_file(path, start_line?, end_line?, before?)` and `grep_repo(",
    }
    ours = "rather than browsing, and ask for all of it in one turn, which can hold several calls;"
    text = _suffix(turns).replace("rather than browsing;", ours)
    # With the words before it, so that loading this a second time adds nothing.
    helpers["in a large file. Skip the"] = (
        "in a large file. They only see this repository, not the code of its libraries, so do not "
        "look for that. Skip the"
    )
    for theirs, ours in helpers.items():
        text = text.replace(theirs, ours)
    return text


def lookups():
    """Python's definitions, but a search reads every file and shows functions. Two tools more."""
    text = json.dumps(agentic_tools.AGENTIC_TOOLS)
    for theirs, ours in {
        "scans the files most related to the PR first (same directories, same language, "
        "names mentioning the pattern) and returns up to 30 line-level hits": "reads every "
        "text file and returns up to 30 matching lines, those most related to the PR first. If "
        "there are no more than that, the functions around them follow, so you need not read "
        "those again",
        "Narrow with `path_glob` when a search comes back empty.": "Narrow with `path_glob` "
        "when there are more.",
        "`src/auth/*`. Defaults": "`src/auth/*`. Without a folder, as in `Cargo.*`, it matches in "
        "every folder. Defaults",
    }.items():
        text = text.replace(theirs, ours)
    by_name = {
        "name": "read_symbol",
        "description": "Read a function, method or type by its name, without knowing its file or "
        "lines. Returns the whole definition from wherever it is, those nearest to the PR first. "
        "Prefer this over searching for a definition and then reading the file.",
        "parameters": {
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "For example `parse_config`, `Cart`, or `Cart.add` for a method.",
                },
                "path": {
                    "type": ["string", "null"],
                    "description": "Optional repo-relative file to look in, if several define it.",
                },
            },
            "required": ["name"],
        },
    }
    callers = {
        "name": "find_callers",
        "description": "Find what uses a function, method or type, with the code around each use. "
        "Tells apart others of the same name where the code allows it, unlike a search. Use this "
        "to check what a changed signature or behaviour breaks.",
        "parameters": {
            "type": "object",
            "properties": {
                "name": by_name["parameters"]["properties"]["name"],
                "path": {
                    "type": ["string", "null"],
                    "description": "Optional repo-relative file that defines it, if several do.",
                },
            },
            "required": ["name"],
        },
    }
    # Already there when a test loads this a second time.
    ours = ("read_symbol", "find_callers")
    theirs = [t for t in json.loads(text) if t["function"]["name"] not in ours]
    theirs[0]["function"]["parameters"]["properties"]["before"] = {
        "type": ["boolean", "null"],
        "description": "If true, return the file as it was before the pull request, also if it was "
        "deleted or renamed. Use this to compare behaviour.",
    }
    return [*theirs, *({"type": "function", "function": tool} for tool in (by_name, callers))]


def vocabulary():
    return {
        "extensions": file_types.EXTENSION_LANGUAGES | {".dwl": "dataweave"},
        "filenames": file_types.FILENAME_LANGUAGES,
        "prefixes": file_types._FILENAME_PREFIX_LANGUAGES,
        "footguns": footguns._FOOTGUNS | {"rust": RUST},
        "universal": footguns._UNIVERSAL,
        "exclude_patterns": FilterConfig().exclude_patterns,
        "manifests": [pattern.pattern for pattern, _ in manifests._PARSERS],
        "lockfile": manifests._LOCKFILE.pattern,
        "generated_markers": file_filter._GENERATED_MARKERS,
        "sensitive": [pattern.pattern for pattern in priority._SENSITIVE_PATTERNS],
        "low": [pattern.pattern for pattern in priority._LOW_PRIORITY_PATTERNS],
        "never": [pattern.pattern for pattern in priority._NEVER_PATTERNS],
        "exploitable": severity._EXPLOITABLE_KEYWORDS,
        "security": severity._SECURITY_SMELL_KEYWORDS,
        "secrets": [
            (pattern.pattern, bool(pattern.flags & re.IGNORECASE), label)
            for pattern, label, _ in secrets_scan._SECRET_PATTERNS
        ],
        "secret_placeholder": secrets_scan._PLACEHOLDER_RE.pattern,
        "security_skip": engine._SECURITY_PASS_SKIP_PATTERNS,
        "security_tests": engine._SECURITY_TEST_SUFFIXES,
        "style": severity._STYLE_KEYWORDS,
        "index_skip": indexer._SKIP_PATTERNS,
        "tools": {
            "definitions": [*lookups(), SUBMIT_REVIEW_TOOL],
            "instructions": tools_suffix("{turns}"),
            "submit": passes._FORCED_SUBMIT_PROMPT,
            "second_look": passes._SECOND_LOOK_PROMPT,
            "skip_extensions": agentic_tools._SKIP_EXTS,
            "skip_folders": agentic_tools._SKIP_DIRS,
            "tests": agentic_tools._TEST_HINTS,
            "common": sorted(agentic_tools._RANK_STOPWORDS),
        },
        "unindexed": sorted(file_types._NON_INDEXABLE_LANGUAGES),
    }


def render():
    return json.dumps(vocabulary(), sort_keys=True, indent=2, ensure_ascii=False) + "\n"


if __name__ == "__main__":
    DATA.write_text(render(), encoding="utf-8")
