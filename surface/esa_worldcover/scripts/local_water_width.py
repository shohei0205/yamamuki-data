"""隣接タイルを含めた局所的な水域の幅で、粗いレベルに残す範囲を決める。"""

import argparse
from collections import defaultdict
from concurrent.futures import ProcessPoolExecutor
from contextlib import closing
from datetime import datetime, timezone
from functools import lru_cache, partial
import gzip
import json
from pathlib import Path
import shutil
import sqlite3
import tempfile

import mapbox_vector_tile as mvt
from mapbox_vector_tile.decoder import TileData
import numpy as np
import shapely
from shapely import affinity
from shapely.geometry import box

from filter_water_vector_lods import assemble, empty_tile, transfer, width_limits
from rebuild_water_vector_lods import LAYER, OPTIONS, REFERENCE_PIXELS, polygons
from retain_water_vertices import (
    COAST_MATCH_GRID, COAST_MAX_ZOOM, COAST_PIXELS, coastline, simplify_marine, simplify_vertices,
)

# 幅は 512 ピクセルで表示したときの長さを基準にする。
MIN_WIDTH_PIXELS = 0.16
SOURCE_EXTENT = 16384
_connection = None
_layer_keys = None


def initialize(path, keys, coast_init):
    global _connection, _layer_keys
    _connection = sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)
    _layer_keys = keys
    if coast_init is not None:
        coast_init()


@lru_cache(maxsize=36)
def source_geometry(x, y, finest):
    row = _connection.execute(
        "SELECT payload FROM surface_vector_tiles WHERE dataset_key=? AND layer_key=? AND z=? AND x=? AND y=?",
        (*_layer_keys, finest, x, y),
    ).fetchone()
    if row is None:
        return np.empty(0, dtype=object)
    layer = mvt.decode(gzip.decompress(row[0]), default_options=OPTIONS)[LAYER]
    if layer["extent"] != SOURCE_EXTENT:
        raise ValueError("最詳細タイルの座標範囲が一致しません")
    features = shapely.from_geojson(json.dumps({"type": "FeatureCollection", "features": layer["features"]}))
    parts = shapely.get_parts(shapely.get_parts(features))
    return parts[(shapely.get_type_id(parts) == 3) & shapely.is_valid(parts)]


def neighborhood(x, y, finest, halo):
    core = source_geometry(x, y, finest)
    nearby = list(core)
    for dx, dy in ((-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)):
        source = source_geometry(x + dx, y + dy, finest)
        if not len(source):
            continue
        extent = SOURCE_EXTENT
        bounds = box(extent - halo if dx < 0 else 0, extent - halo if dy < 0 else 0,
                     halo if dx > 0 else extent, halo if dy > 0 else extent)
        clipped = shapely.intersection(source[shapely.intersects(source, bounds)], bounds)
        nearby.extend(affinity.translate(p, dx * extent, dy * extent)
                      for p in clipped if not p.is_empty and p.area > 0)
    return core, shapely.union_all(nearby)


def width_guide(water, minimum):
    radius = minimum / 2
    # 水域に収まる円の中心範囲を求め、中心から元の半径までを表示候補にする。
    centers = water.buffer(-radius, quad_segs=4)
    return centers.buffer(radius + min(2., radius * 0.03), quad_segs=4)


def triangle_probes(triangles, extent):
    vertices = shapely.get_coordinates(triangles).reshape(-1, 4, 2)[:, :3]
    following = np.roll(vertices, -1, axis=1)
    edge = (vertices == following) & ((vertices == 0) | (vertices == extent))
    index, side = np.nonzero(edge.any(axis=2))
    probes = vertices.mean(axis=1)
    probes[index] = (vertices[index, side] + following[index, side]) * 0.5
    return shapely.points(probes)


def select_parts(geometry, guide, cache, extent):
    if guide.is_empty:
        return []
    # 十分な幅がある面はそのまま使い、幅が途中で変わる面だけを分ける。
    inside = shapely.covers(guide, geometry)
    touching = shapely.intersects(guide, geometry)
    result = list(geometry[inside])
    shapely.prepare(guide)
    for index in np.flatnonzero(touching & ~inside):
        if index not in cache:
            triangles = shapely.get_parts(shapely.constrained_delaunay_triangles(geometry[index]))
            cache[index] = triangles, triangle_probes(triangles, extent)
        triangles, probes = cache[index]
        selected = triangles[shapely.covers(guide, probes)]
        if len(selected):
            result.extend(polygons(shapely.coverage_union_all(selected)))
    return result


