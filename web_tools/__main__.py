"""Build the bundled web interface on a developer machine."""
import argparse
import json
from pathlib import Path
import shutil
import tempfile

from web_tools.distribution import build_base
from web_tools.paths import PROJECT_ROOT


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["build-base"])
    parser.add_argument("--root", type=Path, default=PROJECT_ROOT)
    parser.add_argument("--runtime", type=Path)
    args = parser.parse_args()
    node, npm = shutil.which("node"), shutil.which("npm")
    if not node or not npm:
        parser.error("Install Node.js and npm before building the web interface")
    with tempfile.TemporaryDirectory() as work:
        result = build_base(args.root.resolve(), (args.runtime or Path(work)).resolve(),
                            toolchain=(node, npm))
    print(json.dumps(result, default=str))


if __name__ == "__main__":
    main()
