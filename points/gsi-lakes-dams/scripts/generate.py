"""国土地理院の最適化ベクトルタイルと標高タイルから湖面とダムの表示位置を求める。"""

import argparse
from collections import Counter, defaultdict
import gzip
import json
import math
from pathlib import Path

from mapbox_vector_tile.decoder import TileData
import numpy as np
from PIL import Image
from pmtiles.reader import MmapSource, Reader
import shapely as shp
from shapely.geometry import shape, mapping

ROOT = Path(__file__).resolve().parents[1]
ZOOM = 14
SIDE = 4096
WORLD = SIDE * 2**ZOOM
SOURCE = {
    "name": "国土地理院（最適化ベクトルタイル・標高タイル DEM10B）",
    "source": "https://maps.gsi.go.jp/development/ichiran.html",
    "license": "PDL-1.0 https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html",
    "attribution": "出典：国土地理院（最適化ベクトルタイル・標高タイル）を加工して作成",
    "changes": "注記と水域・ダムの面を照合し、湖面の標高と名称の表示範囲を推定した。",
}


def tile_xy(lon, lat):
    return (math.floor((lon + 180) / 360 * 2**ZOOM),
            math.floor((1 - math.asinh(math.tan(math.radians(lat))) / math.pi) / 2 * 2**ZOOM))


def lonlat(coords):
    lon = coords[:, 0] / WORLD * 360 - 180
    lat = np.degrees(np.arctan(np.sinh(math.pi * (1 - 2 * coords[:, 1] / WORLD))))
    return np.column_stack((lon, lat)).round(7)


def tiles(bounds):
    west, south, east, north = bounds
    left, top = tile_xy(west, north)
    right, bottom = tile_xy(east, south)
    for x in range(left, right + 1):
        for y in range(top, bottom + 1):
            yield x, y


def features(payload, x, y):
    # 等高線や建物は展開しない。座標はタイル間で共通の整数格子にそろえる。
    tile = TileData(gzip.decompress(payload) if payload.startswith(b"\x1f\x8b") else payload,
                    default_options={"y_coord_down": True})
    codes = {"Anno": (321, 521), "WA": (5200,), "WStrA": (5401,)}
    for i in reversed(range(len(tile.tile.layers))):
        if tile.tile.layers[i].name not in codes:
            del tile.tile.layers[i]
    extent = shp.box(x * SIDE, y * SIDE, (x + 1) * SIDE, (y + 1) * SIDE)
    for layer, data in tile.get_message().items():
        for item in data["features"]:
            props = item["properties"]
            code = props.get("vt_code")
            if code not in codes[layer]:
                continue
            geom = shp.transform(shape(item["geometry"]),
                                 lambda a: (a / data["extent"] + [x, y]) * SIDE)
            if layer == "Anno":
                if geom.geom_type == "Point" and extent.covers(geom):
                    yield code, props["vt_text"], geom
            else:
                for part in polygons(shp.make_valid(geom).intersection(extent)):
                    yield code, None, part


def polygons(geom):
    if geom.geom_type == "Polygon" and not geom.is_empty:
        yield geom
    elif hasattr(geom, "geoms"):
        for part in geom.geoms:
            yield from polygons(part)


def read_dem(path):
    with Image.open(path) as image:
        if image.size != (256, 256):
            raise ValueError(f"標高タイルの大きさが不正です: {path}")
        rgb = np.asarray(image.convert("RGB"), dtype=np.int32)
    cm = rgb @ np.array([65536, 256, 1], dtype=np.int32)
    # 符号付き 24 ビット。欠損値は -8388608 のままにしておく。
    return np.where(cm >= 2**23, cm - 2**24, cm)


NO_LEVEL = "水域内に同一標高の画素が足りません"


def estimate_level(dems, label, water):
    # 注記が陸上にある場合も、周辺の水域に入る画素だけを数える。
    counts = Counter()
    for (x, y), cm in dems.items():
        u = SIDE * x + np.arange(8, SIDE, 16)
        v = SIDE * y + np.arange(8, SIDE, 16)
        if min(abs(u - label.x)) > SIDE or min(abs(v - label.y)) > SIDE:
            continue
        nearby = (u - label.x)**2 + (v[:, None] - label.y)**2 < SIDE**2
        valid = nearby & (cm != -(2**23)) & shp.contains_xy(water, u, v[:, None])
        counts.update(cm[valid].tolist())
    if not counts or counts.most_common(1)[0][1] < 100:
        raise ValueError(NO_LEVEL)
    return counts.most_common(1)[0][0]


