"""堤体の面が見つからない場合に、湖岸に平行な堤頂の直線区間を探す。"""

import warnings

import numpy as np
import shapely as shp

from . import generate as gen
from . import national


def window(x, y, scale, zoom):
    # 注記から 550 m 四方ずつを切り出す。タイルの境界は画素単位でそろえる。
    step = gen.WORLD // (256 * 2**zoom)
    radius = int(550 / scale / step) + 1
    left, top = x // step - radius, y // step - radius
    side = 2 * radius
    return step, left, top, side


def tiles(x, y, scale, zoom):
    _, left, top, side = window(x, y, scale, zoom)
    for i in range(left // 256, (left + side - 1) // 256 + 1):
        for j in range(top // 256, (top + side - 1) // 256 + 1):
            yield i, j


def grids(x, y, scale):
    for layer, zoom in (("DEM1A", 17), ("DEM5A", 15), ("DEM10B", 14)):
        step, left, top, side = window(x, y, scale, zoom)
        grid = np.full((side, side), np.nan)
        for i, j in tiles(x, y, scale, zoom):
            path = national.tile_path(national.dem_dir.parent, layer, i, j, national.fetch_dem)
            if not path.exists():
                continue
            u, v = i*256-left, j*256-top
            a, b = max(0, u), max(0, v)
            c, d = min(side, u+256), min(side, v+256)
            cm = gen.read_dem(path)[b-v:d-v, a-u:c-u]
            grid[b:d, a:c] = np.where(cm == -(2**23), np.nan, cm / 100)
        if np.isfinite(grid).any():
            yield grid, step*scale, np.array([x-left*step, y-top*step])*scale, layer


def directions(water):
    # 各辺の接線・外向き法線と、注記を原点とした両端の位置を求める。
    candidates = []
    for polygon in gen.polygons(water):
        if polygon.area < 600 or polygon.distance(shp.Point(0, 0)) > 175:
            continue
        coords = np.array(shp.orient_polygons(polygon.simplify(4)).exterior.coords)
        for a, b in zip(coords, coords[1:]):
            length = np.linalg.norm(b-a)
            if length < 23:
                continue
            tangent = (b-a)/length
            normal = tangent[::-1] * [1, -1]
            dist = a @ normal
            gap = max(0, a @ tangent, -b @ tangent)
            if -165 <= dist <= 65 and gap <= 170:
                score = length / (1 + gap/55 + abs(dist)/100)
                candidates.append((score, tangent, normal, dist, a @ tangent, b @ tangent))
    return sorted(candidates, key=lambda item: -item[0])[:12]


def fit_sections(along, offsets, heights, drop, valid, tangent, normal, low, high, layer):
    indices = np.where(valid)[0]
    # 5 m 刻みの断面が 3 本以上抜けたら別の区間にする。
    for group in np.split(indices, np.where(np.diff(indices) > 3)[0] + 1):
        if len(group) < 10 or along[group[0]] > high or along[group[-1]] < low:
            continue
        u, v, z = along[group], offsets[group], heights[group]
        coeff = np.polyfit(u, v, 1)
        if abs(coeff[0]) > .18:
            continue
        fitted = np.polyval(coeff, u)
        error = np.percentile(abs(v-fitted), 90)
        spread = np.ptp(np.percentile(z, [10, 90]))
        depth = np.median(drop[group])
        ends = u[[0, -1], None]*tangent + fitted[[0, -1], None]*normal
        line = shp.LineString(ends)
        distance = line.distance(shp.Point(0, 0))
        continuity = len(group)/(group[-1]-group[0]+1)
        score = min(line.length, 500)*continuity/(1+distance/35+error/10+spread/3)*min(1, depth/8)
        yield dict(ends=ends, elevation=float(np.median(z)), length=line.length, distance=distance,
                   drop=depth, spread=spread, error=error, continuity=continuity, layer=layer, score=score)


def sections(water, models):
    along = np.arange(-480, 481, 5)
    cross = np.arange(-16, 142, 2)
    for _, tangent, normal, dist, low, high in directions(water):
        origin = along[:, None, None]*tangent
        xy = origin + (cross[None, :, None]+dist)*normal
        for grid, step, offset, layer in models:
            ix, iy = np.floor((xy+offset)/step).astype(int).transpose(2, 0, 1)
            heights = grid[iy.clip(0, len(grid)-1), ix.clip(0, len(grid)-1)]
            # 岸から -4～102 m の最高点と、その先の下流側の落差を調べる。
            ridge = heights[:, 6:60]
            peak = np.argmax(np.where(np.isfinite(ridge), ridge, -np.inf), axis=1) + 6
            position = cross[peak]
            downstream = (cross >= position[:, None]+12) & (cross <= position[:, None]+58)
            with warnings.catch_warnings():
                warnings.filterwarnings("ignore", "All-NaN slice encountered", RuntimeWarning)
                z = np.nanmax(ridge, axis=1)
                drop = z - np.nanmin(np.where(downstream, heights, np.nan), axis=1)
            upstream = position[:, None, None] + dist - np.array([8, 18, 32, 52, 80, 110])[None, :, None]
            samples = origin + upstream*normal
            wet = shp.contains_xy(water, samples[:, :, 0], samples[:, :, 1]).any(axis=1)
            valid = (drop >= 3) & wet & (peak < 59) & (z >= 0) & (z < 3800) & (abs(position+dist) < 100)
            middle = valid & (along >= low-18) & (along <= high+18)
            if middle.sum() < 5:
                continue
            valid &= abs(z-np.median(z[middle])) <= 1.65
            valid &= abs(position-np.median(position[middle])) <= 17
            yield from fit_sections(along, position+dist, z, drop, valid, tangent, normal, low, high, layer)
            if layer == "DEM1A" and middle.sum() >= 10:
                break


def reliable(line):
    return (line["distance"] <= 15 and line["spread"] <= 1.25 and line["error"] <= 6
            and line["continuity"] >= .9 and line["drop"] >= 7 and line["length"] >= 75
            and line["layer"] != "DEM10B")


def infer(row):
    _, name, x, y = national.site_from_key(row["key"], row["name"])
    label = shp.Point(x, y)
    scale = national.metric(label)
    parts = []
    for i in range((x-1600)//gen.SIDE, (x+1600)//gen.SIDE+1):
        for j in range((y-1600)//gen.SIDE, (y+1600)//gen.SIDE+1):
            payload = national.reader.get(gen.ZOOM, i, j)
            if payload:
                parts.extend(g for k, _, g in gen.features(payload, i, j) if k == 5200)
    water = shp.transform(shp.union_all(parts, grid_size=1), lambda a: (a-[x, y])*scale)
    water = water.intersection(shp.box(-600, -600, 600, 600))
    if water.is_empty:
        return row
    shp.prepare(water)
    best = max(sections(water, list(grids(x, y, scale))), key=lambda item: item["score"], default=None)
    if best is None or not reliable(best):
        return dict(row, error="湖岸と標高から信頼できる堤頂線を推定できません")
    basins = shp.transform(water, lambda a: a/scale+[x, y])
    basin = min((p for p in gen.polygons(basins) if p.area*scale**2 > 600),
                key=lambda p: p.distance(label))
    level = national.water_reference(basin, label)
    coords = gen.lonlat(best["ends"]/scale+[x, y])
    lon, lat = np.mean(coords, axis=0)
    point = dict(id="gsi-lakes-dams:"+row["key"], name=name, type="dam",
                 latitude=round(float(lat), 8), longitude=round(float(lon), 8),
                 elevationM=round(best["elevation"], 1),
                 labelGeometry={"type": "LineString", "coordinates": coords.tolist()},
                 provenance={"dataSource": "vector", "elevationSource": best["layer"].lower()+"_png"})
    return dict(key=row["key"], name=name, point=point, water=level, spread=float(best["spread"]),
                length=round(best["length"]), inferred=True)
