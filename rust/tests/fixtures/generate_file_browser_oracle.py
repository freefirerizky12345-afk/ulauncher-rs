"""Dump the Python file browser mode's behaviour for a fixed directory tree.

Run from the repository root with the Python source importable:

    PYTHONPATH=. python3 rust/tests/fixtures/generate_file_browser_oracle.py

`rust/tests/file_browser_parity.rs` builds the same tree (same names, same access
times) and compares, so the fuzzy threshold, the ordering, the icons and the
query rewriting cannot drift silently.

The tree lives under a throwaway directory whose path is recorded as `<tmp>`, so
the fixture does not depend on the machine it was generated on.
"""

import json
import os
import tempfile
from pathlib import Path

# Access times are fixed so `list_files(sort_by_atime=True)` is reproducible.
ATIMES = {
    "alpha.txt": 1655837759,
    "bravo.txt": 1655839002,
    "charlie.txt": 1655839892,
    "delta.txt": 1655837959,
    "notes.md": 1655838000,
    "run.sh": 1655838500,
    "sub": 1655839999,
    "zub": 1655837000,
    ".hidden.txt": 1655837500,
}

EXECUTABLE = "run.sh"

QUERIES = [
    "<tmp>/",
    "<tmp>",
    "<tmp>/alpha.txt",
    "<tmp>/alpha",
    "<tmp>/sub",
    "<tmp>/sub/",
    "<tmp>/sub/deep.txt",
    "<tmp>/ch",
    "<tmp>/.hid",
    "<tmp>/zzz",
    "~~",
    "",
    "   ",
    # Rewrites only: these never list the host's directories.
    "$HOME/",
    "${HOME}/Downloads",
    "$ULAUNCHER_TEST_UNSET/",
]

BACKSPACE = [
    "<tmp>/",
    "<tmp>",
    "<tmp>/alpha.txt",
    "<tmp>/sub/",
    "/",
    "",
    "x",
    "a/b",
    "~/",
    "~/.",
    "  <tmp>/  ",
]


def build_tree(root: Path) -> None:
    for name in ["alpha.txt", "bravo.txt", "charlie.txt", "delta.txt", "notes.md", "run.sh", ".hidden.txt"]:
        path = root / name
        path.write_text(name, encoding="utf-8")
        path.chmod(0o755 if name == EXECUTABLE else 0o644)
    (root / "sub").mkdir()
    (root / "sub" / "deep.txt").write_text("deep", encoding="utf-8")
    (root / "zub").mkdir()
    # A symlink loop: `DirEntry.stat()` fails, so the entry is dropped.
    (root / "loop").symlink_to(root / "loop")
    for name, atime in ATIMES.items():
        os.utime(root / name, (atime, atime), follow_symlinks=False)


def collect() -> dict[str, object]:
    from ulauncher.internals.query import Query
    from ulauncher.modes.file_browser.file_browser_mode import FileBrowserMode
    from ulauncher.modes.file_browser.get_icon_from_path import get_icon_from_path

    root = Path(tempfile.mkdtemp(prefix="ulauncher-rs-file-oracle-"))
    build_tree(root)
    tmp = str(root)
    base = root.name

    def scrub(value: object) -> object:
        if isinstance(value, str):
            return value.replace(tmp, "<tmp>")
        if isinstance(value, list):
            return [scrub(item) for item in value]
        if isinstance(value, dict):
            return {key: scrub(item) for key, item in value.items()}
        return value

    def expand(text: str) -> str:
        return text.replace("<tmp>", tmp).replace("<base>", base)

    def summarize(effect: dict) -> dict:
        """The subset of the effect the Rust port models, in a comparable shape."""
        if effect["type"] == "effect:set_query":
            return {"type": effect["type"], "query": effect["query"]}
        results = []
        for result in effect["results"]:
            results.append(
                {
                    "name": result["name"],
                    "path": result["path"],
                    "icon": result["icon"],
                    "compact": result["compact"],
                    "highlightable": result["highlightable"],
                    "actions": [
                        {
                            "id": action_id,
                            "name": action["name"],
                            "icon": action.get("icon", ""),
                        }
                        for action_id, action in result["actions"].items()
                    ],
                }
            )
        return {"type": effect["type"], "results": results}

    mode = FileBrowserMode()
    effects: dict[str, object] = {}
    for text in QUERIES:
        query = Query(None, expand(text))
        sent: list[dict] = []
        mode.handle_query(query, sent.append)
        effects[text] = scrub([summarize(effect) for effect in sent])

    listings = {
        "by_name": mode.list_files(tmp),
        "by_atime": mode.list_files(tmp, sort_by_atime=True),
        "sub": mode.list_files(str(root / "sub")),
    }

    icons = {}
    for name in ["alpha.txt", "notes.md", "run.sh", "sub", "zub", "loop", ".hidden.txt"]:
        path = root / name
        icons[name] = get_icon_from_path(str(path), path.is_dir())

    backspace = {}
    for text in BACKSPACE:
        result = mode.handle_backspace(expand(text))
        backspace[text] = scrub(str(result)) if result is not None else None

    matches = {
        text: mode.matches_query_str(expand(text))
        for text in ["<tmp>/", "~", "$HOME/Videos", "/", " /foo", "test", "+", " "]
    }

    return {
        "tmp": "<tmp>",
        "base": base,
        "atimes": ATIMES,
        "executable": EXECUTABLE,
        "queries": QUERIES,
        "effects": effects,
        "listings": listings,
        "icons": icons,
        "backspace": backspace,
        "matches": matches,
    }


def main() -> None:
    payload = collect()
    target = Path(__file__).parent / "file_browser_oracle.json"
    target.write_text(json.dumps(payload, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    print(f"wrote {target}")


if __name__ == "__main__":
    main()
