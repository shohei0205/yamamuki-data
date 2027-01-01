"""山域の原本を検査し、配布用の地点 JSON を作る。"""

import argparse
from collections import defaultdict
import json
from pathlib import Path
from urllib.parse import urlsplit

from shapely.geometry import Point, shape

from release_tools import landmark_release

DATASET = "mountain-areas"
ROOT = Path(__file__).resolve().parents[1]
DATA = ROOT / "mountain-areas.json"


def validate(body):
    landmark_release.validator(DATASET).validate(body)
    points = body["points"]
    if body["metadata"]["pointCount"] != len(points):
        raise ValueError("山域の件数が一致しません")
    parents = {}
    shapes = {}
    siblings = defaultdict(list)
    for point in points:
        key = point["id"]
        if key in parents:
            raise ValueError(f"山域 ID が重複しています: {key}")
        parents[key] = point["parentId"]
        boundary = point["boundary"]
        polygons = boundary["coordinates"]
        if boundary["type"] == "Polygon":
            polygons = [polygons]
        # shape は開いたリングを自動で閉じるので変換前に調べる。
        if any(ring[0] != ring[-1] for polygon in polygons for ring in polygon):
            raise ValueError(f"境界が閉じていません: {key}")
        region = shape(boundary)
        if not region.is_valid or region.is_empty:
            raise ValueError(f"境界が不正です: {key}")
        if not region.contains(Point(point["longitude"], point["latitude"])):
            raise ValueError(f"表示位置が山域の内側にありません: {key}")
        shapes[key] = region

    checked = set()
    for key in parents:
        path = set()
        current = key
        while current is not None and current not in checked:
            if current not in parents:
                raise ValueError(f"親山域がありません: {current}")
            if current in path:
                raise ValueError(f"親山域の参照が循環しています: {current}")
            path.add(current)
            current = parents[current]
        checked.update(path)

    for key, parent in parents.items():
        region = shapes[key]
        if parent is not None and not shapes[parent].covers(region):
            raise ValueError(f"親山域からはみ出しています: {key}")
        for other in siblings[parent]:
            # 境界だけを共有する場合は許す。包含関係も重複として扱う。
            if region.relate_pattern(shapes[other], "T********"):
                raise ValueError(f"同じ親の山域が重なっています: {key}, {other}")
        siblings[parent].append(key)


def check_references(body, peaks):
    """境界の作成時に選んだ山頂が、編集後も山域の内側にあることを確認する。"""
    for area in body["points"]:
        key = area["id"]
        source = area.get("provenance") or {}
        revision = source.get("revisionId")
        if (not (area.get("wikipediaUrl") or "").startswith("https://ja.wikipedia.org/wiki/")
                or type(revision) is not int or revision <= 0):
            raise ValueError(f"Wikipedia の記事または版番号がありません: {key}")
        refs = source.get("referencePeakIds")
        if not isinstance(refs, list) or len(refs) != len(set(refs)):
            raise ValueError(f"基準山頂の一覧が不正です: {key}")
        boundary = shape(area["boundary"])
        urls = source.get("localSourceUrls")
        if urls is not None and (not isinstance(urls, list) or not urls or any(
                not isinstance(url, str) or urlsplit(url).scheme != "https" or not urlsplit(url).hostname
                for url in urls)):
            raise ValueError(f"地元の資料の URL が不正です: {key}")
        # 山頂原本に該当する点がない尾根は、手で引いた境界と標高タイルの基準点を検査する。
        anchors = source.get("terrainAnchors")
        if not refs or anchors is not None:
            if (refs or not urls or "radiusKm" in source
                    or not isinstance(anchors, list) or len(anchors) < 2):
                raise ValueError(f"手描きの山域には出典と複数の地形の基準点が必要です: {key}")
            locations = set()
            for anchor in anchors:
                if not isinstance(anchor, dict):
                    raise ValueError(f"地形の基準点が不正です: {key}")
                x, y = anchor.get("longitude"), anchor.get("latitude")
                if (type(x) not in (int, float) or type(y) not in (int, float)
                        or not (-180 <= x <= 180 and -90 <= y <= 90)
                        or not boundary.contains(Point(x, y))):
                    raise ValueError(f"地形の基準点が山域の内側にありません: {key}")
                locations.add((x, y))
            if len(locations) != len(anchors):
                raise ValueError(f"地形の基準点が重複しています: {key}")
        for ref in refs:
            if ref not in peaks:
                raise ValueError(f"基準山頂が見つかりません: {key}, {ref}")
            peak = peaks[ref]
            if not boundary.contains(Point(peak["longitude"], peak["latitude"])):
                raise ValueError(f"基準山頂が山域の内側にありません: {key}, {ref} {peak['name']}")


def prepare(version, directory):
    body = json.loads(DATA.read_bytes())
    validate(body)
    peaks = json.loads((ROOT.parent / "gsi-peaks/gsi-peaks-source.json").read_bytes())
    check_references(body, {peak["id"]: peak for peak in peaks["points"]})
    return landmark_release.prepare(version, directory, DATASET, "山域", body)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("prepare", "draft"))
    parser.add_argument("--version", required=True)
    parser.add_argument("--directory", type=Path, default=ROOT / "dist")
    args = parser.parse_args()
    if args.command == "draft":
        landmark_release.create_draft(
            args.version, args.directory, prepare, "地図表示用の山域名と親子関係、暫定の境界を収録しています。")
    else:
        prepare(args.version, args.directory)


if __name__ == "__main__":
    main()