def level_mask(dems, level, tolerance_cm=75):
    # 4×4 画素ごとに湖面に近い場所を残し、岸のずれを約 30 m 許容する。
    spans = []
    for (x, y), cm in dems.items():
        near = (abs(cm - level) <= tolerance_cm).reshape(64, 4, 64, 4).any(axis=(1, 3))
        rows, cols = np.nonzero(np.diff(near, axis=1, prepend=False, append=False))
        for row, start, end in zip(rows[::2], cols[::2], cols[1::2]):
            top = y * SIDE + int(row) * 64
            spans.append(shp.box(x * SIDE + int(start) * 64, top,
                                 x * SIDE + int(end) * 64, top + 64))
    return shp.union_all(spans).buffer(64, quad_segs=2)


class LakeBoundaryError(ValueError):
    """湖がタイルの検索範囲に収まらない。"""


def lake_surface(water, dems, label, outlet=None, min_area=5000):
    level = estimate_level(dems, label, water)
    mask = level_mask(dems, level)
    shp.prepare(mask)
    nearby = shp.union_all([p.intersection(mask) for p in polygons(water) if p.area > min_area and mask.intersects(p)])
    # 霞ヶ浦と北浦のように同じ標高の幅広い川でつながる場合は、出口で分ける。
    if outlet:
        cut = shp.LineString([((lon + 180) / 360 * WORLD,
                               (1 - math.asinh(math.tan(math.radians(lat))) / math.pi) / 2 * WORLD)
                              for lon, lat in outlet])
        nearby = nearby.difference(cut.buffer(2))
    # 狭い水路でつながった別の湖や河川を切り離す。島の穴は残す。
    opened = nearby.buffer(-20, quad_segs=2).buffer(20, quad_segs=2).intersection(nearby)
    candidates = [p for p in polygons(opened) if p.distance(label) < SIDE / 2]
    if not candidates:
        raise ValueError("注記付近に湖面がありません")
    # 同じ水位の隣の湖が大きくても、注記が入る湖を優先する。
    lake = max(candidates, key=lambda p: (p.covers(label), p.area))
    west = min(x for x, y in dems) * SIDE
    north = min(y for x, y in dems) * SIDE
    east = (max(x for x, y in dems) + 1) * SIDE
    south = (max(y for x, y in dems) + 1) * SIDE
    if not shp.box(west + 1, north + 1, east - 1, south - 1).contains(lake):
        raise LakeBoundaryError("湖面が抽出範囲の端に達しました。範囲を広げてください")
    return lake, level / 100


def boundary_arcs(polygon, max_turn):
    # 折れ角の大きな角で側面を分ける。アーチ部分の緩い曲がりは残す。
    ring = np.asarray(polygon.exterior.simplify(5).coords)[:-1]
    edges = np.roll(ring, -1, axis=0) - ring
    unit = edges / np.linalg.norm(edges, axis=1)[:, None]
    corners = np.flatnonzero((unit * np.roll(unit, 1, axis=0)).sum(axis=1) < math.cos(math.radians(max_turn)))
    if len(corners) < 2:
        return
    for start, end in zip(corners, np.roll(corners, -1)):
        indices = np.arange(start, (end if end > start else end + len(ring)) + 1)
        yield shp.LineString(ring[indices % len(ring)])


def dam_line(dams, label, lake, max_turn=53, min_contact=100):
    # ダム面のうち貯水池に沿う縁を堤頂の近似線として使う。
    shore = lake.buffer(65)
    arcs = []
    for polygon in polygons(dams):
        if polygon.distance(label) > 256:
            continue
        candidates = list(boundary_arcs(polygon, max_turn))
        if candidates:
            best = max(candidates, key=lambda line: line.intersection(shore).length)
            if best.intersection(shore).length > min_contact:
                arcs.append(best)
    # 矢木沢ダムのように中央の一点で左右の面が接する場合は、両側をつなぐ。
    lines = shp.get_parts(shp.line_merge(shp.MultiLineString(arcs)))
    if not len(lines):
        raise ValueError("ダム面と湖面を対応付けられません")
    return max(lines, key=lambda line: line.length)


