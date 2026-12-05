"""osmium で抽出した山頂ノードを、全国版の配布ファイルにする。"""

import argparse
import os
from datetime import datetime, timezone
import gzip
import hashlib
import json
import logging
import math
from pathlib import Path
import re
import subprocess
import tempfile
import time
from urllib.parse import quote
import xml.etree.ElementTree as ET


if __package__:
    from scripts.distribution_parts import write_parts
    from scripts.point_document import document, source_entries, point_document_json
    from scripts.release_channels import download_url
    from scripts.graphics import validate_graphics
    from scripts.point_tags import validate_tags, validate_alias_readings, validate_tag_metadata
    from scripts.source_regions import SOURCES, SOURCE_NAMES, REGIONS, in_source_region, region_for
    from scripts.tag_json import apply_tag_jsons
    from scripts.supplements import DEFAULT_SUPPLEMENTS, read_supplements, apply_supplements, validate_supplement_sources
else:
    from distribution_parts import write_parts
    from point_document import document, source_entries, point_document_json
    from release_channels import download_url
    from graphics import validate_graphics
    from point_tags import validate_tags, validate_alias_readings, validate_tag_metadata
    from source_regions import SOURCES, SOURCE_NAMES, REGIONS, in_source_region, region_for
    from tag_json import apply_tag_jsons
    from supplements import DEFAULT_SUPPLEMENTS, read_supplements, apply_supplements, validate_supplement_sources


from json_format import pretty_json

SOURCE_URL = "https://download.geofabrik.de/asia/japan-latest.osm.pbf"
FILE_NAME = "osm-peaks.json.gz"
MAX_SIZE_BYTES = 5_000_000


def read_aliases(tags, name):
    """日本語別名を先に並べ、空欄・表示名と同じ名前・重複を除く。"""
    aliases = []
    for key in ("alt_name:ja", "alt_name"):
        for value in tags.get(key, "").split(";"):
            value = value.strip()
            if value and value != name and value not in aliases:
                aliases.append(value)
    return aliases


def wikipedia_url(raw):
    """OSM の「言語:記事名」を、記事内の節にも対応した HTTPS URL にする。"""
    language, separator, title = (raw or "").strip().partition(":")
    if not separator or not re.fullmatch(r"[a-z]{2,3}(?:-[a-z0-9]+)*", language):
        return None
    page, fragment_separator, fragment = title.strip().partition("#")
    if not page.strip():
        return None
    url = f"https://{language}.wikipedia.org/wiki/{quote(page.strip().replace(' ', '_'), safe='')}"
    if fragment_separator and fragment:
        url += "#" + quote(fragment.replace(" ", "_"), safe="")
    return url


def wikidata_url(raw):
    identifier = (raw or "").strip()
    return f"https://www.wikidata.org/wiki/{identifier}" if re.fullmatch(r"Q[1-9][0-9]*", identifier) else None


def parse_elevation(raw):
    """アプリと同様に、標高の単位と区切りを読み取る。"""
    first = (raw or "").split(";")[0].strip().lower()
    match = re.fullmatch(r"(-?[\d,]*\.?\d+)\s*(m|meters?|metres?|ft|feet|')?", first)
    if not match:
        return None
    value = float(match[1].replace(",", ""))
    if match[2] in ("ft", "feet", "'"):
        value *= 0.3048
    return value if math.isfinite(value) else None


