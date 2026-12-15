"""コミット済みの国土地理院の地点 JSON を検証し、Release に配布する。"""

from datetime import datetime, timezone

import argparse
from collections import defaultdict
import gzip
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil

import sys
ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
from release_tools import release_data
from release_tools.point_validation import validate_rows
from scripts.supplements import validate_supplement_sources, read_supplements, apply_supplements
from scripts.point_document import rows as document_rows, metadata_of, document
from scripts.point_tags import validate_tag_metadata
from document_metadata import pretty_json, point_document_json, metadata_maps, name_reading

DATA = ROOT / "points/gsi-peaks"
FILE = "gsi-peaks.json"
SOURCE_FILE = "gsi-peaks-source.json"
INFO = "snapshot.json"
PROVENANCE = ("sources", "sourceDate", "experimental", "coordinatePolicy", "elevationPolicy")


def validate(points, added_ids=()):
    validate_rows(points)
    for point in points:
        if (point["id"] not in added_ids and not point["id"].startswith(("gsi-mountain-list:", "gsi-natural:", "gsi-vector:"))) or point.get("type") != "peak":
            raise ValueError("国土地理院の山頂以外の地点が含まれています")
        if point.get("nameReading") is not None and not name_reading(point["nameReading"]):
            raise ValueError("読みの形式が不正です")
        elevation = point.get("elevationM")
        if elevation is not None and (type(elevation) not in (int, float) or not math.isfinite(elevation)):
            raise ValueError("標高の形式が不正です")
        from document_metadata import alias_objects
        alias_objects(point.get("aliases"), legacy=False)


