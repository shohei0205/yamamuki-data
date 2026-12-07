"""水域面の幅で、最詳細の水域ベクトル SQLite から広域レベルを作る。"""

import argparse
from collections import defaultdict
from concurrent.futures import ProcessPoolExecutor
from contextlib import closing
from datetime import datetime, timezone
import gzip
import json
import math
from pathlib import Path
import shutil
import sqlite3
import tempfile

from mapbox_vector_tile.decoder import TileData
import numpy as np
import shapely

REFERENCE_PIXELS = 512
WORLD_METRES = 40075016.686
OPTIONS = {"y_coord_down": True}


def width_limits(finest, extent, first_zoom, min_pixels, overview_pixels=None):
    return {
        z: extent * (1 << (finest - z)) / REFERENCE_PIXELS *
           (overview_pixels if overview_pixels is not None and z <= 7 else min_pixels)
        for z in range(first_zoom, finest)
    }


def empty_tile(source, extent):
    tile = type(source)()
    layer = tile.layers.add()
    layer.name = "water"
    layer.version = 2
    layer.extent = extent
    return tile, layer


def transfer(feature, destination, offset_x, offset_y):
    destination.CopyFrom(feature)
    # MVT は最初の MoveTo だけがタイル原点からの差分。以降は頂点間の相対座標。
    if destination.geometry[0] != 9:
        raise ValueError("水域の先頭座標が不正です")
    for axis, offset in enumerate((offset_x, offset_y), start=1):
        value = destination.geometry[axis]
        coordinate = (value >> 1) ^ -(value & 1)
        if coordinate < 0:
            raise ValueError("水域がタイルの外に出ています")
        destination.geometry[axis] = 2 * (coordinate + offset)


def classify_features(job):
    x, y, body, finest, first_zoom, minimum, overview, river_width = job
    decoded = TileData(gzip.decompress(body), default_options=OPTIONS)
    input_layer = decoded.tile.layers[0]
    if input_layer.name != "water":
        raise ValueError("water レイヤーがありません")
    extent = input_layer.extent
    limits = width_limits(finest, extent, first_zoom, minimum, overview)
    if river_width is not None and extent != 16384:
        raise ValueError("河川の接続には extent 16384 の最詳細タイルが必要です")
    metres = metres_per_unit(finest, y, extent)
    if river_width is not None:
        limits = {z: min(value, river_width / metres * 2 ** (-(z - first_zoom) / 3))
                  for z, value in limits.items()}

    # 最小幅を満たす円が入らない面は、内接円を求める前に除外する。
    features = decoded.get_message()["water"]["features"]
    if len(features) != len(input_layer.features):
        raise ValueError("MVT の地物数が一致しません")
    geometry = shapely.get_parts(shapely.from_geojson(
        json.dumps({"type": "FeatureCollection", "features": features})))
    bounds = shapely.bounds(geometry)
    shortest = np.minimum(bounds[:, 2] - bounds[:, 0], bounds[:, 3] - bounds[:, 1])
    smallest = min(limits.values())
    possible = np.flatnonzero((shortest >= smallest) & (shapely.area(geometry) >= np.pi * (smallest / 2)**2))
    widths = 2 * shapely.length(shapely.maximum_inscribed_circle(geometry[possible], tolerance=4))
    first_levels = np.full(len(features), finest, dtype=np.uint8)
    for z, threshold in reversed(limits.items()):
        first_levels[possible[widths >= threshold]] = z
    edges = [[], [], [], []]
    if river_width is not None:
        for i, (axis, line_coord) in enumerate(((0, 0), (1, 0), (0, extent), (1, extent))):
            along = 1 - axis
            touching = np.flatnonzero(bounds[:, axis + (2 if i >= 2 else 0)] == line_coord)
            ends = [[0, 0], [extent, extent]]
            for end in ends:
                end[axis] = line_coord
            edge = shapely.LineString(ends)
            for index, intersection in zip(touching, shapely.intersection(geometry[touching], edge)):
                for line in shapely.get_parts(intersection):
                    if line.geom_type != "LineString" or line.is_empty:
                        continue
                    coords = shapely.get_coordinates(line)[:, along]
                    lo, hi = float(coords.min()), float(coords.max())
                    if (hi - lo) * metres >= 15:
                        edges[i].append((lo, hi, int(index)))
    return (x, y), first_levels, edges


