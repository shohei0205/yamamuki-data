"""広域の水域面から、地理院の海岸線に沿う頂点だけを間引く。"""

import argparse
from concurrent.futures import ProcessPoolExecutor
from contextlib import closing
from datetime import datetime, timezone
from functools import lru_cache
import gzip
import json
import math
import mmap
from pathlib import Path
import shutil
import sqlite3
import tempfile

import mapbox_vector_tile as mvt
from mapbox_vector_tile.decoder import TileData
import numpy as np
from pmtiles.reader import Reader
from pmtiles.tile import Compression, TileType
import shapely
from shapely.geometry import LineString, Polygon, shape

OPTIONS = {"y_coord_down": True}
SOURCE_EXTENT = 16384
FINEST = 12
MATCH_GRID_UNITS = 10
TOLERANCE_PIXELS = 0.55
REFERENCE_PIXELS = 512
WORLD_METRES = 40075016.686
RIVER_WIDTH_LIMIT_METRES = 60
OMIT_RIVER_WIDTH_METRES = {5: 58, 6: 55, 7: 48}
ROUND_GRID_UNITS = {5: 32, 6: 16, 7: 8}
reader = None


def open_pmtiles(path):
    with path.open("rb") as stream:
        archive = mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ)
    source = Reader(lambda offset, size: archive[offset:offset + size])
    header = source.header()
    if (header["tile_type"] != TileType.MVT or header["tile_compression"] != Compression.GZIP
        or not header["min_zoom"] <= 14 <= header["max_zoom"]):
        raise ValueError("z14 の gzip 圧縮 MVT を含む PMTiles が必要です")
    return source


def init(source):
    global reader
    reader = open_pmtiles(source)


@lru_cache(maxsize=64)
def reference_indexes(x, y):
    lines = {"Cstline": [], "RvrCL": []}
    for dx in range(4):
        for dy in range(4):
            blob = reader.get(14, x * 4 + dx, y * 4 + dy)
            if blob is None:
                continue
            data = TileData(gzip.decompress(blob), default_options=OPTIONS)
            for i in reversed(range(len(data.tile.layers))):
                if data.tile.layers[i].name not in lines:
                    del data.tile.layers[i]
            side = SOURCE_EXTENT // 4
            for name, layer in data.get_message().items():
                scale = side / layer["extent"]
                for feature in layer["features"]:
                    if name == "RvrCL" and feature["properties"].get("vt_code") == 5322:
                        continue
                    line = shapely.affinity.affine_transform(shape(feature["geometry"]),
                                                            (scale, 0, 0, scale, dx * side, dy * side))
                    lines[name].append(line)
    return tuple(shapely.STRtree(items) if items else None for items in lines.values())


def near_lines(coords, coast, match_grid):
    matches = np.zeros(len(coords), dtype=bool)
    pairs = coast.query(shapely.points(coords), predicate="dwithin", distance=match_grid)
    if pairs.size:
        matches[pairs[0]] = True
    return matches


