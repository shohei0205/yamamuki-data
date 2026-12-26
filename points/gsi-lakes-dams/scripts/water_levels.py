"""通常の標高判定で保留したダム湖を高精細タイルと管理者の公表水位で再確認する。"""

from concurrent.futures import ProcessPoolExecutor
import csv

import numpy as np
import shapely as shp
from shapely.geometry import shape

from . import generate as gen
from . import national
from .reservoir import connected


def sources(points, sites):
    result = [national.SOURCE]
    for point in points:
        if point["provenance"]["elevationSource"] != "normal_pool":
            continue
        info = sites.get("levelChecks", {}).get(point["id"].split(":")[-1], {})
        if (point["elevationM"] != info.get("levelM") or not info.get("publisher")
                or not info.get("url", "").startswith("https://")):
            raise ValueError(f"{point['name']} の公表水位または出典が不正です")
        result.append({"name": point["name"] + "（" + info["damName"] + "）",
                       "source": info["url"], "attribution": "出典：" + info["publisher"],
                       "changes": "平常時最高貯水位（常時満水位）を湖面の代表標高として使用。"})
    return result


def flat_level(values):
    valid = values[np.isfinite(values)]
    if valid.size < 20 or valid.size * 2 < values.size:
        return None
    level = np.median(valid)
    if np.mean(abs(valid - level) <= 1) >= .65:
        return round(float(level), 1)
    return None


def samples(basin, scale):
    # 岸近くの陸を避け、面積の大きい湖は格子の間隔を広げる。
    step = max(15 / scale, np.sqrt(basin.area / 3500))
    x, y, end_x, end_y = basin.bounds
    u, v = np.meshgrid(np.arange(x + step / 2, end_x, step),
                       np.arange(y + step / 2, end_y, step))
    mask = shp.contains_xy(basin.buffer(-10 / scale), u, v)
    return np.column_stack((u[mask], v[mask]))[None, :, :]


def choose(levels, reference, published, shore, crest):
    # 湖内と堤体付近の推定値が食い違うときは自動採用しない。
    if levels:
        source, value = levels[0]
        if (reference is None or abs(value - reference) > 1
                or any(abs(v - value) > 1 for _, v in levels)):
            raise ValueError("高精細タイルとダム付近の水位が一致しません")
    else:
        if published is None:
            raise ValueError("高精細タイルでも水位未確定")
        if not np.isfinite(shore) or abs(shore - published) > 5:
            raise ValueError("岸線中央値と公表水位の差が 5 m 超または岸線不明")
        source, value = "normal_pool", published
    if not 0 <= value < crest:
        raise ValueError("水面標高が負または天端以上")
    return source, value


def cut_rivers(basin, label, scale, confirmed=False):
    # 両方の高精細タイルで水位を確認できた場合は幅 40 m の湖面も残す。
    radius = (20 if confirmed else 30) / scale
    core = basin.buffer(-radius, quad_segs=3)
    return connected(basin.intersection(core.buffer(2 * radius, quad_segs=3)), label)


def recover(job):
    key, info, dam = job
    _, name, x, y = national.site_from_key(key, info["name"])
    label = shp.Point(x, y)
    scale = national.metric(label)
    audit = {}
    for radius in (1, 2, 4):
        water, walls, _ = national.nearby(label, radius)
        basin = connected(water, label)
        if basin is None:
            return None, audit, "注記が水域外"
        basin = national.trim_inflows(basin, label)
        bounds = shp.box((x // gen.SIDE - radius) * gen.SIDE + 1,
                         (y // gen.SIDE - radius) * gen.SIDE + 1,
                         (x // gen.SIDE + radius + 1) * gen.SIDE - 1,
                         (y // gen.SIDE + radius + 1) * gen.SIDE - 1)
        if bounds.contains(basin):
            break
    else:
        return None, audit, "探索端"
    if walls.is_empty or walls.distance(basin) * scale > 30:
        return None, audit, "堤体が離れています"
    coords = samples(basin, scale)
    levels = []
    for layer, zoom in (("DEM5A", 15), ("DEM1A", 17)):
        value = flat_level(national.heights(coords, layer, zoom))
        audit[layer] = value
        if value is not None:
            levels.append((layer.lower() + "_png", value))
    rim = shp.LineString(basin.exterior)
    edge = shp.get_coordinates(rim.interpolate(np.arange(600) / 600, normalized=True))
    z = national.heights(edge[None, :, :], "DEM10B", 14)
    shore = float(np.nanmedian(z)) if np.isfinite(z).sum() >= 300 else np.nan
    audit["岸線"] = round(shore, 1)
    try:
        source, value = choose(levels, dam.get("water"), info.get("levelM"), shore,
                               dam["point"]["elevationM"])
    except ValueError as error:
        return None, audit, str(error)
    lake = cut_rivers(basin, label, scale, confirmed=len(levels) == 2)
    if lake is None:
        return None, audit, "流入部を除くと注記が水域外"
    audit["除外面積"] = round((basin.area - lake.area) * scale**2)
    point = gen.point(key, name, "lake", value, lake)
    point["provenance"]["elevationSource"] = source
    return point, audit, "収録"


def complete(rows, accepted, sites, archive, dem, workers, fetch, report):
    pending = {r["key"]: r for r in rows if r.get("error") == gen.NO_LEVEL}
    dams = {r["key"]: r for r in accepted if r["point"]["type"] == "dam"}
    lakes = [shape(r["point"]["labelGeometry"]) for r in accepted if r["point"]["type"] == "lake"]
    jobs = []
    for key, info in sites.get("levelChecks", {}).items():
        if key not in pending or key in sites["review"] or info["dam"] not in dams:
            continue
        dam = dams[info["dam"]]
        if pending[key]["name"] != info["name"] or dam["name"] != info["damName"]:
            raise ValueError(f"水位確認対象の注記が一致しません: {key}")
        jobs.append((key, info, dam))
    with ProcessPoolExecutor(workers, initializer=national.init,
                             initargs=(archive, dem, True, fetch)) as pool, \
            report.open("w", encoding="utf-8-sig", newline="") as file:
        writer = csv.writer(file)
        writer.writerow(["湖沼", "ダム", "判定", "DEM5A", "DEM1A", "公表水位", "岸線中央値",
                         "除外面積(m²)", "収録面積(m²)", "標高(m)", "資料"])
        for (key, info, dam), (point, audit, reason) in zip(jobs, pool.map(recover, jobs)):
            if point:
                geom = shape(point["labelGeometry"])
                if not national.matches_dam(point, dam["point"]):
                    reason = "堤頂線から 30 m 超"
                elif any(geom.intersects(p) and geom.intersection(p).area > 0 for p in lakes):
                    reason = "既存の湖と重複"
                else:
                    lakes.append(geom)
                    row = pending[key]
                    del row["error"]
                    row.update(point=point, area=point["areaM2"] / 1e6, damName=dam["name"])
            result = pending[key].get("point", {})
            writer.writerow([info["name"], dam["name"], reason, audit.get("DEM5A"),
                             audit.get("DEM1A"), info.get("levelM"), audit.get("岸線"),
                             audit.get("除外面積"), result.get("areaM2"), result.get("elevationM"),
                             info.get("url")])