def encode_selected(job):
    x, y, body, finest, first_zoom, first_levels = job
    source = TileData(gzip.decompress(body)).tile
    input_layer = source.layers[0]
    extent = input_layer.extent
    result = []
    for z in range(first_zoom, finest):
        selected = np.flatnonzero(first_levels <= z)
        if not len(selected):
            continue
        step = 1 << (finest - z)
        tile, layer = empty_tile(source, extent * step)
        for index in selected:
            transfer(input_layer.features[int(index)], layer.features.add(), x % step * extent, y % step * extent)
        result.append((z, x // step, y // step, gzip.compress(tile.SerializeToString(), compresslevel=3, mtime=0)))
    return result


def wide_features(job):
    x, y, body, finest, first_zoom, minimum, *overview = job
    _, first_levels, _ = classify_features((x, y, body, finest, first_zoom, minimum, next(iter(overview), None), None))
    return encode_selected((x, y, body, finest, first_zoom, first_levels))


def metres_per_unit(zoom, y, extent):
    latitude = math.atan(math.sinh(math.pi * (1 - 2 * (y + 0.5) / (1 << zoom))))
    return WORLD_METRES * math.cos(latitude) / ((1 << zoom) * extent)


def connected_levels(tiles, edges, finest, minimum_edge_metres=15):
    # 面の共有部分に十分な幅がある場合だけ、隣のタイルの面へ同じLODを伝える。
    parent = {}
    ranks = {}
    def root(key):
        parent.setdefault(key, key)
        while parent[key] != key:
            parent[key] = parent[parent[key]]
            key = parent[key]
        return key

    def connect(a, b):
        a, b = root(a), root(b)
        if a == b:
            return
        if ranks.get(a, 0) < ranks.get(b, 0):
            a, b = b, a
        if ranks.get(a, 0) == ranks.get(b, 0):
            ranks[a] = ranks.get(a, 0) + 1
        parent[b] = a

    for (x, y), boundaries in edges.items():
        for edge, neighbor, other_edge in ((2, (x + 1, y), 0), (3, (x, y + 1), 1)):
            if neighbor not in edges:
                continue
            left = sorted(boundaries[edge])
            right = sorted(edges[neighbor][other_edge])
            cutoff = minimum_edge_metres / min(metres_per_unit(finest, y, 16384), metres_per_unit(finest, neighbor[1], 16384))
            i = j = 0
            while i < len(left) and j < len(right):
                lo, hi, index = left[i]
                other_lo, other_hi, other_index = right[j]
                if min(hi, other_hi) - max(lo, other_lo) >= cutoff:
                    connect((x, y, index), (*neighbor, other_index))
                if hi <= other_hi:
                    i += 1
                else:
                    j += 1

    coarsest = {}
    for x, y, index in parent:
        key = root((x, y, index))
        coarsest[key] = min(coarsest.get(key, finest), tiles[x, y][index])
    promoted = 0
    for x, y, index in parent:
        level = coarsest[root((x, y, index))]
        promoted += int(tiles[x, y][index] > level)
        tiles[x, y][index] = level
    return promoted

def assemble(job):
    key, blocks = job
    first = TileData(gzip.decompress(blocks[0])).tile
    tile, layer = empty_tile(first, first.layers[0].extent)
    layer.features.extend(first.layers[0].features)
    for block in blocks[1:]:
        part = TileData(gzip.decompress(block)).tile.layers[0]
        if part.extent != layer.extent:
            raise ValueError("水域タイルの座標格子が一致しません")
        layer.features.extend(part.features)
    return (*key, gzip.compress(tile.SerializeToString(), compresslevel=6, mtime=0))


def build(source, output, workers, min_pixels, overview_pixels, river_width):
    if output.exists():
        raise FileExistsError(output)
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        workfile = Path(temp) / output.name
        shutil.copyfile(source, workfile)
        with closing(sqlite3.connect(workfile)) as db, db, ProcessPoolExecutor(max_workers=workers) as pool:
            dataset, layer = db.execute(
                "SELECT dataset_key, layer_key FROM surface_layers WHERE id='water-vector'"
            ).fetchone()
            levels = [z for z, in db.execute(
                "SELECT z FROM surface_levels WHERE dataset_key=? AND layer_key=? ORDER BY z",
                (dataset, layer),
            )]
            if len(levels) < 2 or levels != list(range(levels[0], levels[-1]+1)):
                raise ValueError("連続した水域ベクトルのレベルが必要です")
            first, finest = levels[0], levels[-1]
            query = ("SELECT x,y,payload FROM surface_vector_tiles "
                     "WHERE dataset_key=? AND layer_key=? AND z=? ORDER BY x,y")
            params = (dataset, layer, finest)
            rows = db.execute(query, params)
            pieces = defaultdict(list)
            counter = 0
            if river_width is None:
                while batch := rows.fetchmany(128):
                    jobs = ((*row, finest, first, min_pixels, overview_pixels) for row in batch)
                    for result in pool.map(wide_features, jobs, chunksize=4):
                        for z, x, y, payload in result:
                            pieces[z, x, y].append(payload)
                    counter += len(batch)
                    if counter % 1024 == 0 or len(batch) < 128:
                        print(f"z{finest} を検査: {counter} タイル", flush=True)
            else:
                levels_by_tile = {}
                edges = {}
                while batch := rows.fetchmany(128):
                    jobs = ((*row, finest, first, min_pixels, overview_pixels, river_width) for row in batch)
                    for key, levels_at_tile, boundaries in pool.map(classify_features, jobs, chunksize=4):
                        levels_by_tile[key] = levels_at_tile
                        if any(boundaries):
                            edges[key] = boundaries
                    counter += len(batch)
                    if counter % 1024 == 0 or len(batch) < 128:
                        print(f"幅と境界を検査: {counter} タイル", flush=True)
                promoted = connected_levels(levels_by_tile, edges, finest)
                print(f"隣接する水域に合わせて表示を繰り上げた面: {promoted}", flush=True)
                rows = db.execute(query, params)
                while batch := rows.fetchmany(128):
                    jobs = ((*row, finest, first, levels_by_tile[row[0], row[1]]) for row in batch)
                    for result in pool.map(encode_selected, jobs, chunksize=4):
                        for z, x, y, payload in result:
                            pieces[z, x, y].append(payload)

            db.execute("DELETE FROM surface_vector_tiles WHERE dataset_key=? AND layer_key=? AND z<?",
                       (dataset, layer, finest))
            for z in range(first, finest):
                keys = sorted(key for key in pieces if key[0] == z)
                if not keys:
                    raise ValueError(f"z{z} の水域がありません")
                results = pool.map(assemble, ((key, pieces.pop(key)) for key in keys))
                db.executemany("INSERT INTO surface_vector_tiles VALUES (?,?,?,?,?,?)",
                               ((dataset, layer, *row) for row in results))
                print(f"z{z}: {len(keys)} タイル", flush=True)

            metadata, = db.execute("SELECT metadata_json FROM datasets WHERE dataset_key=?", (dataset,)).fetchone()
            metadata = json.loads(metadata)
            metadata["waterVectorLod"] = {
                "coordinateGrid": "finest",
                "selection": "maximum-inscribed-circle-diameter",
                "referencePixels": REFERENCE_PIXELS,
                "minimumWidthPixels": min_pixels,
                "overviewMinimumWidthPixels": overview_pixels,
                "sourceZoom": finest,
                "widthToleranceGridUnits": 4,
                "overviewRiverWidthMetres": river_width,
                "minimumConnectedEdgeMetres": 15 if river_width is not None else None,
            }
            version = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
            db.execute("UPDATE datasets SET metadata_json=?,data_version=? WHERE dataset_key=?",
                       (json.dumps(metadata, ensure_ascii=False), version, dataset))
        with closing(sqlite3.connect(workfile)) as db:
            db.execute("VACUUM")
        workfile.rename(output.resolve())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--min-width-px", type=float, default=1.0)
    parser.add_argument("--overview-width-px", type=float, help="z7 以下の幅のしきい値")
    parser.add_argument("--river-width-m", type=float, help="全レベルに残す水域の地上幅")
    args = parser.parse_args()
    if not np.isfinite(args.min_width_px) or args.min_width_px <= 0:
        parser.error("水域の幅は正の有限値で指定してください")
    if args.overview_width_px is not None and (
        not np.isfinite(args.overview_width_px) or args.overview_width_px < args.min_width_px
    ):
        parser.error("広域表示の幅は通常の幅以上にしてください")
    if args.river_width_m is not None and (
        not np.isfinite(args.river_width_m) or args.river_width_m <= 0
    ):
        parser.error("地上幅は正の有限値で指定してください")
    build(args.source, args.output, args.jobs, args.min_width_px, args.overview_width_px, args.river_width_m)


if __name__ == "__main__":
    main()
