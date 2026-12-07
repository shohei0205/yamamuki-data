"""水域ベクトル SQLite の最詳細 Z を使って粗いレベルを作り直す。"""

import argparse
from collections import defaultdict
from concurrent.futures import ProcessPoolExecutor
from contextlib import closing
from datetime import datetime, timezone
import gzip
from itertools import chain
import json
from pathlib import Path
import shutil
import sqlite3
import tempfile

import mapbox_vector_tile as mvt
import numpy as np
import shapely
from shapely import affinity
from shapely.geometry import MultiLineString, Polygon, box, shape

LAYER = "water"
OPTIONS = {"y_coord_down": True}
PACK_OPTIONS = {
    **OPTIONS,
    "on_invalid_geometry": mvt.encoder.on_invalid_geometry_make_valid,
}
REFERENCE_PIXELS = 512


def polygons(geometry):
    if geometry.geom_type == "Polygon":
        if not geometry.is_empty:
            yield geometry
    elif hasattr(geometry, "geoms"):
        for part in geometry.geoms:
            yield from polygons(part)


def build_parent(item):
    extent, key, children = item
    pieces = []
    for dx, dy, payload in children:
        layer = mvt.decode(gzip.decompress(payload), default_options=OPTIONS)[LAYER]
        child_extent = layer["extent"]
        if child_extent * 2 != extent:
            raise ValueError("隣接したレベルの座標格子が一致しません")
        for feature in layer["features"]:
            geometry = affinity.translate(shape(feature["geometry"]), dx * child_extent, dy * child_extent)
            if not geometry.is_valid:
                geometry = shapely.make_valid(geometry)
            pieces.extend(polygons(geometry))

    tile_edge = box(0, 0, extent, extent).boundary
    pixel = extent / REFERENCE_PIXELS
    features = []
    # 子タイルの境界から離れた面は、他の子タイルの面と接続しない。
    middle = extent / 2
    crossing = []
    interior = []
    for geometry in pieces:
        left, top, right, bottom = geometry.bounds
        group = crossing if left <= middle <= right or top <= middle <= bottom else interior
        group.append(geometry)
    water = chain(interior, polygons(shapely.disjoint_subset_union_all(crossing)))
    for geometry in water:
        # 隣接タイルに続く輪郭の交点を共有できるように、端に触れる面は保つ。
        if not geometry.intersects(tile_edge):
            left, top, right, bottom = geometry.bounds
            if geometry.area < 0.10 * pixel**2 and max(right - left, bottom - top) < 2 * pixel:
                continue
            geometry = geometry.simplify(0.35 * pixel, preserve_topology=True)
        features.append({"geometry": geometry, "properties": {}})
    if not features:
        return key, None
    body = mvt.encode({"name": LAYER, "features": features},
                      default_options={**PACK_OPTIONS, "extents": extent})
    return key, gzip.compress(body, compresslevel=6, mtime=0)


