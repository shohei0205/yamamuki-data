"""全国の候補を注記単位で検査する。指定時のみ未取得の標高タイルを補う。"""

import csv
from functools import lru_cache
import math

import numpy as np
import shapely as shp
from shapely.geometry import shape

from . import generate as gen
from .archive import Archive
from .download import tile_path
from .generate import SIDE, WORLD, ZOOM


include_small = False
fetch_dem = False


def init(archive, dem, small=False, fetch=False):
    global reader, dem_dir, include_small, fetch_dem
    fetch_dem = fetch
    include_small = small
    dem_dir = dem
    reader = Archive(archive)
    read_tile.cache_clear()


@lru_cache(maxsize=100)
def read_tile(x, y):
    payload = reader.get(ZOOM, x, y)
    if not payload:
        return [], [], [], None
    water, dams, labels = [], [], []
    for code, name, geom in gen.features(payload, x, y):
        if code == 5200:
            if include_small or geom.area > 5000:
                water.append(geom)
        elif code == 5401:
            dams.append(geom)
        else:
            labels.append((code, name, geom))
    path = tile_path(dem_dir.parent, "DEM10B", x, y, fetch_dem and bool(water or dams))
    return water, dams, labels, gen.read_dem(path) if path.exists() and (water or dams) else None


def nearby(label, radius):
    x0, y0 = int(label.x // SIDE), int(label.y // SIDE)
    water, dams, dems = [], [], {}
    for x in range(x0-radius, x0+radius+1):
        for y in range(y0-radius, y0+radius+1):
            parts, walls, _, cm = read_tile(x, y)
            if cm is None:
                if parts or walls:
                    raise ValueError(f"DEM 欠損 {x}/{y}")
                continue
            water.extend(parts)
            dams.extend(walls)
            dems[x, y] = cm
    merged = shp.union_all(water, grid_size=1).simplify(2)
    shp.prepare(merged)
    return merged, shp.union_all(dams, grid_size=1), dems


def metric(label):
    return 2 * math.pi * 6378137 / WORLD / math.cosh(math.pi * (1 - 2 * label.y / WORLD))


def lake_candidate(label):
    for radius in (1, 3, 6, 10, 20):
        water, _, dems = nearby(label, radius)
        try:
            lake, level = gen.lake_surface(water, dems, label)
        except gen.LakeBoundaryError:
            if radius < 20:
                continue
            raise
        if lake.distance(label) * metric(label) > 350:
            raise ValueError("湖面が注記から離れすぎています")
        return lake, level


def heights(coords, layer, zoom):
    pixels = np.floor(coords / (WORLD / (256 * 2**zoom))).astype(int)
    result = np.full(pixels.shape[:-1], np.nan)
    for x, y in np.unique((pixels // 256).reshape(-1, 2), axis=0):
        path = tile_path(dem_dir.parent, layer, x, y, fetch_dem)
        if path.exists():
            ok = (pixels[:, :, 0] // 256 == x) & (pixels[:, :, 1] // 256 == y)
            i, j = (pixels[ok] % 256).T
            cm = gen.read_dem(path)[j, i]
            result[ok] = np.where(cm == -(2**23), np.nan, cm / 100)
    return result


def crest(line, walls, label):
    # 端の斜面を避け、中央 70% の区間で堤体を横断する。各断面の最高点から天端を推定する。
    t = np.linspace(.15, .85, 41)

    def xy(t):
        return shp.get_coordinates(shp.line_interpolate_point(line, t, normalized=True))

    center = xy(t)
    delta = xy(t+.001) - xy(t-.001)
    normal = delta[:, ::-1] * [-1, 1] / np.linalg.norm(delta, axis=1)[:, None]
    offsets = np.arange(-120, 121) / metric(label)
    coords = center[:, None, :] + offsets[None, :, None] * normal[:, None, :]
    mask = shp.contains_xy(walls.buffer(5), coords[:, :, 0], coords[:, :, 1])
    for layer, zoom, code in (("DEM1A", 17, "dem1a_png"), ("DEM5A", 15, "dem5a_png"),
                              ("DEM10B", 14, "dem_png")):
        values = heights(coords, layer, zoom)
        peaks = np.max(np.where(mask & np.isfinite(values), values, -np.inf), axis=1)
        peaks = peaks[np.isfinite(peaks)]
        if len(peaks) >= 33:
            return (round(float(np.median(peaks)), 1),
                    round(float(np.ptp(np.percentile(peaks, [20, 80]))), 1), code)
    raise ValueError("堤頂付近の DEM が不足しています")


def water_reference(basin, label, layers=(("DEM5A", 15), ("DEM1A", 17), ("DEM10B", 14))):
    # ダムの近くで岸から離れた水域を使い、平坦な部分が十分あるときだけ比較する。
    spacing = 10 / metric(label)
    grid = np.arange(-50, 51) * spacing
    x, y = np.meshgrid(grid + label.x, grid + label.y)
    mask = shp.contains_xy(basin.buffer(-spacing), x, y)
    if mask.sum() < 20:
        return None
    coords = np.stack((x[mask], y[mask]), axis=-1)[None, :, :]
    for layer, zoom in layers:
        values = heights(coords, layer, zoom)
        valid = values[np.isfinite(values)]
        if len(valid) < mask.sum() / 2:
            continue
        median = np.median(valid)
        if np.mean(abs(valid - median) <= 1) >= .65:
            return round(float(median), 1)
    return None


def dam_candidate(label):
    water, walls, dems = nearby(label, 1)
    basin = max((p for p in gen.polygons(water) if p.distance(label) < 550),
                key=lambda p: p.area, default=None)
    if basin is None:
        raise ValueError("ダム付近の貯水池を特定できません")
    try:
        level = gen.estimate_level(dems, label, basin) / 100
    except ValueError:
        level = water_reference(basin, label)
    line = gen.dam_line(walls, label, basin, min_contact=0 if include_small else 100)
    elevation, spread, source = crest(line, walls, label)
    return line, elevation, level, spread, source


def trim_inflows(basin, label):
    # 幅約 20 m 以上の水域を探す。岸から短く突き出す部分や短いくびれは残す。
    radius = 10 / metric(label)
    core = basin.buffer(-radius, quad_segs=4)
    if core.is_empty or core.buffer(6 * radius, quad_segs=4).covers(basin):
        return basin
    shore = core.buffer(2 * radius, quad_segs=4)
    if shore.covers(basin):
        return basin
    trimmed = basin.intersection(shore)
    lake = next((part for part in gen.polygons(trimmed) if part.covers(label)), None)
    if lake is None:
        raise ValueError("流入河川を除いた湖面に注記がありません")
    return lake


def reservoir_surface(label, water, dems, radius):
    # 小さなダム湖は周囲の川の標高を拾わないよう、注記を含む水域だけで調べる。
    basin = next((p for p in gen.polygons(water) if p.covers(label)), None)
    if basin is None:
        raise ValueError("ダム湖の注記が水域外です")
    try:
        return gen.lake_surface(basin, dems, label, min_area=0 if include_small else 5000)
    except gen.LakeBoundaryError:
        raise
    except ValueError:
        # 同じ標高の画素が少ない場合も、岸を除いた水面が十分平坦なら中央値を使う。
        basin = trim_inflows(basin, label)
        level = water_reference(basin, label, layers=(("DEM10B", 14),))
        if level is None or basin.area * metric(label)**2 >= 1e6:
            raise
        x, y = int(label.x // SIDE), int(label.y // SIDE)
        bounds = shp.box((x - radius) * SIDE + 1, (y - radius) * SIDE + 1,
                         (x + radius + 1) * SIDE - 1, (y + radius + 1) * SIDE - 1)
        if not bounds.contains(basin):
            raise gen.LakeBoundaryError("ダム湖が抽出範囲の端に達しました")
        return basin, level


def extract(site, reservoir=False):
    code, name, u, v = site
    label = shp.Point(u, v)
    lake = code == 321
    kind = "lake" if lake else "dam"
    key = f"{kind}-{u}-{v}"
    result = {"key": key, "name": name}
    try:
        labels = read_tile(u // SIDE, v // SIDE)[2]
        if (code, name, label) not in labels:
            raise ValueError("元の注記と一致しません")
        if lake:
            if reservoir:
                for radius in (1, 2):
                    water, _, dems = nearby(label, radius)
                    try:
                        geom, elevation = reservoir_surface(label, water, dems, radius)
                        break
                    except gen.LakeBoundaryError:
                        if radius == 2:
                            raise
            else:
                geom, elevation = lake_candidate(label)
        else:
            geom, elevation, level, spread, source = dam_candidate(label)
            result.update(water=level, spread=spread, length=round(geom.length * metric(label)))
        item = gen.point(key, name, kind, elevation, geom)
        item["provenance"]["elevationSource"] = "dem_png" if lake else source
        if lake:
            result["area"] = round(item["areaM2"] / 1e6, 6)
        result["point"] = item
    except (ValueError, shp.errors.GEOSException) as error:
        result["error"] = str(error)
    return result


def reason(row, reservoir=False, small=False):
    if row.get("error"):
        return row["error"]
    z = row["point"]["elevationM"]
    if row["point"]["type"] == "lake":
        if row["area"] < 1 and not reservoir:
            return "抽出した湖面が 1 km² 未満"
        if z < 0:
            return "負の推定水面標高は要確認"
    else:
        if not small and row["length"] < 150:
            return "表示線が 150 m 未満"
        if row["water"] is not None and z <= row["water"]:
            return "推定天端が貯水池の水面以下"
        if row["spread"] > 2:
            return "断面ごとの推定天端のばらつきが 2 m 超"
    return ""


SOURCE = {
    **gen.SOURCE,
    "name": "国土地理院（最適化ベクトルタイル・標高タイル DEM1A、DEM5A、DEM10B）",
    "changes": "水域とダムの表示範囲を抽出し、標高タイルから水面と堤頂の標高を推定した。",
}


def site_from_key(key, name):
    kind, x, y = key.split("-")
    return ({"lake": 321, "dam": 521}[kind], name, int(x), int(y))


def matches_dam(lake, dam):
    lon_scale = math.cos(math.radians(lake["latitude"]))
    def meters(row):
        return shp.transform(shape(row["labelGeometry"]), lambda xy: xy * [111320 * lon_scale, 111320])

    return meters(lake).distance(meters(dam)) <= 30 and lake["elevationM"] < dam["elevationM"]


def validate(body, sites):
    from .water_levels import sources as document_sources
    expected = dict(sites["include"])
    if not expected or expected.keys() & sites["review"].keys():
        raise ValueError("収録対象が空か保留候補と重複しています")
    if body["metadata"]["sources"] != document_sources(body["points"], sites) or body["metadata"]["pointCount"] != len(expected):
        raise ValueError("全国版の出典または地点数が収録対象と一致しません")
    lakes = []
    for row in body["points"]:
        key = row["id"].removeprefix("gsi-lakes-dams:")
        if not row["id"].startswith("gsi-lakes-dams:") or expected.pop(key, None) != row["name"]:
            raise ValueError(f"収録対象外、名称違いまたは重複した地点: {key}")
        code, name, x, y = site_from_key(key, row["name"])
        lake = code == 321
        label = shp.Point(gen.lonlat(np.array([[x, y]]))[0])
        geom = shape(row["labelGeometry"])
        pos = shp.Point(row["longitude"], row["latitude"])
        sources = {"dem1a_png", "dem5a_png", "dem_png"}
        if lake:
            sources.add("normal_pool")
        if (row["type"] != ("lake" if lake else "dam")
                or geom.geom_type != ("Polygon" if lake else "LineString")
                or row["provenance"]["elevationSource"] not in sources
                or not 0 <= row["elevationM"] < 3800
                or geom.is_empty or not geom.is_valid or not geom.is_simple
                or geom.distance(label) > .005
                or (not geom.contains(pos) if lake else geom.distance(pos) > 1e-7)):
            raise ValueError(f"{name} の種別、標高、代表点または形状が不正です")
        dimensions = ("areaM2", "boundingBoxWidthM", "boundingBoxDepthM")
        if lake:
            area, width, depth = (row.get(field, 0) for field in dimensions)
            if (not all(math.isfinite(v) for v in (area, width, depth)) or area <= 0
                    or not width >= depth > 0 or area > (width+.05)*(depth+.05)+.5):
                raise ValueError(f"{name} の面積または外接矩形の寸法が不正です")
            lakes.append(geom)
        elif any(field in row for field in dimensions):
            raise ValueError(f"{name} のダムに湖面の寸法があります")
    if expected:
        raise ValueError("収録対象が不足しています")
    # 面積制限の対象外にした湖は収録済みのダムに接し、その天端より低いことを確認する。
    by_key = {row["id"].removeprefix("gsi-lakes-dams:"): row for row in body["points"]}
    pairs = dict(sites.get("reservoirs", {}))
    for key, lake in by_key.items():
        if lake["type"] == "lake" and lake["provenance"]["elevationSource"] != "dem_png":
            info = sites.get("levelChecks", {}).get(key)
            if (not info or lake["name"] != info["name"]
                    or by_key.get(info["dam"], {}).get("name") != info["damName"]):
                raise ValueError("水位資料と地点の名称が一致しません")
            pairs[key] = info["dam"]
    for lake_key, dam_key in pairs.items():
        lake = by_key.get(lake_key)
        dam = by_key.get(dam_key)
        if not lake or not dam or lake["type"] != "lake" or dam["type"] != "dam":
            raise ValueError(f"ダム湖の対応が不正です: {lake_key} / {dam_key}")
        if not matches_dam(lake, dam):
            raise ValueError(f"{lake['name']} と {dam['name']} の位置または標高が不整合です")
    tree = shp.STRtree(lakes)
    for i, poly in enumerate(lakes):
        for j in tree.query(poly):
            if j < i and poly.intersection(lakes[j]).area > 0:
                raise ValueError("湖面が重複しています")


def comparison(row):
    if "spread" not in row:
        return ""
    if row["water"] is None:
        return "水面不明"
    return "水面より高い" if row["point"]["elevationM"] > row["water"] else "水面以下"


def compact_lakes(points, reservoirs):
    """全国版の表示用湖岸線を減らす。地点やダムと対応済みの湖面は動かさない。"""
    lakes = [p for p in points if p["type"] == "lake"]
    original = [shape(p["labelGeometry"]) for p in lakes]
    outlines = original.copy()
    for i, (point, lake) in enumerate(zip(lakes, original)):
        key = point["id"].removeprefix("gsi-lakes-dams:")
        if key in reservoirs or point["provenance"]["elevationSource"] != "dem_png":
            continue
        _, _, x, y = site_from_key(key, point["name"])
        label = shp.Point(gen.lonlat(np.array([[x, y]]))[0])
        center = shp.Point(point["longitude"], point["latitude"])
        scale = np.array([math.cos(math.radians(center.y)), 1.]) * 111320
        metric_lake = shp.transform(lake, lambda xy: xy * scale)
        for tolerance in (120, 90, 65, 45, 32, 23, 16, 11, 8, 5, 3, 1.5, .75):
            outline = metric_lake.simplify(tolerance)
            if shp.get_num_coordinates(outline) >= shp.get_num_coordinates(lake):
                break
            for digits in (4, 5, 6):
                candidate = shp.remove_repeated_points(
                    shp.transform(outline, lambda xy: (xy / scale).round(digits)))
                if (candidate.is_valid and candidate.contains(center)
                        and len(candidate.interiors) == len(lake.interiors)
                        and candidate.distance(label) <= max(lake.distance(label), 1e-10)
                        and abs(candidate.area - lake.area) <= lake.area * .05
                        and lake.symmetric_difference(candidate).area <= lake.area * .15):
                    outlines[i] = candidate
                    break
            if outlines[i] is not lake:
                break

    # 隣の湖が元の形に戻った場合にも重ならないよう、両方の形と比較する。
    tree = shp.STRtree(original + outlines)
    for i, candidate in enumerate(outlines):
        if candidate is original[i]:
            continue
        if any(j % len(lakes) != i and candidate.intersection(tree.geometries[j]).area > 0
               for j in tree.query(candidate)):
            continue
        lakes[i]["labelGeometry"] = gen.mapping(candidate)


def all_sites(points, sites):
    # include は継続して照合する地点。全国走査で見つけた新規地点も収録できる。
    expected = {p["id"].removeprefix("gsi-lakes-dams:"): p["name"] for p in points}
    if len(expected) != len(points):
        raise ValueError("地点 ID が重複しています")
    for key, name in sites["include"].items():
        if expected.get(key) != name:
            raise ValueError(f"地点数または名称が一致しません: {name}")
    return {**sites, "include": expected}


def automatic_reasons(rows, sites):
    # 優先地点を先に登録し、その後はタイルの走査順で同じ湖・堤頂線の二重登録を防ぐ。
    accepted = {"lake": [], "dam": []}
    indexes = {}
    reasons = {}
    for row in rows:
        key = row["key"]
        if key in sites["review"] or "error" in row:
            continue
        p = row["point"]
        kind = p["type"]
        geom = shape(p["labelGeometry"])
        group = accepted[kind]
        if key not in sites["include"]:
            why = reason(row, True, small=True)
            if why:
                reasons[key] = why
                continue
            single = {"points": [p], "metadata": {"pointCount": 1, "sources": [SOURCE]}}
            try:
                validate(single, {"include": {key: row["name"]}, "review": {}})
            except ValueError as error:
                reasons[key] = str(error)
                continue
            if kind == "lake":
                _, _, x, y = site_from_key(key, row["name"])
                if not geom.covers(shp.Point(gen.lonlat(np.array([[x, y]]))[0])):
                    reasons[key] = "簡略化後の湖面外に注記"
                    continue
            if kind not in indexes or len(group) - indexes[kind][0] >= 80:
                indexes[kind] = len(group), shp.STRtree(group)
            n, tree = indexes[kind]
            others = [group[i] for i in tree.query(geom)] + group[n:]
            if any(getattr(g.intersection(geom), "area" if kind == "lake" else "length") > 0
                   for g in others):
                reasons[key] = "湖面が重複" if kind == "lake" else "堤頂線が重複"
                continue
        group.append(geom)
    return reasons


def assemble(rows, sites, report, complete_lakes=None):
    # 保留理由も含めて書き出し、再生成で収録数が黙って変わらないようにする。
    rows = sorted(rows, key=lambda row: (row["key"] not in sites["include"], row.get("inferred", False)))
    rejected = automatic_reasons(rows, sites)
    if complete_lakes:
        complete_lakes([r for r in rows if r["key"] not in rejected
                        and r["key"] not in sites["review"] and "point" in r])
    points, errors = [], []
    with report.open("w", encoding="utf-8-sig", newline="") as file:
        writer = csv.writer(file)
        writer.writerow(["判定", "名称", "種別", "ID", "代表緯度", "代表経度", "標高(m)", "標高の出典", "湖面積(km²)",
                         "湖面の幅(m)", "湖面の奥行き(m)", "表示線長(m)",
                         "比較用水面(m)", "天端推定の幅(m)", "水面との比較", "対応するダム", "保留理由",
                         "出典：国土地理院（最適化ベクトルタイル・標高タイル）を加工して作成"])
        for row in rows:
            key = row["key"]
            p = row.get("point", {})
            required = key in sites["include"]
            why = reason(row, key in sites.get("reservoirs", {})) if required else (
                row.get("error") or rejected.get(key, ""))
            if key in sites["review"]:
                why = sites["review"][key][1]
            elif why:
                if required:
                    errors.append(row["name"] + " " + why)
            else:
                points.append(p)
            writer.writerow(["保留" if why else "収録", row["name"], "湖沼" if key.startswith("lake") else "ダム",
                             "gsi-lakes-dams:" + key, p.get("latitude"), p.get("longitude"),
                             p.get("elevationM"), p.get("provenance", {}).get("elevationSource"),
                             row.get("area"), p.get("boundingBoxWidthM"), p.get("boundingBoxDepthM"),
                             row.get("length"), row.get("water"), row.get("spread"),
                             comparison(row), row.get("damName") or sites["include"].get(sites.get("reservoirs", {}).get(key)), why, ""])
    if errors:
        raise ValueError("収録条件を満たさない地点があります: " + "、".join(errors))
    from .water_levels import sources
    points.sort(key=lambda p: p["id"])
    body = {"schemaFormat": "yamamuki-points", "schemaVersion": 6,
            "metadata": {"sources": sources(points, sites), "pointCount": len(points), "language": "ja"},
            "points": points}
    sites = all_sites(points, sites)
    validate(body, sites)
    compact_lakes(points, sites.get("reservoirs", {}))
    validate(body, sites)
    return body
