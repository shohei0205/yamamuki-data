"""手入力のランドマークを検証し、地点データの下書き Release を作る。"""

import argparse
import json
from pathlib import Path

from release_tools import landmark_release

DATASET = "landmarks"
ROOT = Path(__file__).resolve().parents[1]
DATA = ROOT / "landmarks.json"


def landmark_validator():
    return landmark_release.validator(DATASET)


def prepare(version, directory):
    return landmark_release.prepare(version, directory, DATASET, "ランドマーク", json.loads(DATA.read_bytes()))


def create_draft(version, directory):
    return landmark_release.create_draft(
        version, directory, prepare, "ランドマークの位置と地盤標高、建造物の高さと上下の近似直径を収録しています。")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("prepare", "draft"))
    parser.add_argument("--version", required=True)
    parser.add_argument("--directory", type=Path, default=ROOT / "dist")
    args = parser.parse_args()
    if args.command == "draft":
        create_draft(args.version, args.directory)
    else:
        prepare(args.version, args.directory)


if __name__ == "__main__":
    main()
