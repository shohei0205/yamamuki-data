"""原本の基準山頂を使って山域の境界案を作る。手直しした原本は上書きしない。"""

import argparse
import json
import math
import re
from collections import defaultdict
from pathlib import Path

from shapely import MultiPoint, Point
from shapely import orient_polygons, union_all, voronoi_polygons
from shapely.affinity import scale
from shapely.geometry import Polygon, mapping, shape

ROOT = Path(__file__).resolve().parents[1]
PEAKS = ROOT.parent / "gsi-peaks/gsi-peaks-source.json"


def project(geometry, reverse=False):
    # 日本の中緯度での概算距離（km）。地図表示用の境界案だけに使う。
    return scale(geometry, 1 / 90 if reverse else 90, 1 / 111 if reverse else 111, origin=(0, 0))


def elevation(tiles, x, y):
    """ズーム 14 の国土地理院 DEM10B から標高を 1 点読む。"""
    from PIL import Image

    size = 256 * 2**14
    u = int((1 + x / 90 / 180) * size / 2)
    v = int((1 - math.asinh(math.tan(math.radians(y / 111))) / math.pi) * size / 2)
    tile = tiles / str(u // 256) / f"{v // 256}.png"
    if not tile.exists():
        return None
    with Image.open(tile) as image:
        if image.size != (256, 256):
            raise ValueError(f"標高タイルの大きさが不正です: {tile}")
        rgb = image.convert("RGB").getpixel((u % 256, v % 256))
    cm = int.from_bytes(bytes(rgb), "big", signed=True)
    return None if cm == -(2**23) else cm / 100


def extent(center, radius, height, sample):
    # 基準山頂の周囲を 16 方向に調べ、低地へ下る方向の半径を最大 35% 縮める。
    ring = []
    for i in range(16):
        angle = math.tau * i / 16
        dx, dy = radius * math.cos(angle), radius * math.sin(angle)
        z = sample(center.x + dx, center.y + dy)
        factor = 1 if z is None or not height else 0.65 + 0.35 * min(1, max(0, z / height))
        ring.append((center.x + dx * factor, center.y + dy * factor))
    return Polygon(ring)


def build(body, peaks, sample):
    children = defaultdict(list)
    anchors = {}
    by_id = {p["id"]: p for p in body["points"]}
    for key, area in by_id.items():
        children[area["parentId"]].append(key)
        anchors[key] = set(area["provenance"]["referencePeakIds"])

    # 子の山頂も親の形に反映する。
    for key in by_id:
        parent = by_id[key]["parentId"]
        while parent:
            anchors[parent].update(anchors[key])
            parent = by_id[parent]["parentId"]

    def partition(parent, limit):
        fixed = {}
        sites = {}
        for key in children[parent]:
            area = by_id[key]
            if "radiusKm" not in area["provenance"]:
                fixed[key] = project(shape(area["boundary"]))
                continue
            for ref in sorted(anchors[key]):
                if ref in sites:
                    raise ValueError(f"兄弟の基準山頂が重複しています: {ref}")
                sites[ref] = key
        pieces = defaultdict(list)
        buffers = defaultdict(list)
        if sites:
            coords = [project(Point(peaks[i]["longitude"], peaks[i]["latitude"])) for i in sites]
            # 近隣の山域の基準山頂に近い部分を除く。同じ山域内では境界を消す。
            cells = voronoi_polygons(MultiPoint(coords), extend_to=MultiPoint(coords).envelope.buffer(30),
                                     ordered=True).geoms
            for ref, center, cell in zip(sites, coords, cells, strict=True):
                key = sites[ref]
                radius = by_id[key]["provenance"]["radiusKm"]
                pieces[key].append(cell)
                buffers[key].append(extent(center, radius, peaks[ref].get('elevationM'), sample))
        reserved = union_all(list(fixed.values()))
        for key in children[parent]:
            area = by_id[key]
            if key in fixed:
                region = fixed[key]
            else:
                outline = union_all(buffers[key])
                # 隣接する山頂間の小さなくぼみをならし、島をまたぐような大きな空白は残す。
                gap = area["provenance"]["radiusKm"]
                outline = outline.buffer(gap, quad_segs=3).buffer(-gap, quad_segs=3)
                # 交差の計算前に輪郭を 50 m の許容差で簡略化する。
                region = outline.simplify(0.05).intersection(union_all(pieces[key])).difference(reserved)
                if limit is not None:
                    region = region.intersection(limit)
                # 丸めによるはみ出しを避けるため、境界案を 1 m 内側に寄せる。
                region = region.buffer(-0.001, quad_segs=1)
                if region.is_empty:
                    raise ValueError(f"空の山域です: {key}")
                # 面積の大きい部分の中心に近い山頂を優先する。
                main = max(region.geoms, key=lambda g: g.area) if region.geom_type == "MultiPolygon" else region
                center = main.centroid
                choices = (peaks[i] for i in sorted(anchors[key]))
                label = min(choices, key=lambda p: center.distance(project(Point(p["longitude"], p["latitude"])))
                            - min(p.get("elevationM") or 0, 4000) / 1000)
                area["longitude"] = round(label["longitude"], 6)
                area["latitude"] = round(label["latitude"], 6)
                if "fieldSources" in area["provenance"]:
                    area["provenance"]["fieldSources"]["labelPosition"]["peakId"] = label["id"]
                area["boundary"] = mapping(orient_polygons(project(region, reverse=True)))
            if children[key]:
                partition(key, region)

    partition(None, None)
    return json.loads(json.dumps(body), parse_float=lambda value: round(float(value), 6))


def format_body(body):
    """座標の組を 1 行に収め、原本との差分を確認しやすくする。"""
    text = json.dumps(body, ensure_ascii=False, indent=2)
    return re.sub(r"\[\s+(-?[\d.]+),\s+(-?[\d.]+)\s+\]", r"[\1, \2]", text) + "\n"


def main():
    from .release_mountain_areas import DATA, check_references, validate

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tiles", type=Path, help="DEM10B の 14 ディレクトリ")
    args = parser.parse_args()
    if not args.tiles.is_dir():
        parser.error("標高タイルのディレクトリが見つかりません")
    body = json.loads(DATA.read_bytes())
    validate(body)
    peaks = {p["id"]: p for p in json.loads(PEAKS.read_bytes())["points"]}
    total = missing = 0

    def sample(x, y):
        nonlocal total, missing
        total += 1
        value = elevation(args.tiles, x, y)
        if value is None:
            missing += 1
        return value

    result = build(body, peaks, sample)
    if total and missing == total:
        raise ValueError("標高を取得できませんでした。タイルの場所を確認してください")
    print(f"標高の欠損: {missing} / {total} 地点")
    validate(result)
    check_references(result, peaks)
    output = ROOT / "build/mountain-areas.json"
    output.parent.mkdir(exist_ok=True)
    output.write_text(format_body(result), encoding="utf-8", newline="\n")


if __name__ == "__main__":
    main()