def display_lake(geometry, center):
    # 小島の省略は表示用だけに適用し、湖面標高や代表点の計算には使わない。
    latitude = math.radians(center[1])
    meters = 2 * math.pi * 6378137 * math.cos(latitude) / WORLD
    islands = [ring for ring in geometry.interiors
               if shp.Polygon(ring).area * meters**2 >= 50_000]
    lake = shp.Polygon(geometry.exterior, islands)
    reference = shp.transform(lake, lonlat)
    # ズーム 14 のタイル座標。日本付近で最大約 200 m から試す。
    for tolerance in (400, 300, 220, 160, 120, 90, 70, 50, 35, 24, 16, 12, 0):
        outline = shp.transform(lake.simplify(tolerance, preserve_topology=True), lonlat)
        for digits in (4, 5, 7):
            candidate = shp.transform(outline, lambda xy: xy.round(digits))
            if (candidate.is_valid and candidate.contains(shp.Point(center))
                    and len(candidate.interiors) == len(islands)
                    and abs(candidate.area - reference.area) <= reference.area * 0.01
                    and reference.symmetric_difference(candidate).area <= reference.area * 0.05):
                return shp.orient_polygons(shp.remove_repeated_points(candidate))
    return None


def lake_dimensions(geometry):
    # 表示用の丸めや小島の省略より前に、湖の中央を原点とする東・北の平面に投影する。
    # WGS84 楕円体上の位置を使う。メルカトル座標のまま測ると高緯度ほど大きくなる。
    west, north, east, south = geometry.bounds
    x0, y0 = (west + east) / 2, (north + south) / 2
    lat0 = math.atan(math.sinh(math.pi * (1 - 2*y0/WORLD)))
    flattening = 1 / 298.257223563
    e2 = flattening * (2 - flattening)
    sin0, cos0 = math.sin(lat0), math.cos(lat0)
    radius0 = 6378137 / math.sqrt(1 - e2*sin0**2)

    def meters(xy):
        lon = (xy[:, 0] - x0) * (2*math.pi/WORLD)
        lat = np.arctan(np.sinh(math.pi * (1 - 2*xy[:, 1]/WORLD)))
        radius = 6378137 / np.sqrt(1 - e2*np.sin(lat)**2)
        radial = radius * np.cos(lat)
        east_m = radial * np.sin(lon)
        north_m = ((1-e2) * (radius*np.sin(lat) - radius0*sin0) * cos0
                   - (radial*np.cos(lon) - radius0*cos0) * sin0)
        return np.column_stack((east_m, north_m))

    lake = shp.transform(geometry, meters)
    box = shp.minimum_rotated_rectangle(lake)
    if box.geom_type != "Polygon" or lake.area <= 0:
        raise ValueError("湖面の面積と外接矩形を求められません")
    sides = np.linalg.norm(np.diff(np.asarray(box.exterior.coords), axis=0), axis=1)
    return {"areaM2": round(lake.area), "boundingBoxWidthM": round(float(sides.max()), 1),
            "boundingBoxDepthM": round(float(sides.min()), 1)}


def point(key, name, kind, elevation, geometry):
    geom = shp.transform(geometry.simplify(12 if kind == "lake" else 5), lonlat)
    if geom.is_empty or not geom.is_valid or not geom.is_simple:
        raise ValueError(f"{name} の形状が不正です")
    if kind == "lake":
        geom = shp.orient_polygons(geom)
        # 代表点は従来の精度で求め、表示用の簡略化で位置が動かないようにする。
        center = shp.maximum_inscribed_circle(geom, tolerance=0.0001).coords[0]
        geom = display_lake(geometry, center) or geom
    else:
        center = geom.interpolate(0.5, normalized=True).coords[0]
    return {
        "id": "gsi-lakes-dams:" + key, "type": kind, "name": name,
        "latitude": round(center[1], 7), "longitude": round(center[0], 7),
        "elevationM": elevation,
        **(lake_dimensions(geometry) if kind == "lake" else {}),
        "labelGeometry": mapping(geom),
        "provenance": {"dataSource": "vector",
                       "elevationSource": "dem_png" if kind == "lake" else "dam_crest"},
    }