def snapshot(source, output=DATA):
    """手元で生成した地点と出典の要約だけを、コミット対象の場所へ取り込む。"""
    raw = (source / FILE).read_bytes()
    body = json.loads(raw)
    points = document_rows(body, 6)
    common = metadata_of(body)
    manifest = json.loads((source / "manifest.json").read_bytes())
    manifest_info = metadata_maps(manifest.get("metadata", manifest))
    if manifest.get("schemaVersion") == 6 and body.get("metadata") != manifest.get("metadata"):
        raise ValueError("地点 JSON と manifest の metadata が一致しません")
    if manifest_info["pointCount"] != len(points) or manifest["uncompressedSizeBytes"] != len(raw):
        raise ValueError("生成結果と manifest の件数・サイズが一致しません")
    if gzip.decompress((source / (FILE + ".gz")).read_bytes()) != raw:
        raise ValueError("生成した JSON と gzip の内容が一致しません")
    groups = defaultdict(list)
    for item in manifest.get("sourceFiles",manifest.get("sources")):
        url = item["url"]
        dem = re.search(r"/xyz/(dem(?:1a|5[abc])?_png|dem)/", url)
        kind = "vector" if "/optimal_bvmap-v1/" in url else "natural" if "/experimental_nnfpt/" in url else dem[1] if dem else "mountainList"
        groups[kind].append(item)
    for key in ("sources", "pointCount"):
        if common.get(key, {} if key == "sources" else None) != manifest_info.get(key, {} if key == "sources" else None):
            raise ValueError("地点 JSON と manifest の出典が一致しません")
    original_raw = gzip.decompress((source / (SOURCE_FILE + ".gz")).read_bytes())
    original = json.loads(original_raw)
    original_points = document_rows(original, 6)
    validate(original_points)
    supplements_raw = gzip.decompress((source / "supplements.json.gz").read_bytes())
    from scripts.supplements import validate_supplements
    supplements = validate_supplements(json.loads(supplements_raw))
    validate(points, {row["id"] for row in supplements["points"] if row.get("add") is True})
    from document_metadata import distributed_point, ordered_point
    if [distributed_point(p) for p in apply_supplements(original_points, supplements)] != points:
        raise ValueError("オリジナルと補足から生成結果を再現できません")
    info = {key: (original["metadata"]["sources"] if key == "sources" else manifest[key]) for key in PROVENANCE}
    info.update(inputSha256=hashlib.sha256(original_raw).hexdigest(), pointCount=len(original_points), sourceSnapshot={})
    if "coverageSource" in manifest:
        info["coverageSource"] = manifest["coverageSource"]
    for kind, items in sorted(groups.items()):
        dates = [item["fetchedAt"] for item in items]
        summary = {"fileCount": len(items), "firstFetchedAt": min(dates), "lastFetchedAt": max(dates)}
        if kind not in ("mountainList", "vector"):
            summary["urlTemplate"] = re.sub(r"/\d+/\d+(\.(?:geojson|txt|png))$", r"/{x}/{y}\1", items[0]["url"])
        if kind in ("mountainList", "vector"):
            summary["files"] = items
        info["sourceSnapshot"][kind] = summary
    output.mkdir(parents=True, exist_ok=True)
    (output / SOURCE_FILE).write_bytes(original_raw)
    (output / "supplements.json").write_bytes(supplements_raw)
    (output / INFO).write_text(pretty_json(info, context="", ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    return info


def prepare(version, directory, channel, source=DATA):
    if channel not in ("stable", "dev") or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*", version):
        raise ValueError("配布先または版の形式が不正です")
    repo = os.environ.get("GH_REPO", "shohei0205/yamamuki-data")
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo):
        raise ValueError("リポジトリ名が不正です")
    original_raw = (source / SOURCE_FILE).read_bytes()
    original = json.loads(original_raw)
    original_points = document_rows(original, 6)
    validate(original_points)
    info = json.loads((source / INFO).read_bytes())
    if info["inputSha256"] != hashlib.sha256(original_raw).hexdigest() or info["pointCount"] != len(original_points):
        raise ValueError("オリジナル JSON と出典情報が一致しません。snapshot コマンドで更新してください")
    if not info.get("sources") or not info.get("sourceSnapshot") or info["sources"] != original["metadata"].get("sources"):
        raise ValueError("オリジナル JSON と snapshot の出典が一致しません")
    supplements = read_supplements(source / "supplements.json")
    points = apply_supplements(original_points, supplements)
    validate(points, {row["id"] for row in supplements["points"] if row.get("add") is True})
    from document_metadata import metadata_maps
    common = metadata_maps(original["metadata"])
    common.pop("pointCount", None)
    sources = dict(common.get("sources", {}))
    for key, entry in supplements.get("sources", {}).items():
        if key in sources and sources[key] != entry:
            raise ValueError("元データと補足の出典 ID が競合しています: " + key)
        sources[key] = entry
    common["sources"] = sources
    from distribution_license import authors, license_url, write_license_files
    common["authors"] = authors()
    coverage_record = info.get("coverageSource")
    if "coverage" not in common or "geometry" not in common["coverage"]:
        if __package__:
            from .source_coverage import generated_coverage
        else:
            from source_coverage import generated_coverage
        common["coverage"], coverage_record = generated_coverage()
        for entry in coverage_record["metadataSources"]:
            sources[entry["name"]] = {k:v for k,v in entry.items() if k != "name"}
    from coverage_geometry import check_points
    check_points(common["coverage"]["geometry"], points)
    common.setdefault("language", "ja")
    tags = {**common.pop("tags", {}), **supplements.get("tags", {})}
    body = document(points, tags, **common)
    common = body["metadata"]
    raw = point_document_json(body).encode("utf-8")
    tag = release_data.release_tag(version, channel, dataset="gsi-peaks")
    archive = gzip.compress(raw, mtime=0)
    manifest = {key: info[key] for key in PROVENANCE}
    if common.get("tags"):
        manifest["tags"]=common["tags"]
    manifest.update(schemaVersion=6, dataSchemaVersion=6, name="山頂（国土地理院）", version=version,
                    fileName=FILE + ".gz", pointCount=len(points),
                    downloadUrl=f"https://github.com/{repo}/releases/download/{tag}/{FILE}.gz",
                    sha256=hashlib.sha256(archive).hexdigest(), sizeBytes=len(archive),
                    uncompressedSizeBytes=len(raw), inputSha256=info["inputSha256"], sourceSnapshot=info["sourceSnapshot"])
    if coverage_record is not None:
        manifest["coverageSource"] = coverage_record
    manifest["licenseUrl"] = license_url(manifest["downloadUrl"])
    manifest["dataTimestamp"] = datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")
    from document_metadata import copy_manifest_metadata, pretty_json
    copy_manifest_metadata(manifest, common)
    directory.mkdir(parents=True, exist_ok=True)
    (directory / (FILE + ".gz")).write_bytes(archive)
    (directory / FILE).write_bytes(raw)
    shutil.copyfile(source / INFO, directory / INFO)
    (directory / "manifest.json").write_text(pretty_json(manifest, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    write_license_files(directory, manifest)
    from scripts.distribution_parts import write_parts, validate_parts
    write_parts(directory, original, supplements, manifest)
    validate_parts(directory, manifest, points)
    return tag, manifest


# 全国の山頂と同じ PMTiles から抽出し、標高を補った注記を再利用する。
ANNOTATION_SHA256 = "ae718134d2a0e4b88153fbc243be67b5a99a0f2d7aa88df95180319f8256f545"
VECTOR_SHA256 = "e8e84ba5ae6f565f3bed4d30191189d77e3cbd32b38236eb4e8f3f6e61e39ee7"


def reference_annotations(path, snapshot):
    from all_points_io import file_hash, read_points
    if snapshot["sourceSnapshot"]["vector"]["files"][0]["sha256"] != VECTOR_SHA256:
        raise ValueError("山頂の PMTiles が変わりました。同じ版から参考用の注記を生成し直してください")
    if file_hash(path) != ANNOTATION_SHA256:
        raise ValueError("全国注記の SHA-256 が一致しません")
    yield from read_points(path)


def prepare_reference(directory, annotations):
    import reference_points
    snapshot_info = json.loads((directory / INFO).read_bytes())
    return reference_points.build(directory, reference_annotations(annotations, snapshot_info))


def create_draft(version, directory, source=DATA, *, channel, annotations=None):
    if os.environ.get("GITHUB_REF") != "refs/heads/main":
        raise ValueError("下書き Release の作成は main ブランチ限定です")
    import reference_points
    if annotations is None:
        raise ValueError("参考用データの生成には全国注記が必要です")
    tag, manifest = prepare(version, directory, channel, source)
    reference = prepare_reference(directory, annotations)
    extra = reference_points.filenames("gsi-peaks")
    reference_note = reference_points.note(reference)
    notes = directory / "notes.md"
    notes.write_text("コミット済みの国土地理院の地点 JSON を配布します。\n\n"
                     + f"- 地点数: {manifest['metadata']['pointCount']}\n- SHA-256: `{manifest['sha256']}`\n"
                     + f"- 入力コミット: `{os.environ['GITHUB_SHA']}`\n"
                     + reference_note + "\n## 出典\n\n"
                     + "".join(f"- {key}: {value.get('attribution','')} / {value.get('license','')}\n" for key,value in metadata_maps(manifest["metadata"])["sources"].items())
                     + f"\n{release_data.TEMPORARY_DRAFT_MARKER}\n", encoding="utf-8", newline="\n")
    from scripts.distribution_parts import filenames
    from distribution_license import LICENSE_FILE
    names = (FILE, FILE + ".gz", "manifest.json", INFO, LICENSE_FILE, *filenames("gsi-peaks"), *extra)
    _, url = release_data.create_verified_release(tag, directory, names, notes, tag, channel, publish=False)
    release_data.append_summary(f"\n## 国土地理院の山頂\n\n{manifest['metadata']['pointCount']:,} 地点を下書き Release に保存しました。\n\n"
                                f"- [下書き Release を開く]({url})\n"
                                f"- タグ: `{tag}`\n"
                                "- 内容を確認してから「共通：Draft-release を試用公開」を実行してください。\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("snapshot", "prepare", "draft"))
    parser.add_argument("--source", type=Path)
    parser.add_argument("--directory", type=Path, default=ROOT / "build/gsi-release")
    parser.add_argument("--version")
    parser.add_argument("--annotations", type=Path, help="標高補完済みの全国注記を含む gzip")
    parser.add_argument("--channel", choices=("stable", "dev"))
    args = parser.parse_args()
    if args.command == "snapshot":
        if args.source is None:
            parser.error("snapshot には --source が必要です")
        snapshot(args.source)
    else:
        if args.version is None:
            parser.error("--version が必要です")
        if args.annotations is None and args.command == "draft":
            parser.error("下書きには --annotations が必要です")
        source = args.source or DATA
        if args.command == "draft":
            if args.channel is None:
                parser.error("draft には --channel が必要です")
            create_draft(args.version, args.directory, source, channel=args.channel, annotations=args.annotations)
        else:
            prepare(args.version, args.directory, args.channel or "dev", source)
            if args.annotations:
                prepare_reference(args.directory, args.annotations)


if __name__ == "__main__":
    main()