def simplify_ring(ring, coast, origin, tolerance, match_grid):
    xy = np.asarray(ring.coords)[:-1]
    if len(xy) < 4:
        return ring.coords

    local = xy - origin
    if coast is None:
        pinned = np.zeros(len(xy), dtype=bool)
    else:
        samples = np.concatenate((local, (local + np.roll(local, -1, axis=0)) / 2))
        at_vertex, at_midpoint = np.split(near_lines(samples, coast, match_grid), 2)
        edge_match = at_vertex & np.roll(at_vertex, -1) & at_midpoint
        # 海岸線から外れる辺に接する頂点を固定する。
        pinned = ~(edge_match & np.roll(edge_match, 1))
    # 元の z12 タイル境界を固定する。
    pinned |= ((local == 0) | (local == SOURCE_EXTENT)).any(axis=1)
    if pinned.all():
        return ring.coords
    if pinned.sum() < 2:
        pinned[0] = True
        pinned[len(xy) // 2] = True
    anchors = np.flatnonzero(pinned)
    first = int(anchors[0])
    loop = np.concatenate((xy, xy[:first + 1]))
    positions = [*anchors, first + len(xy)]
    reduced = []
    for left, right in zip(positions, positions[1:]):
        segment = loop[left:right + 1]
        if len(segment) > 2:
            line = LineString(segment).simplify(tolerance, preserve_topology=False)
            candidate = np.asarray(line.coords)
            # 境界から内側に入って元の境界へ戻る輪郭を、境界上の弦に変えない。
            for axis in range(2):
                if (segment[0, axis] == segment[-1, axis]
                    and (segment[0, axis] - origin[axis]) % SOURCE_EXTENT == 0
                    and np.any(segment[:, axis] != segment[0, axis])
                    and np.all(candidate[:, axis] == segment[0, axis])):
                    farthest = int(np.argmax(np.abs(segment[:, axis] - segment[0, axis])))
                    candidate = segment[[0, farthest, -1]]
            segment = candidate
        reduced.extend(segment[:-1])
    if len(reduced) < 3:
        return ring.coords
    return [*reduced, reduced[0]]


def simplify_polygon(geometry, coast, origin, tolerance, match_grid=MATCH_GRID_UNITS):
    # 島や中州を削除せず、海岸線に対応する輪郭の頂点だけを選別する。
    exterior = simplify_ring(geometry.exterior, coast, origin, tolerance, match_grid)
    holes = [simplify_ring(ring, coast, origin, tolerance, match_grid) for ring in geometry.interiors]
    if len(exterior) + sum(map(len, holes)) >= (
        len(geometry.exterior.coords) + sum(len(ring.coords) for ring in geometry.interiors)
    ):
        return None
    candidate = Polygon(exterior, holes)
    if not candidate.is_valid or not 0.75 * geometry.area <= candidate.area <= 1.25 * geometry.area:
        return None
    return candidate


def narrow_river_width(geometry, rivers, origin, child_y):
    if rivers is None:
        return None
    local = shapely.affinity.translate(geometry, -origin[0], -origin[1])
    latitude = math.atan(math.sinh(math.pi * (1 - 2 * (child_y + 0.5) / (1 << FINEST))))
    metres = WORLD_METRES * math.cos(latitude) / ((1 << FINEST) * SOURCE_EXTENT)
    nearby = rivers.query(local, predicate="intersects")
    if not len(nearby):
        return None
    circle = shapely.maximum_inscribed_circle(local, tolerance=1)
    width = 2 * circle.length
    if not width or width * metres >= RIVER_WIDTH_LIMIT_METRES - 2:
        return None
    overlap = shapely.intersection(rivers.geometries[nearby], local)
    if shapely.union_all(overlap).length * metres < 15:
        return None
    return width, width * metres


def narrow_river_tolerance(geometry, rivers, origin, child_y, z, tolerance):
    width = narrow_river_width(geometry, rivers, origin, child_y)
    # 細い川を横切る弦で流路が潰れないように、川幅による上限をかける。
    return None if width is None else min(tolerance, width[0] * {5: 0.33, 6: 0.25, 7: 0.16}[z])


def can_omit_river(geometry, origin, width_metres, z):
    left, top, right, bottom = geometry.bounds
    # 境界に掛かる区間は、隣のタイルの河川との接続を保つ。
    return (width_metres < OMIT_RIVER_WIDTH_METRES[z]
            and left > origin[0] and right < origin[0] + SOURCE_EXTENT
            and top > origin[1] and bottom < origin[1] + SOURCE_EXTENT)


def rounded_ring(ring, origin, step):
    xy = np.asarray(ring.coords)[:-1]
    local = xy - origin
    snapped = np.rint(local / step) * step
    # 既存の継ぎ目を動かさず、丸めで新しい接触も作らない。
    pinned = ((local == 0) | (local == SOURCE_EXTENT)
              | (snapped == 0) | (snapped == SOURCE_EXTENT)).any(axis=1)
    snapped[pinned] = local[pinned]
    snapped = snapped[np.any(snapped != np.roll(snapped, 1, axis=0), axis=1)]
    if len(snapped) < 3:
        return None
    before = snapped - np.roll(snapped, 1, axis=0)
    after = np.roll(snapped, -1, axis=0) - snapped
    cross = before[:, 0] * after[:, 1] - before[:, 1] * after[:, 0]
    # 直線上で前後の辺が同じ方向に伸びる中間頂点を落とす。
    boundary = ((snapped == 0) | (snapped == SOURCE_EXTENT)).any(axis=1)
    kept = snapped[(cross != 0) | (np.sum(before * after, axis=1) <= 0) | boundary]
    if len(kept) < 3:
        return None
    return kept + origin


def round_polygon(geometry, origin, step):
    rings = [rounded_ring(ring, origin, step)
             for ring in (geometry.exterior, *geometry.interiors)]
    if any(ring is None for ring in rings):
        return None
    candidate = Polygon(rings[0], rings[1:])
    if not candidate.is_valid or not 0.92 * geometry.area <= candidate.area <= 1.08 * geometry.area:
        return None
    return candidate


def simplify_tile(job):
    z, x, y, blob, tolerance_pixels, match_grid, simplify_rivers, omit_and_round = job
    data = TileData(gzip.decompress(blob), default_options=OPTIONS)
    layer = data.tile.layers[0]
    features = data.get_message()["water"]["features"]
    if len(features) != len(layer.features) or layer.extent != SOURCE_EXTENT << (FINEST - z):
        raise ValueError("最詳細段と同じ座標格子の水域が必要です")
    tolerance = tolerance_pixels * layer.extent / REFERENCE_PIXELS
    origin_tile = np.array([x, y]) * (1 << (FINEST - z))
    changed = removed = river_changed = river_removed = 0
    omit = []
    for index, (raw, feature) in enumerate(zip(layer.features, features)):
        if feature["geometry"]["type"] != "Polygon":
            continue
        geometry = shape(feature["geometry"])
        bounds = np.array(geometry.bounds).reshape(2, 2)
        child = np.floor(bounds.mean(axis=0) / SOURCE_EXTENT).astype(int)
        origin = child * SOURCE_EXTENT
        if (bounds[0] < origin).any() or (bounds[1] > origin + SOURCE_EXTENT).any():
            continue
        coast, rivers = reference_indexes(*(origin_tile + child))
        change = None
        is_river = False
        if omit_and_round:
            if coast is None:
                width = narrow_river_width(geometry, rivers, origin, origin_tile[1] + child[1])
                if width is not None and can_omit_river(geometry, origin, width[1], z):
                    omit.append(index)
                    removed += len(raw.geometry)
                    river_removed += len(raw.geometry)
                    continue
            change = round_polygon(geometry, origin, ROUND_GRID_UNITS[z])
        elif coast is not None:
            for limit in (tolerance, tolerance / 2):
                change = simplify_polygon(geometry, coast, origin, limit, match_grid)
                if change is not None:
                    break
        # 海岸と分類できるタイルは河口を含むため、河川としての追加簡略化を行わない。
        elif simplify_rivers:
            limit = narrow_river_tolerance(geometry, rivers, origin, origin_tile[1] + child[1], z, tolerance)
            if limit is not None:
                change = simplify_polygon(geometry, None, origin, limit, match_grid)
                is_river = change is not None
        if change is None:
            continue
        packed = mvt.encode({"name":"water","features":[{"geometry":change,"properties":{}}]},
                            default_options={**OPTIONS,"extents":layer.extent})
        encoded = TileData(packed).tile.layers[0].features
        if len(encoded) != 1 or len(encoded[0].geometry) > len(raw.geometry):
            continue
        difference = len(raw.geometry) - len(encoded[0].geometry)
        removed += difference
        if is_river:
            river_changed += 1
            river_removed += difference
        raw.geometry[:] = encoded[0].geometry
        changed += 1
    for index in reversed(omit):
        del layer.features[index]
    if changed or omit:
        blob = gzip.compress(data.tile.SerializeToString(), compresslevel=6, mtime=0)
    return z, x, y, blob, changed, removed, river_changed, river_removed, len(omit)


def rebuild(source, output, archive, workers, initializer=init,
            tolerance_pixels=TOLERANCE_PIXELS, match_grid=MATCH_GRID_UNITS, simplify_rivers=False, omit_and_round=False):
    if output.exists():
        raise FileExistsError(output)
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        workfile = Path(temp) / output.name
        shutil.copyfile(source, workfile)
        with closing(sqlite3.connect(workfile)) as db, db, ProcessPoolExecutor(
            max_workers=workers, initializer=initializer, initargs=(archive,),
        ) as pool:
            dataset, layer = db.execute(
                "SELECT dataset_key,layer_key FROM surface_layers WHERE id='water-vector'"
            ).fetchone()
            for z in (7, 6, 5):
                rows = db.execute("SELECT z,x,y,payload FROM surface_vector_tiles WHERE dataset_key=? AND layer_key=? AND z=?",
                                  (dataset, layer, z)).fetchall()
                jobs = ((*row, tolerance_pixels, match_grid, simplify_rivers, omit_and_round) for row in rows)
                for zz, x, y, payload, changed, removed, rivers, river_commands, omitted in pool.map(simplify_tile, jobs):
                    if changed or omitted:
                        db.execute("UPDATE surface_vector_tiles SET payload=? WHERE dataset_key=? AND layer_key=? AND z=? AND x=? AND y=?",
                                   (payload,dataset,layer,zz,x,y))
                    print(f"z{zz} {x}/{y}: {changed} faces, {removed} commands removed"
                          f" (rivers: {rivers} faces, {river_commands} commands, {omitted} faces omitted)", flush=True)
            metadata, = db.execute("SELECT metadata_json FROM datasets WHERE dataset_key=?", (dataset,)).fetchone()
            metadata = json.loads(metadata)
            metadata["coastSimplification"] = {"minZoom":5,"maxZoom":7,"matchGridUnits":match_grid,
                                               "tolerancePixels":tolerance_pixels,"referencePixels":REFERENCE_PIXELS,
                                               "simplifyNarrowRivers":simplify_rivers}
            if omit_and_round:
                metadata["coastSimplification"].update({"omitRiverWidthMetres": OMIT_RIVER_WIDTH_METRES,
                                                         "roundGridUnits": ROUND_GRID_UNITS})
            version = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
            db.execute("UPDATE datasets SET data_version=?,metadata_json=? WHERE dataset_key=?",
                       (version,json.dumps(metadata,ensure_ascii=False),dataset))
        with closing(sqlite3.connect(workfile)) as db:
            db.execute("VACUUM")
        workfile.rename(output.resolve())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source",type=Path)
    parser.add_argument("output",type=Path)
    parser.add_argument("coast_pmtiles",type=Path)
    parser.add_argument("--jobs",type=int,default=4)
    parser.add_argument("--tolerance-px",type=float,default=TOLERANCE_PIXELS)
    parser.add_argument("--coast-match-grid",type=float,default=MATCH_GRID_UNITS)
    parser.add_argument("--simplify-narrow-rivers",action="store_true")
    parser.add_argument("--omit-and-round",action="store_true")
    args = parser.parse_args()
    if any(not math.isfinite(value) or value <= 0 for value in (args.tolerance_px, args.coast_match_grid)):
        parser.error("許容差と照合距離は正の有限値にしてください")
    rebuild(args.source,args.output,args.coast_pmtiles,args.jobs,
            tolerance_pixels=args.tolerance_px,match_grid=args.coast_match_grid,
            simplify_rivers=args.simplify_narrow_rivers,omit_and_round=args.omit_and_round)


if __name__ == "__main__":
    main()
