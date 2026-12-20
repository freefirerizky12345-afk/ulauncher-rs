"""Record how the Python CLI parses arguments, so the Rust port can match it.

The fixture covers the parser outcomes (arguments, help, errors), not the command
handlers: those touch the network, the filesystem, or a main loop.

Run from the repository root:

    COLUMNS=80 PYTHONPATH=. python3 rust/tests/fixtures/generate_cli_oracle.py
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import sys
from typing import Any

from ulauncher import cli

CASES: list[list[str]] = [
    [],
    ["-v"],
    ["--verbose"],
    ["-v", "--verbose"],
    ["show"],
    ["show", "foo"],
    ["show", "foo bar"],
    ["show", "-"],
    ["show", "-1"],
    ["show", "--verbose"],
    ["show", "-v"],
    ["--verbose", "show"],
    ["show", "-v", "foo"],
    ["show", "foo", "-v"],
    ["show", "--", "-x"],
    ["show", "--", "--verbose"],
    ["show", "--"],
    ["show", "--", "a", "b"],
    ["show", "a", "--", "b"],
    ["show", "foo", "bar"],
    ["show", "-h"],
    ["show", "--help"],
    ["show", "--hel"],
    ["show", "--verb"],
    ["show", "--v"],
    ["show", "-x"],
    ["show", "--bogus"],
    ["show", "--bogus", "--help"],
    ["show", "--version"],
    ["show", "--with-debugger=true", "x"],
    ["show", "-v=true"],
    ["show", "-vtrue"],
    ["show", "--verb=x"],
    ["show", "-h", "foo"],
    ["toggle"],
    ["toggle", "extra"],
    ["toggle", "--verbose"],
    ["start"],
    ["start", "-vh"],
    ["start", "-hv"],
    ["start", "-vx"],
    ["start", "--version"],
    ["extensions"],
    ["e"],
    ["extensions", "--bogus"],
    ["themes"],
    ["t"],
    ["install", "git://example"],
    ["install"],
    ["install", "--verbose"],
    ["install", "a", "b"],
    ["install", "-1"],
    ["install", "--", "-1"],
    ["install", "a", "--", "b"],
    ["install", "--", "--x"],
    ["i", "git://example"],
    ["uninstall", "ext-id"],
    ["rm", "ext-id"],
    ["uninstall"],
    ["upgrade"],
    ["upgrade", "ext-id"],
    ["up", "ext-id"],
    ["upgrade", "-1"],
    ["upgrade", "--"],
    ["upgrade", "--x"],
    ["preview", "/tmp/demo"],
    ["preview", "--with-debugger", "/tmp/demo"],
    ["preview"],
    ["preview", "--with", "/tmp"],
    ["preview", "--wi=/tmp"],
    ["preview", "--with-debugger=x", "/tmp"],
    ["pr", "/tmp/demo"],
    ["--verbose"],
    ["--verbose", "start"],
    ["--verbose", "install", "git://example"],
    ["-v", "extensions"],
    ["-v", "--", "show"],
    ["--"],
    ["--", "show"],
    ["--", "bogus"],
    ["--", "-h"],
    ["--", "--version"],
    ["--bogus"],
    ["--bogus", "show"],
    ["--version"],
    ["--vers"],
    ["--h"],
    ["--he"],
    ["--help"],
    ["-h"],
    ["--version", "--help"],
    ["-h", "--version"],
    ["-hv"],
    ["-vh"],
    ["--=x"],
    ["--version=x"],
    ["--help=x"],
    ["-v", "--help"],
    ["bogus"],
    ["sh"],
    ["s"],
    ["starp"],
    ["showw"],
]


def run_case(args: list[str]) -> dict[str, Any]:
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        try:
            parsed = cli.parse(list(args))
        except SystemExit as exit_error:
            return {
                "args": args,
                "exit": exit_error.code,
                "stdout": out.getvalue(),
                "stderr": err.getvalue(),
            }
    return {"args": args, "parsed": dict(parsed)}


def help_texts() -> dict[str, str]:
    result = {"": cli._get_parser().format_help()}
    for name in ["start", "show", "toggle", "extensions", "themes", "install", "uninstall", "upgrade", "preview"]:
        parser = cli._get_parser()._subparsers._group_actions[0].choices[name]  # noqa: SLF001
        result[name] = parser.format_help()
    return result


def usage_texts() -> dict[str, str]:
    result = {"": cli._get_parser().format_usage()}
    for name in ["show", "preview", "install"]:
        parser = cli._get_parser()._subparsers._group_actions[0].choices[name]  # noqa: SLF001
        result[name] = parser.format_usage()
    return result


def main() -> None:
    if "COLUMNS" not in os.environ:
        sys.exit("set COLUMNS (e.g. COLUMNS=80) so the widths are reproducible")
    fixture = {
        "columns": int(os.environ["COLUMNS"]),
        "version": cli.version,
        "cases": [run_case(case) for case in CASES],
        "help": help_texts(),
        "usage": usage_texts(),
    }
    path = os.path.join(os.path.dirname(__file__), "cli_oracle.json")
    with open(path, "w", encoding="utf-8") as fixture_file:
        json.dump(fixture, fixture_file, indent=2, ensure_ascii=False)
        fixture_file.write("\n")
    print(f"wrote {path}")


if __name__ == "__main__":
    main()