def encode_parts(z, x, y, finest, parts):
    step = 1 << (finest - z)
    encoded = mvt.encode(
        {"name": LAYER, "features": [{"geometry": p, "properties": {}} for p in parts]},
        default_options={**OPTIONS, "extents": SOURCE_EXTENT},
    )
    source = TileData(encoded).tile
    tile, target = empty_tile(source, SOURCE_EXTENT * step)
    for feature in source.layers[0].features:
        transfer(feature, target.features.add(), x % step * SOURCE_EXTENT, y % step * SOURCE_EXTENT)
    return ((z, x // step, y // step), gzip.compress(tile.SerializeToString(), compresslevel=1, mtime=0))


def generate(item):
    x, y, first, finest = item
    limits = width_limits(finest, SOURCE_EXTENT, first, MIN_WIDTH_PIXELS)
    original, water = neighborhood(x, y, finest, max(limits.values()) + 4)
    cache = {}
    coast = rivers = None
    result = []
    for z, minimum in limits.items():
        selected = select_parts(original, width_guide(water, minimum), cache, SOURCE_EXTENT)
        if not selected:
            continue
        step = 1 << (finest - z)
        pixel = SOURCE_EXTENT * step / REFERENCE_PIXELS
        simplified = simplify_vertices(np.asarray(selected), SOURCE_EXTENT, pixel)
        if coastline.reader is not None and z <= COAST_MAX_ZOOM:
            if coast is None:
                coast, rivers = coastline.reference_indexes(x, y)
            if coast is not None:
                for index, part in enumerate(selected):
                    candidate = simplify_marine(part, coast, rivers, SOURCE_EXTENT, pixel)
                    if candidate is None:
                        candidate = coastline.simplify_polygon(
                            part, coast, (0, 0), COAST_PIXELS * pixel, COAST_MATCH_GRID)
                    if (candidate is not None and
                            shapely.get_num_coordinates(candidate) < shapely.get_num_coordinates(simplified[index])):
                        simplified[index] = candidate
        result.append(encode_parts(z, x, y, finest, simplified))
    return result


def build(source, output, workers, coast_init=None):
    if output.exists():
        raise FileExistsError(output)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        work = Path(temporary) / output.name
        shutil.copyfile(source, work)
        with closing(sqlite3.connect(work)) as db, db:
            keys = db.execute("SELECT dataset_key,layer_key FROM surface_layers WHERE id='water-vector'").fetchone()
            levels = [z for z, in db.execute(
                "SELECT z FROM surface_levels WHERE dataset_key=? AND layer_key=? ORDER BY z", keys)]
            if len(levels) < 2 or levels != list(range(levels[0], levels[-1] + 1)):
                raise ValueError("連続した水域レベルが必要です")
            first, finest = levels[0], levels[-1]
            rows = db.execute(
                "SELECT x,y FROM surface_vector_tiles WHERE dataset_key=? AND layer_key=? AND z=? ORDER BY x,y",
                (*keys, finest),
            ).fetchall()
            blocks = defaultdict(list)
            with ProcessPoolExecutor(max_workers=workers, initializer=initialize,
                                     initargs=(source.resolve(), keys, coast_init)) as pool:
                jobs = ((x, y, first, finest) for x, y in rows)
                for count, result in enumerate(pool.map(generate, jobs, chunksize=8), start=1):
                    for key, body in result:
                        blocks[key].append(body)
                    if count % 512 == 0 or count == len(rows):
                        print(f"z{finest}: {count}/{len(rows)} tiles", flush=True)
                db.execute("DELETE FROM surface_vector_tiles WHERE dataset_key=? AND layer_key=? AND z<?",
                           (*keys, finest))
                for z in levels[:-1]:
                    tiles = sorted(key for key in blocks if key[0] == z)
                    if not tiles:
                        raise ValueError(f"z{z} の水域がありません")
                    rows = pool.map(assemble, ((key, blocks.pop(key)) for key in tiles), chunksize=2)
                    db.executemany("INSERT INTO surface_vector_tiles VALUES (?,?,?,?,?,?)",
                                   ((*keys, *row) for row in rows))
                    print(f"z{z}: {len(tiles)} tiles", flush=True)
            metadata, = db.execute("SELECT metadata_json FROM datasets WHERE dataset_key=?", (keys[0],)).fetchone()
            metadata = json.loads(metadata)
            for name in ("overviewWaterGrid", "overviewWaterContour"):
                metadata.pop(name, None)
            metadata["waterVectorLod"] = {
                "sourceZoom": finest, "coordinateGrid": "finest", "referencePixels": REFERENCE_PIXELS,
                "selection": "local-width-neighborhood", "minimumWidthPixels": MIN_WIDTH_PIXELS,
                "coastSimplificationPixels": COAST_PIXELS if coast_init else None,
            }
            db.execute("UPDATE datasets SET metadata_json=?,data_version=? WHERE dataset_key=?",
                       (json.dumps(metadata, ensure_ascii=False),
                        datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ"), keys[0]))
        with closing(sqlite3.connect(work)) as db:
            db.execute("VACUUM")
        work.rename(output.resolve())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--coast-pmtiles", type=Path)
    args = parser.parse_args()
    build(args.source, args.output, args.jobs,
          partial(coastline.init, args.coast_pmtiles) if args.coast_pmtiles else None)