def read_mountains(path, *, source=None, allow_empty=False, revisions=None):
    logging.info("抽出したノードを読み取っています: %s", path)
    mountains = {}
    latest_timestamp = None
    context = ET.iterparse(path, events=("start", "end"))
    _, root = next(context)
    if root.tag != "osm":
        raise ValueError("OSM XML ではありません")
    for event, node in context:
        if event != "end" or node.tag not in ("node", "way", "relation"):
            continue
        if node.tag == "node":
            tags = {tag.attrib["k"]: tag.attrib["v"] for tag in node.findall("tag")}
            japanese_name = tags.get("name:ja", "").strip()
            name = japanese_name if source not in (None, "japan") else japanese_name or tags.get("name", "").strip()
            if tags.get("natural") in ("peak", "volcano") and name:
                osm_id = int(node.attrib["id"])
                lat, lon = float(node.attrib["lat"]), float(node.attrib["lon"])
                if source is not None and not in_source_region(source, lat, lon):
                    root.clear()
                    continue
                if osm_id <= 0 or not (-90 <= lat <= 90 and -180 <= lon <= 180):
                    raise ValueError(f"ノード {osm_id} の ID または座標が不正です")
                if osm_id in mountains:
                    raise ValueError(f"ノード {osm_id} が重複しています")
                timestamp = node.attrib.get("timestamp")
                if not timestamp:
                    raise ValueError(f"ノード {osm_id} の最終編集日時がありません")
                timestamp = normalize_timestamp(timestamp)
                if revisions is not None:
                    revisions[osm_id] = (int(node.attrib.get("version", "0")), timestamp)
                latest_timestamp = max(latest_timestamp or timestamp, timestamp)
                elevation = parse_elevation(tags.get("ele"))
                mountains[osm_id] = {
                    "id": f"osm:{osm_id}",
                    "type": "peak",
                    "name": name,
                    "latitude": lat,
                    "longitude": lon,
                    "elevationM": elevation,
                    "provenance": {"dataSource": "osm", "classification": "natural=" + tags["natural"],
                                   **({"elevationSource": "osm"} if elevation is not None else {})},
                    "nameReading": tags.get("name:ja-Hira", "").strip() or None,
                    "aliases": read_aliases(tags, name),
                    "wikipediaUrl": wikipedia_url(tags.get("wikipedia")),
                    "wikidataUrl": wikidata_url(tags.get("wikidata")),
                }
                if len(mountains) % 5000 == 0:
                    logging.info("名前付きの山頂を %s 件読み取りました", format(len(mountains), ","))
        root.clear()
    if not mountains and not allow_empty:
        raise ValueError("配布できる山頂がありません")
    logging.info("読み取り完了: %s 件", format(len(mountains), ","))
    logging.info("収録する山頂の最新編集日時: %s", latest_timestamp)
    return [mountains[key] for key in sorted(mountains)], latest_timestamp


