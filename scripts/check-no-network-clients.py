#!/usr/bin/env python3
"""BotSitter law check: no outbound network client as a normal dependency.

Design laws 2, 3, 4 and 6 share one test: the server makes no outgoing network
calls. This script reads `cargo metadata` and fails when an HTTP, SMTP or other
outbound network client crate is reachable through non-dev dependencies of
`botsitter-core` or `botsitter-server`. Test-only (dev) dependencies are
allowed, matching the law's stated exception.
"""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

ROOT_CRATES = ("botsitter-core", "botsitter-server")

BANNED_CLIENTS = {
    # HTTP clients
    "reqwest",
    "reqwest-middleware",
    "ureq",
    "curl",
    "curl-sys",
    "isahc",
    "surf",
    "attohttpc",
    "minreq",
    "http-client",
    "hyper-client",
    # SMTP / mail clients
    "lettre",
    "mail-send",
    "async-smtp",
    "smtp",
    "tokio-smtp",
    # Other outbound network clients
    "tokio-tungstenite",
    "tungstenite",
    "teloxide",
    "serenity",
    "matrix-sdk",
    "twilio",
    "mastodon-async",
}

LAW_TEXT = (
    "BotSitter laws 2, 3, 4 and 6 share one test: the server makes no outgoing "
    "network calls. Test-only dependencies are allowed; normal dependencies are not."
)


def normal_dep_ids(node: dict) -> list[str]:
    """Return package ids reachable through normal (non-dev, non-build) edges."""
    dep_ids: list[str] = []
    for dep in node.get("deps", []):
        kinds = dep.get("dep_kinds") or []
        if not kinds:
            dep_ids.append(dep["pkg"])
            continue
        if any(kind.get("kind") in (None, "normal") for kind in kinds):
            dep_ids.append(dep["pkg"])
    return dep_ids


def reachable_names(metadata: dict, root_names: tuple[str, ...]) -> dict[str, set[str]]:
    """Map each root crate to the package names in its normal-dependency closure."""
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    result: dict[str, set[str]] = {}
    for root in root_names:
        root_ids = [
            package_id
            for package_id, package in packages.items()
            if package["name"] == root
        ]
        if not root_ids:
            raise SystemExit(f"cargo metadata does not contain workspace crate {root!r}")
        seen: set[str] = set()
        stack = list(root_ids)
        while stack:
            package_id = stack.pop()
            if package_id in seen:
                continue
            seen.add(package_id)
            node = nodes.get(package_id)
            if node is not None:
                stack.extend(normal_dep_ids(node))
        result[root] = {packages[package_id]["name"] for package_id in seen}
    return result


def violations(metadata: dict) -> list[tuple[str, str]]:
    found: list[tuple[str, str]] = []
    for root, names in reachable_names(metadata, ROOT_CRATES).items():
        for name in sorted(names):
            if name in BANNED_CLIENTS:
                found.append((root, name))
    return found


def load_metadata() -> dict:
    manifest = Path(__file__).resolve().parent.parent / "Cargo.toml"
    completed = subprocess.run(
        [
            "cargo",
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--manifest-path",
            str(manifest),
        ],
        check=True,
        capture_output=True,
        text=True,
    )
    return json.loads(completed.stdout)


def describe(found: list[tuple[str, str]]) -> str:
    roots = sorted({root for root, _ in found})
    lines = [
        "FAIL: outbound network client in a normal dependency of "
        + ", ".join(roots)
        + ".",
    ]
    for root, name in found:
        lines.append(f"  - {root} -> {name}")
    lines.append(LAW_TEXT)
    return "\n".join(lines)


def self_test() -> int:
    """Prove the graph walk rejects normal edges and allows dev-only edges."""
    def fixture(kind: str | None) -> dict:
        return {
            "packages": [
                {"id": "server-id", "name": "botsitter-server"},
                {"id": "reqwest-id", "name": "reqwest"},
            ],
            "resolve": {
                "nodes": [
                    {
                        "id": "server-id",
                        "deps": [
                            {
                                "name": "reqwest",
                                "pkg": "reqwest-id",
                                "dep_kinds": [{"kind": kind, "target": None}],
                            }
                        ],
                    },
                    {"id": "reqwest-id", "deps": []},
                ]
            },
        }

    # Only inspect the server root for the self-test.
    normal_metadata = fixture(None)
    normal_metadata["packages"].append({"id": "core-id", "name": "botsitter-core"})
    normal_metadata["resolve"]["nodes"].append({"id": "core-id", "deps": []})
    dev_metadata = fixture("dev")
    dev_metadata["packages"].append({"id": "core-id", "name": "botsitter-core"})
    dev_metadata["resolve"]["nodes"].append({"id": "core-id", "deps": []})

    if not violations(normal_metadata):
        print("self-test failed: a normal reqwest dependency was not rejected", file=sys.stderr)
        return 1
    if violations(dev_metadata):
        print("self-test failed: a dev-only reqwest dependency was rejected", file=sys.stderr)
        return 1
    print("self-test passed: normal client dependency rejected, dev-only allowed")
    return 0


def main() -> int:
    if "--self-test" in sys.argv[1:]:
        return self_test()
    found = violations(load_metadata())
    if found:
        print(describe(found), file=sys.stderr)
        return 1
    print(
        "no outbound network client in the normal dependency closure of "
        + ", ".join(ROOT_CRATES)
        + " (BotSitter laws 2/3/4/6)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
