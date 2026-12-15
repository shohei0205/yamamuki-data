"""山頂版と同じ山を含む参考用の地点データを作り、Release の添付を検証する。"""

from datetime import datetime, timezone
from itertools import chain
import json
from pathlib import Path
import tempfile

from all_points_io import file_hash, read_points, write_points
from document_metadata import metadata_maps, pretty_json


def filenames(dataset):
    if dataset not in ("osm-peaks", "gsi-peaks"):
        return ()
    stem = dataset.removesuffix("-peaks") + "-all-points"
    return stem + ".json.gz", stem + "-manifest.json"


def manifest_fields(main, archive):
    fields = {key: main[key] for key in ("schemaFormat", "schemaVersion", "dataSchemaFormat",
                                         "dataSchemaVersion", "version", "licenseUrl")}
    fields.update(name=main["name"] + "とその他の地点（参考用）", fileName=archive,
                  downloadUrl=main["downloadUrl"].rsplit("/", 1)[0] + "/" + archive)
    return fields


def build(directory, annotations):
    """山頂は補足済みの配布ファイルから引き継ぎ、除外した地点を復活させない。"""
    directory = Path(directory)
    main = json.loads((directory / "manifest.json").read_bytes())
    dataset = main["fileName"].removesuffix(".json.gz")
    archive, sidecar = filenames(dataset)
    peaks = list(read_points(directory / main["fileName"]))
    reserved = {p["id"] for p in read_points(directory / (dataset + "-source.json.gz"))}
    reserved.update(p["id"] for p in peaks)
    extra = (p for p in annotations if p["type"] != "peak" and p["id"] not in reserved)
    info = metadata_maps(main["metadata"])
    tags = info.pop("tags", {})
    with tempfile.TemporaryDirectory(dir=directory) as work:
        report = write_points(chain(peaks, extra), work, archive.removesuffix(".json.gz"), tags, info)
        if report["pointCount"] <= len(peaks):
            raise ValueError("参考用データに山頂以外の地点がありません")
        (Path(work) / archive).replace(directory / archive)
    manifest = manifest_fields(main, archive)
    manifest.update(dataTimestamp=datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z"),
                    sha256=file_hash(directory / archive), sizeBytes=report["gzipSizeBytes"],
                    uncompressedSizeBytes=report["sizeBytes"],
                    metadata={**main["metadata"], "pointCount": report["pointCount"]})
    (directory / sidecar).write_text(pretty_json(manifest, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"参考用 {archive}: {report['pointCount']:,} 地点、{report['gzipSizeBytes']:,} バイト")
    return validate(directory, main, peaks)


def note(manifest):
    return (f"\n- 参考用: `{manifest['fileName']}`（山頂以外を含む {manifest['metadata']['pointCount']:,} 地点）\n"
            f"- 参考用 SHA-256: `{manifest['sha256']}`\n")


def select(dataset, names):
    pair = filenames(dataset)
    if not set(pair).intersection(names):
        return ()
    if not set(pair).issubset(names):
        raise ValueError("参考用の地点 JSON と manifest がそろっていません")
    return pair


def validate(directory, main, peaks):
    directory = Path(directory)
    dataset = main["fileName"].removesuffix(".json.gz")
    archive, sidecar = filenames(dataset)
    manifest = json.loads((directory / sidecar).read_bytes())
    path = directory / archive
    expected = manifest_fields(main, archive)
    expected.update(sha256=file_hash(path), sizeBytes=path.stat().st_size)
    if any(manifest.get(k) != v for k, v in expected.items()):
        raise ValueError("参考用データの manifest と Release が一致しません")
    datetime.strptime(manifest["dataTimestamp"], "%Y-%m-%dT%H:%M:%SZ")
    size = manifest["uncompressedSizeBytes"]
    if type(size) is not int or size <= 0:
        raise ValueError("参考用データのサイズが不正です")
    excluded = {p["id"] for p in read_points(directory / (dataset + "-source.json.gz"))}
    rows = {p["id"]: p for p in peaks}
    excluded.difference_update(rows)
    info, seen = {}, set()
    for point in read_points(path, metadata=info, expected_size=size):
        key = point["id"]
        if key in seen or key in excluded:
            raise ValueError("参考用データに重複または除外した地点があります")
        seen.add(key)
        if key in rows:
            if rows.pop(key) != point:
                raise ValueError("参考用データと山頂版の地点が一致しません")
        elif point.get("type") == "peak":
            raise ValueError("参考用データだけに山頂があります")
    if rows or len(seen) <= len(peaks):
        raise ValueError("参考用データに山頂または注記が不足しています")
    metadata = {**main["metadata"], "pointCount": len(seen)}
    info.pop("schemaVersion", None)
    if manifest["metadata"] != metadata or info != {"tags": {}, **metadata_maps(metadata)}:
        raise ValueError("参考用データの metadata が一致しません")
    return manifest


def verify_note(release, directory, dataset):
    body = release.get("body") or ""
    if "- 参考用 SHA-256:" in body:
        pair = filenames(dataset)
        if not pair or not (directory / pair[1]).is_file():
            raise ValueError("生成時の参考用データがありません")
        manifest = json.loads((directory / pair[1]).read_bytes())
        if note(manifest).strip() not in body:
            raise ValueError("参考用データが生成時と一致しません")
