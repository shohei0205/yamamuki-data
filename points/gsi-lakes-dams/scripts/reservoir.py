"""堤体に接する湖面だけを再調査し、標高差で外れた水域を補う。"""

from concurrent.futures import ProcessPoolExecutor
import csv
import math

import shapely as shp
from shapely.geometry import shape

from . import generate as gen
from . import national


def connected(geometry, center):
    return next((p for p in gen.polygons(geometry) if p.covers(center)), None)


def surface(basin, mask, center):
    # 最初の抽出と同じ幅の水路を切り、代表点が入る水面だけをたどる。
    water = basin.intersection(mask)
    opened = water.buffer(-20, quad_segs=2).buffer(20, quad_segs=2)
    return connected(opened.intersection(water), center)


def extension(base, middle, wide, strict, center, scale):
    # 幅 60 m 未満の流入河川は、広い水面から短く突き出す部分だけ残す。
    core = wide.buffer(-30 / scale, quad_segs=3)
    shore = core.buffer(60 / scale, quad_segs=3)
    lake = connected(base.union(wide.intersection(shore)), center)
    added = lake.difference(base)
    if added.area * scale**2 < 50_000:
        return None
    # 上流へ延びる川と、湖岸の各所に残った水面を区別する。
    if (middle.area >= 1.05 * base.area
            and added.difference(base.buffer(150 / scale)).area <= .2 * added.area
            and base.buffer(600 / scale).covers(added)):
        return lake, "湖岸"
    # 途中の標高だけがずれた場合は、離れた先に同じ水位のまとまった水面が必要。
    distant = added.intersection(strict).difference(base.buffer(500 / scale))
    for anchor in gen.polygons(distant):
        if anchor.area * scale**2 >= 150_000:
            corridor = base.union(anchor).convex_hull.buffer(250 / scale)
            # 支流の先だけがはみ出す場合は、その部分を切って接続を確かめ直す。
            if added.difference(corridor).area <= .05 * added.area:
                clipped = connected(lake.intersection(corridor), center)
                if clipped is not None and clipped.covers(anchor.representative_point()):
                    return clipped, "同水位"
    return None


def reaches_other_dam(base, lake, walls, scale):
    return any(lake.distance(wall) * scale <= 30 < base.distance(wall) * scale for wall in walls)


def investigate(point):
    key = point["id"].split(":")[-1]
    _, name, x, y = national.site_from_key(key, point["name"])
    scale = national.metric(shp.Point(x, y))
    lon, lat = point["longitude"], point["latitude"]
    center = shp.Point((lon + 180) / 360 * gen.WORLD,
                       (1 - math.asinh(math.tan(math.radians(lat))) / math.pi) / 2 * gen.WORLD)
    west, south, east, north = shape(point["labelGeometry"]).bounds
    left, top = gen.tile_xy(west, north)
    right, bottom = gen.tile_xy(east, south)
    level = round(point["elevationM"] * 100)
    for margin in (1, 3, 5):
        parts, walls, dems = [], [], {}
        for u in range(left-margin, right+margin+1):
            for v in range(top-margin, bottom+margin+1):
                water, dams, _, cm = national.read_tile(u, v)
                if water and cm is None:
                    return "標高不足", None, 0
                if water:
                    parts.extend(water)
                    dems[u, v] = cm
                walls.extend(dams)
        if not walls:
            return None
        # タイル境界で分割された同じ堤体を別のダムと判定しない。
        walls = list(gen.polygons(shp.union_all(walls, grid_size=1)))
        basin = connected(shp.union_all(parts, grid_size=1).simplify(2), center)
        if basin is None or basin.area * scale**2 < point["areaM2"] + 40_000:
            return None
        strict = gen.level_mask(dems, level)
        base = surface(basin, strict, center)
        if (base is None or abs(base.area * scale**2 / point["areaM2"] - 1) > .04
                or not any(base.distance(wall) * scale <= 30 for wall in walls)):
            return None
        wide = surface(basin, gen.level_mask(dems, level, 550), center)
        if wide is None or (wide.area - base.area) * scale**2 < 50_000:
            return None
        bounds = shp.box((left-margin)*gen.SIDE+1, (top-margin)*gen.SIDE+1,
                         (right+margin+1)*gen.SIDE-1, (bottom+margin+1)*gen.SIDE-1)
        if not bounds.contains(wide):
            continue
        middle = surface(basin, gen.level_mask(dems, level, 200), center)
        if middle is None:
            return None
        result = extension(base, middle, wide, strict, center, scale)
        if result is None:
            return "見送り", None, 0
        lake, reason = result
        # 上流の別の堤体に達する場合は貯水池を分けられないので保留する。
        if reaches_other_dam(base, lake, walls, scale):
            return "別の堤体", None, 0
        candidate = gen.point(key, name, "lake", point["elevationM"], lake)
        if candidate["areaM2"] - point["areaM2"] < 50_000:
            return "見送り", None, 0
        return reason, candidate, round(shp.hausdorff_distance(lake, base) * scale)
    return "探索端", None, 0


def complete(rows, archive, dem, workers, fetch, report):
    lakes = [row for row in rows if row["point"]["type"] == "lake"]
    shapes = [shape(row["point"]["labelGeometry"]) for row in lakes]
    tree = shp.STRtree(shapes)
    with ProcessPoolExecutor(workers, initializer=national.init,
                             initargs=(archive, dem, True, fetch)) as pool, \
            report.open("w", encoding="utf-8-sig", newline="") as file:
        writer = csv.writer(file)
        writer.writerow(["名称", "ID", "判定", "補完前(m²)", "補完後(m²)", "最大延長概算(m)"])
        for i, result in enumerate(pool.map(investigate, [r["point"] for r in lakes])):
            if result is None:
                continue
            row = lakes[i]
            old = row["point"]
            reason, candidate, distance = result
            if candidate:
                geom = shape(candidate["labelGeometry"])
                if any(j != i and geom.intersection(shapes[j]).area > 0 for j in tree.query(geom)):
                    reason = "別の湖と重複"
                else:
                    row["point"] = candidate
                    row["area"] = candidate["areaM2"] / 1e6
                    shapes[i] = geom
                    tree = shp.STRtree(shapes)
            writer.writerow([old["name"], old["id"], reason, old["areaM2"],
                             row["point"]["areaM2"], distance])
