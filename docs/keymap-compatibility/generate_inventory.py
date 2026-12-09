#!/usr/bin/env python3
"""Regenerate the non-modal Zed keymap declaration inventory.

Run from any working directory:
    python3 docs/keymap-compatibility/generate_inventory.py
    python3 docs/keymap-compatibility/generate_inventory.py --check

This is a static inventory, not the GPUI context/precedence resolver.
"""
import argparse
import json
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[2]
OUTPUT = Path(__file__).with_name("bindings.tsv")
ASSETS = (
    "assets/keymaps/default-macos.json",
    "assets/keymaps/default-linux.json",
    "assets/keymaps/default-windows.json",
    "assets/keymaps/macos/jetbrains.json",
    "assets/keymaps/linux/jetbrains.json",
    "assets/keymaps/macos/vscode.json",
    "assets/keymaps/linux/vscode.json",
    "assets/keymaps/specific-overrides-macos.json",
    "assets/keymaps/specific-overrides.json",
)

STRING = r'"(?:\\.|[^"\\])*"'
COMMENT = re.compile(STRING + r"|//[^\r\n]*|/\*[\s\S]*?\*/")
TRAILING_COMMA = re.compile(STRING + r"|,\s*(?=[}\]])")


def parse_jsonc(source):
    def keep_string(match):
        token = match.group()
        return token if token.startswith('"') else ""

    return json.loads(TRAILING_COMMA.sub(keep_string, COMMENT.sub(keep_string, source)))


def tsv_field(value):
    return str(value).replace("\t", r"\t").replace("\r\n", r"\n").replace("\n", r"\n")


def inventory():
    rows = [["asset", "section", "context", "use_key_equivalents", "kind", "key", "action", "arguments"]]
    for asset in ASSETS:
        for index, section in enumerate(parse_jsonc((ROOT / asset).read_text(encoding="utf-8")), 1):
            for kind in ("unbind", "bindings"):
                for key, value in (section.get(kind) or {}).items():
                    if isinstance(value, list):
                        action = value[0]
                        arguments = json.dumps(value[1:], ensure_ascii=False, separators=(",", ":"))
                    else:
                        action = value or ""
                        arguments = ""
                    rows.append([
                        asset,
                        index,
                        section.get("context", ""),
                        str(section.get("use_key_equivalents", False)).lower(),
                        kind,
                        key,
                        action,
                        arguments,
                    ])
    return "".join("\t".join(map(tsv_field, row)) + "\n" for row in rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail if the TSV is stale")
    args = parser.parse_args()
    generated = inventory()
    if args.check:
        if not OUTPUT.exists() or OUTPUT.read_text(encoding="utf-8") != generated:
            print("bindings.tsv is stale; regenerate the inventory", file=sys.stderr)
            return 1
        return 0
    OUTPUT.write_text(generated, encoding="utf-8")
    print(f"Wrote {OUTPUT}")


if __name__ == "__main__":
    sys.exit(main())
