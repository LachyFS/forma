#!/usr/bin/env python3
"""Copy the third-party notices and the licences they point to into a package."""
import argparse
from pathlib import Path
import shutil

ROOT = Path(__file__).resolve().parents[1]


def files():
    """Paths relative to the repository, which the notices themselves use."""
    licences = sorted(path.relative_to(ROOT) for path in (ROOT / "assets").rglob("LICENSE-*.txt"))
    return [Path("THIRD_PARTY_NOTICES.md"), *licences]


def folder(platform, package):
    """Where a packed application keeps its notices."""
    return package / "Contents/Resources" if platform.startswith("macos") else package


def install(destination):
    for path in files():
        target = destination / path
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / path, target)


def check(platform, package):
    missing = [str(path) for path in files() if not (folder(platform, package) / path).is_file()]
    if missing:
        raise ValueError(f"The package lacks third-party notices: {', '.join(missing)}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    install(parser.parse_args().destination)
