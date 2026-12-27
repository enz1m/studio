"""Generate installed Rust dependency notices from locked Cargo trees."""

import hashlib
from pathlib import Path
import re
import sys
import tomllib

vendor, checkouts, lock, x86_tree, arm_tree, output = map(Path, sys.argv[1:])
packages = {
    (p["name"], p["version"]): p
    for p in tomllib.loads(lock.read_text())["package"]
}
members = set()
for tree in (x86_tree, arm_tree):
    for line in tree.read_text().splitlines():
        # Cargo can group build dependencies under a separate heading.
        match = re.match(r"^([\w-]+) v(\S+)", line)
        if match:
            members.add(match.groups())

notices = {}
index = []
for name, version in sorted(members):
    entry = packages[name, version]
    source = entry.get("source")
    if not source:
        continue
    crate = vendor / f"{name}-{version}"
    metadata = tomllib.loads((crate / "Cargo.toml").read_text())["package"]
    info = metadata.get("license", "See notice")
    files = set()
    roots = [crate]
    if source.startswith("git+"):
        repository = source.split("?")[0].removesuffix(".git").rsplit("/", 1)[-1]
        revision = source.rsplit("#", 1)[-1][:7]
        roots.extend(sorted(checkouts.glob(f"{repository}-*/{revision}")))
    for root in roots:
        files.update(
            p for p in root.iterdir()
            if p.is_file() and p.name.lower().startswith(
                ("license", "licence", "copyright", "notice", "copying", "unlicense", "upstream-")
            )
        )
    if metadata.get("license-file"):
        text = crate / metadata["license-file"]
        if text.is_file():
            files.add(text)
    if not files:
        raise SystemExit(f"No notice found for {name} {version} ({info})")
    ids = set()
    for path in sorted(files):
        content = path.read_bytes()
        digest = hashlib.sha256(content).hexdigest()[:16]
        notices[digest] = content.decode("utf-8", errors="replace")
        ids.add(digest)
    index.append(f"{name} {version} | {info} | {', '.join(sorted(ids))}")

with output.open("w") as out:
    print("Rust dependency notices for Studio", file=out)
    print("Sources are pinned by Cargo.lock. Texts are deduplicated by content.", file=out)
    print(*index, sep="\n", file=out)
    for digest, notice in sorted(notices.items()):
        print(f"\n--- {digest} ---\n\n{notice.rstrip()}", file=out)
print(f"{len(index)} packages, {len(notices)} notice texts")
