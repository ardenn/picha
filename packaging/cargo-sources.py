#!/usr/bin/env python3
"""Lists every crate in Cargo.lock as a source for Flatpak, which builds without a network.

The list goes to cargo-sources.json beside this script.
"""

import json
import tomllib
from pathlib import Path

HERE = Path(__file__).parent
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
CONFIG = """[source.crates-io]
replace-with = "vendored"

[source.vendored]
directory = "cargo/vendor"
"""

lock = tomllib.loads((HERE.parent / "Cargo.lock").read_text())
sources = []
for package in lock["package"]:
    source = package.get("source")
    # Picha's own crates have none.
    if source is None:
        continue
    if source != REGISTRY:
        raise SystemExit(f"{package['name']} doesn't come from crates.io, which isn't supported")
    name, version, checksum = package["name"], package["version"], package["checksum"]
    folder = f"cargo/vendor/{name}-{version}"
    sources += [
        {
            "type": "archive",
            "archive-type": "tar-gzip",
            "url": f"https://static.crates.io/crates/{name}/{name}-{version}.crate",
            "sha256": checksum,
            "dest": folder,
        },
        # Cargo expects this file in a vendored crate.
        {
            "type": "inline",
            "contents": json.dumps({"package": checksum, "files": {}}),
            "dest": folder,
            "dest-filename": ".cargo-checksum.json",
        },
    ]
sources.append({"type": "inline", "contents": CONFIG, "dest": "cargo", "dest-filename": "config.toml"})
(HERE / "cargo-sources.json").write_text(json.dumps(sources, indent=1))
print(f"Listed {len(sources) // 2} crates")
