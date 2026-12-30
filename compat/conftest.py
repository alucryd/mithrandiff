"""Build the Rust preview once for end-to-end comparisons."""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
from pathlib import Path

import pytest
from jinja2 import FileSystemLoader

import review_data
from mira.core import passes
from mira.llm import agentic_tools
from mira.llm.prompts import footguns, review

HERE = Path(__file__).parent
PAUSED = "mithrandiff-paused"
# Our own addition, so that the rest of the prompts can be compared.
footguns._FOOTGUNS["rust"] = review_data.RUST
passes._tools_system_suffix = review_data.tools_suffix
agentic_tools.AGENTIC_TOOLS[:] = review_data.lookups()


class Loader(FileSystemLoader):
    """Python's prompts, but without asking for tests. Its self-check drops that again."""

    def get_source(self, environment, template):
        text, *rest = super().get_source(environment, template)
        if template == "review.jinja2":
            text = re.sub(r'- If the PR adds [^\n]*"Missing test coverage"[^\n]*\n', "", text)
            text = text.replace("missing abstractions, missing tests", "missing abstractions")
            logging = "- Adding logging statements\n"
            ours = "- Missing tests or test coverage (coverage tools report this)\n"
            text = text.replace(logging, logging + ours)
        return text, *rest


review.FileSystemLoader = Loader
# Python's command line with the changes above.
_START = f"import sys; sys.path.insert(0, {str(HERE)!r}); import conftest; "
PYTHON = [sys.executable, "-c", _START + "from mira.cli import main; main(prog_name='mira')"]


def renamed(answer):
    """What Python says, with our name in it."""
    if isinstance(answer, str):
        answer = answer.replace("<!-- mira", "<!-- mithrandiff").replace("mira-paused", PAUSED)
        return re.sub(r"\bMira\b", "Mithrandiff", answer)
    if isinstance(answer, dict):
        return {key: renamed(value) for key, value in answer.items()}
    if isinstance(answer, (list, tuple)):
        return type(answer)(map(renamed, answer))
    return answer


@pytest.fixture(scope="session")
def mithrandiff():
    result = subprocess.run(
        ["cargo", "build", "--locked", "--message-format=json", "-p", "mithrandiff-cli"],
        cwd=HERE.parent,
        capture_output=True,
        check=True,
        text=True,
    )
    return next(
        item["executable"]
        for item in map(json.loads, result.stdout.splitlines())
        if item.get("executable") and item["target"]["name"] == "mithrandiff"
    )


def upgrade(mithrandiff, root, url, **env):
    """Start the server once, which creates or updates the tables. Returns its messages."""
    # Its own, as another server may be reading one.
    config = root / f"upgrade-{threading.get_ident()}.yaml"
    config.write_text("llm: {base_url: 'http://127.0.0.1:9/v1', model: test}")
    secrets = {
        "MITHRANDIFF_GIT_TOKEN": "x",
        "MITHRANDIFF_WEBHOOK_SECRET": "x",
        "DATABASE_URL": url,
    }
    lines = []
    with subprocess.Popen(
        [mithrandiff, "serve", "--port", "0", "--config", str(config)],
        env=secrets | env,
        stderr=subprocess.PIPE,
        text=True,
    ) as run:
        for line in run.stderr:
            lines.append(line)
            if "listening on" in line:
                run.terminate()
    return "".join(lines)


@pytest.fixture(scope="module")
def database(mithrandiff):
    """A throwaway PostgreSQL cluster holding Python's tables, taken over by Rust.

    Each file has its own, because the files use the same pull request numbers.
    """
    installed = sorted(Path("/usr/lib/postgresql").glob("*/bin/initdb"))
    initdb = shutil.which("initdb") or (str(installed[-1]) if installed else None)
    if not initdb:
        if os.environ.get("CI"):
            pytest.fail("PostgreSQL is required in CI")
        pytest.skip("PostgreSQL server binaries are not installed")
    pg_ctl = str(Path(initdb).with_name("pg_ctl"))
    # A short path keeps the socket below the 107 byte limit.
    root = Path(tempfile.mkdtemp(prefix="mithrandiff-pg-", dir="/tmp"))
    data = str(root / "data")
    subprocess.run(
        [initdb, "-D", data, "-U", "mithrandiff", "-A", "trust", "-N"], check=True, stdout=-3
    )
    options = f"-c listen_addresses='' -c unix_socket_directories='{root}' -c fsync=off"
    log = str(root / "log")
    subprocess.run([pg_ctl, "-D", data, "-l", log, "-o", options, "-w", "start"], check=True)
    try:
        url = f"postgresql://mithrandiff@localhost/postgres?host={root}"
        from mira.dashboard.db import AppDatabase
        from mira.index.pg_store import PgIndexStore

        app = AppDatabase(url, admin_password="synthetic")
        index = PgIndexStore("demo", "repo", url)
        assert "listening on" in upgrade(mithrandiff, root, url)
        yield url, app, index
    finally:
        subprocess.run([pg_ctl, "-D", data, "-m", "immediate", "stop"], check=True)
        shutil.rmtree(root)