def region(reader, dem, area):
    labels = defaultdict(set)
    water, dams, dems = [], [], {}
    for x, y in tiles(area["bounds"]):
        payload = reader.get(ZOOM, x, y)
        if not payload:
            raise ValueError(f"ベクトルタイルがありません: {ZOOM}/{x}/{y}")
        for code, name, geom in features(payload, x, y):
            if code == 5200:
                water.append(geom)
                if (x, y) not in dems:
                    dems[x, y] = read_dem(dem / str(ZOOM) / str(x) / f"{y}.png")
            elif code == 5401:
                dams.append(geom)
            else:
                labels[code, name].add(geom)
    water = shp.union_all(water, grid_size=1).simplify(2)
    shp.prepare(water)
    dams = shp.union_all(dams, grid_size=1)
    lakes = []
    for site in area["sites"]:
        name = site["name"]
        anchors = labels[321, name]
        if len(anchors) != 1:
            raise ValueError(f"{name} の注記が {len(anchors)} 件あります")
        lake, level = lake_surface(water, dems, next(iter(anchors)), site.get("outlet"))
        if any(lake.intersection(other).area > 0 for other in lakes):
            raise ValueError(f"{name} が別の湖と重なっています。流出口を確認してください")
        lakes.append(lake)
        yield point(site["id"], name, "lake", level, lake)
        if dam := site.get("dam"):
            anchors = labels[521, dam["name"]]
            if len(anchors) != 1:
                raise ValueError(f"{dam['name']} の注記が {len(anchors)} 件あります")
            if level >= dam["crestM"]:
                raise ValueError(f"{name} の推定水面が天端以上です")
            line = dam_line(dams, next(iter(anchors)), lake, dam.get("maxTurnDeg", 53))
            yield point(dam["id"], dam["name"], "dam", dam["crestM"], line)


def generate(archive, dem, areas):
    points, sources = [], [SOURCE]
    with archive.open("rb") as f:
        reader = Reader(MmapSource(f))
        for area in areas:
            for item in region(reader, dem, area):
                print(item["name"], item["elevationM"], item["latitude"], item["longitude"], flush=True)
                points.append(item)
            for site in area["sites"]:
                if dam := site.get("dam"):
                    sources.append({"name": dam["name"] + "（天端標高）", "source": dam["source"]})
    if len({p["id"] for p in points}) != len(points) or not points:
        raise ValueError("地点 ID が重複しているか、地点がありません")
    return {"schemaFormat": "yamamuki-points", "schemaVersion": 6,
            "metadata": {"sources": sources, "pointCount": len(points), "language": "ja"},
            "points": points}


def build(archive, dem, directory, workers, candidates=None, fetch=False):
    from . import extract, national, reservoir, snapshot, water_levels
    directory.mkdir(parents=True, exist_ok=True)
    config = json.loads((ROOT / "sites.json").read_bytes())
    if dem.name != "DEM10B":
        raise ValueError("--dem には DEM10B フォルダを指定してください")
    if fetch:
        workers = 1
    elif not (dem / "14").is_dir():
        raise ValueError("DEM10B/14 がありません。初回は --fetch-dem を指定してください")
    if candidates is None:
        rows = extract.extract_all(archive, dem, config, workers, directory, fetch)
    else:
        rows = json.loads(candidates.read_bytes())
    extract.complete_dams(rows, archive, dem, workers, fetch)

    def complete_lakes(accepted):
        reservoir.complete(accepted, archive, dem, workers, fetch, directory / "reservoirs.csv")
        water_levels.complete(rows, accepted, config, archive, dem, workers, fetch,
                              directory / "water-levels.csv")

    body = national.assemble(rows, config, directory / "gsi-lakes-dams.csv", complete_lakes)
    snapshot.write(body, rows, directory)
    print(f"原本 {len(body['points'])} 件: {directory / snapshot.FILENAME}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", required=True, type=Path)
    parser.add_argument("--dem", required=True, type=Path)
    parser.add_argument("--directory", type=Path, default=ROOT / "build")
    parser.add_argument("--workers", type=int, default=4)
    parser.add_argument("--candidates", type=Path, help="同じ元データと設定で抽出済みの候補から再開")
    parser.add_argument("--fetch-dem", action="store_true", help="不足する標高タイルを逐次取得する")
    args = parser.parse_args()
    build(args.archive, args.dem, args.directory, args.workers, args.candidates, args.fetch_dem)