def ring_segments(ring, step):
    xy = np.asarray(ring.coords)[:-1]
    anchors = np.flatnonzero(((xy % step) == 0).any(axis=1)).tolist()
    if not anchors:
        return [np.asarray(ring.coords)]
    if len(anchors) == 1:
        anchors = sorted([anchors[0], (anchors[0] + len(xy) // 2) % len(xy)])
    first = anchors[0]
    loop = np.concatenate((xy, xy[:first + 1]))
    positions = [*anchors, first + len(xy)]
    segments = []
    for left, right in zip(positions, positions[1:]):
        segment = loop[left:right + 1]
        # 同じ境界へ戻る輪郭は、弦で置き換えて新しい境界線を作らない。
        split = set()
        for axis in range(2):
            if segment[0, axis] == segment[-1, axis] and segment[0, axis] % step == 0:
                offsets = np.abs(segment[:, axis] - segment[0, axis])
                if offsets.any():
                    split.add(int(offsets.argmax()))
        ends = [0, *sorted(split), len(segment) - 1]
        segments.extend(segment[a:b + 1] for a, b in zip(ends, ends[1:]))
    return segments


def simplify_coast(geometry, step, tolerance):
    min_hole_area = 0.1 * (tolerance / 0.55)**2
    rings = [geometry.exterior]
    rings.extend(ring for ring in geometry.interiors
                 if Polygon(ring).area >= min_hole_area
                 or ((np.asarray(ring.coords) % step) == 0).any())
    groups = [ring_segments(ring, step) for ring in rings]
    lines = MultiLineString([line for group in groups for line in group])
    area = geometry.area
    for limit in (tolerance, tolerance / 2):
        # まとめて簡略化し、別の輪郭を横切る線を作らない。
        result = lines.simplify(limit, preserve_topology=True)
        simplified = iter(shapely.get_parts(result))
        rebuilt = []
        for group in groups:
            ring = np.concatenate([np.asarray(next(simplified).coords)[:-1] for _ in group])
            if len(ring) < 3:
                break
            rebuilt.append(np.concatenate((ring, ring[:1])))
        if len(rebuilt) != len(groups):
            continue
        candidate = Polygon(rebuilt[0], rebuilt[1:])
        if candidate.is_valid and 0.75 * area <= candidate.area <= 1.25 * area:
            return candidate
    return geometry


def build_coast_parent(item):
    extent, key, children, seed_extent = item
    pixel = extent / REFERENCE_PIXELS
    features = []
    for dx, dy, payload in children:
        layer = mvt.decode(gzip.decompress(payload), default_options=OPTIONS)[LAYER]
        child_extent = layer["extent"]
        if child_extent * 2 != extent:
            raise ValueError("隣接したレベルの座標格子が一致しません")
        for feature in layer["features"]:
            source = affinity.translate(shape(feature["geometry"]), dx * child_extent, dy * child_extent)
            for geometry in polygons(source):
                left, top, right, bottom = geometry.bounds
                anchored = (np.floor(left / seed_extent) != np.floor(right / seed_extent)
                            or np.floor(top / seed_extent) != np.floor(bottom / seed_extent)
                            or any(value % seed_extent == 0 for value in geometry.bounds))
                if not anchored and geometry.area < 0.1 * pixel**2 and max(right-left, bottom-top) < 2 * pixel:
                    continue
                if geometry.is_valid:
                    geometry = simplify_coast(geometry, seed_extent, 0.55 * pixel)
                features.append({"geometry": geometry, "properties": {}})
    if not features:
        return key, None
    body = mvt.encode({"name": LAYER, "features": features},
                      default_options={**PACK_OPTIONS, "extents": extent})
    return key, gzip.compress(body, compresslevel=6, mtime=0)


def rebuild(source, output, jobs, min_zoom=None, coast_from=None):
    if output.exists():
        raise FileExistsError(output)
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        database = Path(temp) / output.name
        shutil.copyfile(source, database)
        with closing(sqlite3.connect(database)) as db, db, ProcessPoolExecutor(max_workers=jobs) as pool:
            dataset, layer = db.execute(
                "SELECT dataset_key, layer_key FROM surface_layers WHERE id='water-vector'"
            ).fetchone()
            levels = [z for z, in db.execute(
                "SELECT z FROM surface_levels WHERE dataset_key=? AND layer_key=? ORDER BY z",
                (dataset, layer),
            )]
            if not levels or levels != list(range(levels[0], levels[-1] + 1)):
                raise ValueError("連続した水域ベクトルレベルが必要です")
            start = levels[0] if min_zoom is None else min_zoom
            if start not in levels:
                raise ValueError("指定したズームが収録されていません")
            seed = levels[-1] if coast_from is None else coast_from
            if seed not in levels or seed <= start:
                raise ValueError("最初に縮小するレベルを指定してください")
            current = {(x, y): payload for x, y, payload in db.execute(
                "SELECT x,y,payload FROM surface_vector_tiles WHERE dataset_key=? AND layer_key=? AND z=?",
                (dataset, layer, seed),
            )}
            if not current:
                raise ValueError("最詳細の水域タイルがありません")
            extent = mvt.decode(gzip.decompress(next(iter(current.values()))))[LAYER]["extent"]
            seed_extent = extent
            db.execute("DELETE FROM surface_vector_tiles WHERE dataset_key=? AND layer_key=? AND z>=? AND z<?",
                       (dataset, layer, start, seed))
            for z in range(seed - 1, start - 1, -1):
                parents = defaultdict(list)
                for (x, y), payload in current.items():
                    parents[x // 2, y // 2].append((x % 2, y % 2, payload))
                extent *= 2
                work = ((extent, key, children) for key, children in sorted(parents.items()))
                if coast_from is None:
                    results = pool.map(build_parent, work)
                else:
                    results = pool.map(build_coast_parent, ((*item, seed_extent) for item in work))
                current = {key: payload for key, payload in results if payload}
                if not current:
                    raise ValueError(f"z{z} の水域がありません")
                db.executemany("INSERT INTO surface_vector_tiles VALUES (?,?,?,?,?,?)",
                               ((dataset, layer, z, x, y, payload) for (x, y), payload in current.items()))
                print(f"z{z}: {len(current)} タイル", flush=True)

            metadata, = db.execute("SELECT metadata_json FROM datasets WHERE dataset_key=?", (dataset,)).fetchone()
            metadata = json.loads(metadata)
            metadata["waterVectorLod"] = {
                "coordinateGrid": "finest",
                "minZoom": start,
                "referencePixels": REFERENCE_PIXELS,
                "simplificationPixels": 0.35 if coast_from is None else 0.55,
                "coastSeedZoom": coast_from,
                "minAreaPixelsSquared": 0.10,
                "keepLengthPixels": 2,
            }
            version = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
            db.execute("UPDATE datasets SET metadata_json=?, data_version=? WHERE dataset_key=?",
                       (json.dumps(metadata, ensure_ascii=False), version, dataset))
        with closing(sqlite3.connect(database)) as db:
            db.execute("VACUUM")
        database.rename(output.resolve())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--min-zoom", type=int, help="ここから上のレベルを作り直す")
    parser.add_argument("--coast-from", type=int, help="このレベルを起点に、境界を固定して縮小")
    args = parser.parse_args()
    rebuild(args.source, args.output, args.jobs, args.min_zoom, args.coast_from)


if __name__ == "__main__":
    main()