def normalize_timestamp(value):
    stamp = datetime.fromisoformat(value.strip().replace("Z", "+00:00"))
    if stamp.tzinfo is None:
        raise ValueError("元データの日付にタイムゾーンがありません")
    return stamp.astimezone(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")


def write_distribution(mountains, output_dir, version, source_timestamp, latest_mountain_timestamp, *, source_url=SOURCE_URL, channel="stable", source_pbfs=None, supplement_sources=None, tag_metadata=None, coverage=None):
    if tag_metadata is not None:
        validate_tag_metadata(tag_metadata)
    if supplement_sources is not None:
        validate_supplement_sources(supplement_sources)
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*", version):
        raise ValueError("版は英数字・ピリオド・ハイフン・下線で指定してください")
    target_url = download_url(version, channel)
    source_timestamp = normalize_timestamp(source_timestamp)
    latest_mountain_timestamp = normalize_timestamp(latest_mountain_timestamp)
    if latest_mountain_timestamp > source_timestamp:
        raise ValueError("山頂の最終編集日時が元データの基準日時より新しくなっています")
    validate_tags(mountains)
    validate_alias_readings(mountains)
    validate_graphics(mountains)
    logging.info("%s 件を JSON に変換しています", format(len(mountains), ","))
    sources = source_entries(SOURCE_NAMES["japan"], source_url, "ODbL-1.0", "© OpenStreetMap contributors",
                             latestTimestamp=latest_mountain_timestamp)
    for info in source_pbfs or []:
        if info["url"] == source_url:
            continue
        region = next(region for region, prefix in SOURCES.items() if info["url"].startswith(prefix + "-"))
        sources = source_entries(SOURCE_NAMES[region], info["url"], "ODbL-1.0",
                                 "© OpenStreetMap contributors", sources)
    for name, entry in (supplement_sources or {}).items():
        if name in sources and sources[name] != entry:
            raise ValueError("元データと補足の出典 ID が競合しています: " + name)
        sources[name] = dict(entry)
    from distribution_license import authors, license_url, write_license_files
    raw = point_document_json(document(mountains, tag_metadata, sources=sources, authors=authors(), coverage={"regions":["JP"]} if coverage is None else coverage, language="ja")).encode("utf-8")
    # ファイル名と生成時刻をヘッダーに含めず、同じ内容の圧縮結果をそろえる。
    output_dir = Path(output_dir)
    output_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output_dir) as temporary:
        archive = Path(temporary) / FILE_NAME
        logging.info("gzip 圧縮を開始します（圧縮前 %s バイト）", format(len(raw), ","))
        with archive.open("wb") as stream:
            with gzip.GzipFile(filename="", mode="wb", fileobj=stream, mtime=0) as compressed:
                compressed.write(raw)
        size = archive.stat().st_size
        logging.info("gzip 圧縮完了: %s バイト", format(size, ","))
        if size > MAX_SIZE_BYTES:
            raise ValueError(f"圧縮後のサイズが {MAX_SIZE_BYTES} バイトを超えました。分割を検討してください")
        logging.info("SHA-256 を計算し、manifest を作成しています")
        manifest = {
            "schemaVersion": 6,
            "dataSchemaVersion": 6,
            "name": "山頂",
            "version": version,
            "fileName": FILE_NAME,
            "downloadUrl": target_url,
            "sha256": hashlib.sha256(archive.read_bytes()).hexdigest(),
            "sizeBytes": size,
            "uncompressedSizeBytes": len(raw),
            "pointCount": len(mountains),
            "dataTimestamp": datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z"),
            "sources": sources,
            "licenseUrl": license_url(target_url),
        }
        if source_pbfs is not None:
            manifest["sourcePbfs"] = source_pbfs
        if tag_metadata:
            manifest["tags"]=tag_metadata
        from document_metadata import copy_manifest_metadata
        copy_manifest_metadata(manifest, json.loads(raw)["metadata"])
        manifest_path = Path(temporary) / "manifest.json"
        manifest_path.write_text(pretty_json(manifest, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
        license_names = write_license_files(temporary, manifest, odbl=True)
        archive.replace(output_dir / FILE_NAME)
        for name in license_names:
            (Path(temporary) / name).replace(output_dir / name)
        manifest_path.replace(output_dir / "manifest.json")
    logging.info("配布ファイルの保存完了: %s", output_dir)
    return manifest


def verified_source_url(pbf, region="japan"):
    """保存済みの取得記録と PBF が一致することを確かめる。"""
    pbf = Path(pbf)
    path = Path(str(pbf) + ".source.json")
    if not path.exists():
        raise ValueError(f"取得記録がありません。download_source.py で取得してください: {path}")
    source = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(source, dict):
        raise ValueError("取得記録がオブジェクトではありません")
    url = source.get("url")
    if not isinstance(url, str) or not re.fullmatch(re.escape(SOURCES[region]) + r"-[0-9]{6}\.osm\.pbf", url):
        raise ValueError("取得記録の URL が指定地域の日付付き PBF ではありません")
    if type(source.get("sizeBytes")) is not int or pbf.stat().st_size != source["sizeBytes"]:
        raise ValueError("取得記録と PBF のサイズが一致しません")
    with pbf.open("rb") as stream:
        if hashlib.file_digest(stream, "md5").hexdigest() != source.get("md5"):
            raise ValueError("取得記録と PBF の MD5 が一致しません")
    logging.info("取得記録と PBF の照合完了: %s", url)
    return url


def build(pbf, output_dir, version, *, channel="stable", additional_pbfs=None, tags_directory=None, supplements_path=DEFAULT_SUPPLEMENTS, coverage=None):
    if coverage is not None:
        from coverage_metadata import validate_coverage
        validate_coverage(coverage)
    started = time.monotonic()
    source_url = verified_source_url(pbf)
    inputs = {"japan": Path(pbf)}
    if additional_pbfs is not None:
        if set(additional_pbfs) != set(SOURCES) - {"japan"}:
            raise ValueError("ロシア極東の PBF を指定してください")
        inputs.update(additional_pbfs)
    boundary_record = None
    if coverage is None:
        if __package__:
            from .source_coverage import generated_coverage
        else:
            from source_coverage import generated_coverage
        coverage, boundary_record = generated_coverage(pbf, additional=additional_pbfs is not None)
    merged, revisions, source_pbfs = {}, {}, []
    with tempfile.TemporaryDirectory() as temporary:
        for region, input_pbf in inputs.items():
            url = source_url if region == "japan" else verified_source_url(input_pbf, region)
            timestamp = normalize_timestamp(subprocess.check_output(
                ["osmium", "fileinfo", "-g", "header.option.osmosis_replication_timestamp", str(input_pbf)],
                text=True,
            ).strip())
            extracted = Path(temporary) / f"{region}.osm"
            subprocess.run(
                ["osmium", "tags-filter", str(input_pbf), "n/natural=peak,volcano",
                 "--omit-referenced", "--progress", "-o", str(extracted)], check=True,
            )
            node_revisions = {}
            rows, latest = read_mountains(extracted, source=None if region == "japan" else region,
                                         allow_empty=region != "japan", revisions=node_revisions)
            if latest is not None and latest > timestamp:
                raise ValueError(f"{region} の山頂の編集日時が PBF の基準日時より新しくなっています")
            info = (json.loads(Path(str(input_pbf) + ".source.json").read_text(encoding="utf-8"))
                    if additional_pbfs is not None else {"url": url})
            source_pbfs.append({**info, "sourceTimestamp": timestamp})
            logging.info("取得元 %s: %s、基準日時 %s、対象山頂 %s 件", region, url, timestamp, len(rows))
            for row in rows:
                key = int(row["id"].removeprefix("osm:"))
                revision = node_revisions[key]
                if key in merged and revision == revisions[key] and row != merged[key]:
                    raise ValueError(f"同じ版のノード {key} の内容が取得元によって異なります")
                if key not in merged or revision > revisions[key]:
                    merged[key], revisions[key] = row, revision
        mountains = [merged[key] for key in sorted(merged)]
        latest_timestamp = max(revision[1] for revision in revisions.values())
        timestamp = max(info["sourceTimestamp"] for info in source_pbfs)
        if additional_pbfs is not None:
            for region in REGIONS:
                count = sum(region_for(row["latitude"], row["longitude"]) == region for row in mountains)
                logging.info("追加範囲 %s: %s 件", region["name"], count)
                if region["id"] in ("kunashiri", "etorofu") and count == 0:
                    raise ValueError(f"{region['name']} の名前付き山頂が 0 件です")
        # 画像も元データに含め、補足適用前の値を別添付として保存する。
        supplements = read_supplements(supplements_path) if tags_directory is None else None
        if supplements is not None:
            supplement_sources = supplements.get("sources", {})
        else:
            supplement_sources = {row.get("name", row.get("tag")): {key: value for key, value in row.items() if key not in ("name", "tag")}
                                  for row in apply_tag_jsons(mountains, tags_directory)}
        from coverage_geometry import check_points
        if "geometry" in coverage:
            check_points(coverage["geometry"], mountains)
        original = mountains
        if supplements is not None:
            mountains = apply_supplements(original, supplements)
            if "geometry" in coverage:
                check_points(coverage["geometry"], mountains)
        manifest = write_distribution(mountains, output_dir, version, timestamp, latest_timestamp, source_url=source_url, channel=channel, supplement_sources=supplement_sources, tag_metadata=supplements.get("tags") if supplements is not None else None, source_pbfs=source_pbfs if additional_pbfs is not None else None, coverage=coverage)
        if supplements is not None:
            write_parts(output_dir, original, supplements, manifest)
        if boundary_record is not None:
            manifest["coverageSource"] = {"kind":"geofabrik-poly", **boundary_record,
                "additionalRegions":REGIONS if additional_pbfs is not None else []}
            (Path(output_dir) / "manifest.json").write_text(pretty_json(manifest, ensure_ascii=False)+"\n",encoding="utf-8",newline="\n")
    logging.info("全国データの生成完了（経過 %.1f 秒）", time.monotonic() - started)
    return manifest


def main():
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(message)s", datefmt="%H:%M:%S")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pbf", type=Path)
    parser.add_argument("--output-dir", type=Path, default=Path("dist"))
    parser.add_argument("--version", required=True)
    parser.add_argument("--channel", choices=("stable", "dev"), default=os.environ.get("RELEASE_CHANNEL", "stable"))
    parser.add_argument("--far-eastern-pbf", type=Path, default=Path("build/far-eastern-fed-district.osm.pbf"))
    parser.add_argument("--coverage", type=Path, help="対象範囲を記載した coverage object の JSON")
    parser.add_argument("--supplements", type=Path, default=DEFAULT_SUPPLEMENTS)
    args = parser.parse_args()
    coverage = json.loads(args.coverage.read_text(encoding="utf-8")) if args.coverage else None
    if args.coverage:
        from coverage_metadata import validate_coverage
        validate_coverage(coverage)
    manifest = build(args.pbf, args.output_dir, args.version, channel=args.channel, supplements_path=args.supplements, additional_pbfs={"far-eastern-fed-district": args.far_eastern_pbf}, coverage=coverage)
    print(pretty_json(manifest, ensure_ascii=False))


if __name__ == "__main__":
    main()
