"""手入力のランドマークを検証し、地点データの下書き Release を作る。"""

import argparse
from datetime import datetime, timezone
import gzip
import hashlib
import json
import os
from pathlib import Path

from jsonschema import Draft202012Validator
from referencing import Registry, Resource

from release_tools import point_release, release_data
from distribution_license import LICENSE_FILE, authors, license_url, write_license_files
from document_metadata import copy_manifest_metadata, point_document_json, pretty_json

DATASET = "landmarks"
ROOT = Path(__file__).resolve().parents[1]
DATA = ROOT / "landmarks.json"


def landmark_validator():
    # 共通スキーマの相対参照もリポジトリ内で解決する。
    points = ROOT.parent
    schema = points / "schemas/landmarks-v6.schema.json"
    registry = Registry()
    for path in (schema, points / "schemas/data-v6.schema.json",
                 points / "schemas/point-common-v1.schema.json",
                 points.parent / "schemas/metadata-v1.schema.json"):
        definition = json.loads(path.read_bytes())
        Draft202012Validator.check_schema(definition)
        registry = registry.with_resource(path.as_uri(), Resource.from_contents(definition))
    return Draft202012Validator({"$ref": schema.as_uri()}, registry=registry)


def prepare(version, directory):
    tag = release_data.release_tag(version, dataset=DATASET)
    url = release_data.download_url(version, dataset=DATASET)
    body = json.loads(DATA.read_bytes())
    body["metadata"]["authors"] = authors()
    landmark_validator().validate(body)
    raw = point_document_json(body).encode("utf-8")
    archive = gzip.compress(raw, mtime=0)
    manifest = {
        "schemaVersion": 6, "dataSchemaVersion": 6, "name": "ランドマーク",
        "version": version, "fileName": "landmarks.json.gz", "downloadUrl": url,
        "licenseUrl": license_url(url), "sha256": hashlib.sha256(archive).hexdigest(),
        "sizeBytes": len(archive), "uncompressedSizeBytes": len(raw),
        "dataTimestamp": datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z"),
    }
    copy_manifest_metadata(manifest, body["metadata"])
    directory.mkdir(parents=True, exist_ok=True)
    (directory / manifest["fileName"]).write_bytes(archive)
    (directory / "manifest.json").write_text(
        pretty_json(manifest, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    write_license_files(directory, manifest)
    point_release.validate(directory, DATASET, tag, "stable")
    return tag, manifest


def create_draft(version, directory):
    if os.environ.get("GITHUB_REF") != "refs/heads/main":
        raise ValueError("下書き Release の作成は main ブランチ限定です")
    tag, manifest = prepare(version, directory)
    notes = directory / "notes.md"
    count = manifest["metadata"]["pointCount"]
    credits = "\n".join(s["attribution"] for s in manifest["metadata"]["sources"] if s.get("attribution"))
    notes.write_text(
        "ランドマークの位置と地盤標高、建造物の高さと上下の近似直径を収録しています。\n\n"
        f"- 地点数: {count}\n- SHA-256: `{manifest['sha256']}`\n"
        f"- 入力コミット: `{os.environ['GITHUB_SHA']}`\n\n"
        f"{credits}\n各施設の資料は添付の LICENSE.txt を参照してください。\n\n"
        f"{release_data.TEMPORARY_DRAFT_MARKER}\n", encoding="utf-8", newline="\n")
    files = (manifest["fileName"], "manifest.json", LICENSE_FILE)
    _, url = release_data.create_verified_release(tag, directory, files, notes, tag, "stable", publish=False)
    release_data.append_summary(f"\n## ランドマーク\n\n{count} 地点の[下書き Release を開く]({url})\n")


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
