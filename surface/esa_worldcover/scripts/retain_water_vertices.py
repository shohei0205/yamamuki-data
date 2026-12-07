"""最詳細の水域から幅で面を選び、元の頂点だけで広域レベルを生成する。"""

import argparse
from collections import defaultdict
from concurrent.futures import ProcessPoolExecutor
from contextlib import closing
from datetime import datetime, timezone
from functools import partial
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
from shapely.geometry import MultiLineString, Polygon, box

from filter_water_vector_lods import assemble, classify_features, connected_levels, empty_tile, transfer, width_limits
import simplify_overview_coast as coastline
from rebuild_water_vector_lods import LAYER, OPTIONS, REFERENCE_PIXELS, ring_segments

MIN_WIDTH_PIXELS = 0.25
SIMPLIFICATION_PIXELS = 0.7
CONNECTED_METRES = 1_000.0
MIN_CONNECTED_EDGE_METRES = 100.0
COAST_PIXELS = 2.0
COAST_MAX_ZOOM = 8
COAST_MATCH_GRID = 64


def simplify_at_edge(original, extent, tolerance):
    groups = [ring_segments(ring, extent) for ring in (original.exterior, *original.interiors)]
    lines = MultiLineString([line for group in groups for line in group])
    simplified = iter(shapely.get_parts(lines.simplify(tolerance, preserve_topology=True)))
    rings = []
    for group in groups:
        ring = np.concatenate([np.asarray(next(simplified).coords)[:-1] for _ in group])
        if len(ring) < 3:
            return original
        rings.append(ring)
    return Polygon(rings[0], rings[1:])


def simplify_vertices(geometry, extent, pixel):
    area = shapely.area(geometry)
    width = 2 * area / shapely.length(geometry)
    tolerance = np.minimum(pixel * SIMPLIFICATION_PIXELS, width * 0.55)
    simplified = shapely.simplify(geometry, tolerance, preserve_topology=True)
    edge = box(0, 0, extent, extent).boundary
    for index in np.flatnonzero(shapely.intersects(geometry, edge)):
        original = geometry[index]
        candidate = simplified[index]
        seam = original.intersection(edge)
        if not candidate.intersection(edge).equals(seam):
            candidate = simplify_at_edge(original, extent, tolerance[index])
            simplified[index] = (
                candidate if candidate.is_valid and candidate.intersection(edge).equals(seam)
                else original
            )
    good = shapely.is_valid(simplified)
    good &= shapely.get_num_interior_rings(simplified) == shapely.get_num_interior_rings(geometry)
    good &= (shapely.area(simplified) >= 0.85 * area) & (shapely.area(simplified) <= 1.10 * area)
    return np.where(good, simplified, geometry)


def simplify_marine(geometry, coast, rivers, extent, pixel):
    # 河口に続く面は一括で粗くせず、河川中心線を含まない海側の面だけ対象にする。
    if rivers is not None and len(rivers.query(geometry, predicate="intersects")):
        return None
    if geometry.area < 0.5 * pixel**2:
        return None
    points = shapely.get_coordinates(geometry)
    if np.count_nonzero(coastline.near_lines(points, coast, COAST_MATCH_GRID)) < 0.1 * len(points):
        return None
    holes = sorted(((Polygon(ring).area, ring) for ring in geometry.interiors), key=lambda pair: pair[0])
    kept = []
    removed = 0.
    for area, ring in holes:
        if area <= 0.10 * pixel**2 and removed + area <= 0.025 * geometry.area:
            removed += area
        else:
            kept.append(ring)
    coast_polygon = Polygon(geometry.exterior, kept)
    edge = box(0, 0, extent, extent).boundary
    seam = geometry.intersection(edge)
    for tolerance in (0.25 * pixel, 0.125 * pixel, 0.0625 * pixel):
        candidate = simplify_at_edge(coast_polygon, extent, tolerance)
        if (candidate.is_valid and 0.90 * geometry.area <= candidate.area <= 1.10 * geometry.area
                and candidate.intersection(edge).equals(seam)):
            return candidate
    return coast_polygon if coast_polygon.intersection(edge).equals(seam) else None


def generate_tile(item):
    x, y, payload, first, finest, *selection = item
    layer = mvt.decode(gzip.decompress(payload), default_options=OPTIONS)[LAYER]
    extent = layer["extent"]
    geometry = shapely.get_parts(shapely.from_geojson(
        json.dumps({"type": "FeatureCollection", "features": layer["features"]})))
    # 不正な面を修復すると新しい頂点が生まれ得るため、粗いレベルからは除く。
    valid = (shapely.get_type_id(geometry) == 3) & shapely.is_valid(geometry)
    limits = width_limits(finest, extent, first, MIN_WIDTH_PIXELS)
    if selection:
        first_levels = selection[0][valid]
        geometry = geometry[valid]
    else:
        geometry = geometry[valid]
        bounds = shapely.bounds(geometry)
        shortest = np.minimum(bounds[:, 2] - bounds[:, 0], bounds[:, 3] - bounds[:, 1])
        possible = (shortest >= min(limits.values())) & (shapely.area(geometry) > 0)
        geometry = geometry[possible]
        widths = 2 * shapely.length(shapely.maximum_inscribed_circle(geometry, tolerance=4))
        first_levels = np.full(len(geometry), finest)
        for z, minimum in reversed(limits.items()):
            first_levels[widths >= minimum] = z
    result = []
    coast = rivers = None
    if coastline.reader is not None and (first_levels <= COAST_MAX_ZOOM).any():
        coast, rivers = coastline.reference_indexes(x, y)
    for z in limits:
        selected = geometry[first_levels <= z]
        if not len(selected):
            continue
        step = 1 << (finest - z)
        pixel = extent * step / REFERENCE_PIXELS
        simplified = simplify_vertices(selected, extent, pixel)
        if coast is not None and z <= COAST_MAX_ZOOM:
            for index, original in enumerate(selected):
                coastal = simplify_marine(original, coast, rivers, extent, pixel)
                if coastal is None:
                    coastal = coastline.simplify_polygon(original, coast, (0, 0),
                                                       COAST_PIXELS * pixel, COAST_MATCH_GRID)
                if coastal is not None and shapely.get_num_coordinates(coastal) < shapely.get_num_coordinates(simplified[index]):
                    simplified[index] = coastal
        encoded = mvt.encode(
            {"name": LAYER, "features": [{"geometry": g, "properties": {}} for g in simplified]},
            default_options={**OPTIONS, "extents": extent},
        )
        # 親タイル原点への整数の平行移動だけ行う。
        source = TileData(encoded).tile
        tile, target = empty_tile(source, extent * step)
        for feature in source.layers[0].features:
            transfer(feature, target.features.add(), x % step * extent, y % step * extent)
        result.append(((z, x // step, y // step),
                       gzip.compress(tile.SerializeToString(), compresslevel=1, mtime=0)))
    return result


def vertex_keys(geometry):
    points = shapely.get_coordinates(geometry)
    integers = points.astype(np.int64)
    if not np.array_equal(points, integers):
        return None
    return (integers[:, 0] << 22) + integers[:, 1]


def compact_tile(item):
    z, x, y, body = item
    layer = mvt.decode(gzip.decompress(body), default_options=OPTIONS)[LAYER]
    geometry = shapely.get_parts(shapely.from_geojson(
        json.dumps({"type": "FeatureCollection", "features": layer["features"]})))
    extent = layer["extent"]
    try:
        water = shapely.get_parts(shapely.union_all(geometry))
        if not (shapely.get_type_id(water) == 3).all() or not shapely.is_valid(water).all():
            return item
        simplified = simplify_vertices(water, extent, extent / REFERENCE_PIXELS)
        before = vertex_keys(geometry)
        after = vertex_keys(simplified)
        if (after is None or before is None or len(after) >= len(before)
                or not np.isin(after, before).all()):
            return item
    except shapely.GEOSException:
        return item
    encoded = mvt.encode(
        {"name": LAYER, "features": [{"geometry": g, "properties": {}} for g in simplified]},
        default_options={**OPTIONS, "extents": extent},
    )
    compressed = gzip.compress(encoded, compresslevel=6, mtime=0)
    return (z, x, y, compressed) if len(compressed) < len(body) else item


def compact(source, output, workers):
    if output.exists():
        raise FileExistsError(output)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        work = Path(temporary) / output.name
        shutil.copyfile(source, work)
        with closing(sqlite3.connect(work)) as db, db, ProcessPoolExecutor(max_workers=workers) as pool:
            dataset, layer = db.execute(
                "SELECT dataset_key,layer_key FROM surface_layers WHERE id='water-vector'"
            ).fetchone()
            for z in range(5, 12):
                rows = db.execute(
                    "SELECT z,x,y,payload FROM surface_vector_tiles WHERE dataset_key=? AND layer_key=? AND z=?",
                    (dataset, layer, z),
                ).fetchall()
                results = pool.map(compact_tile, rows, chunksize=2)
                db.executemany(
                    "UPDATE surface_vector_tiles SET payload=? WHERE dataset_key=? AND layer_key=? AND z=? AND x=? AND y=?",
                    ((body, dataset, layer, zz, x, y) for zz, x, y, body in results),
                )
                print(f"z{z}: {len(rows)} tiles", flush=True)
            metadata, = db.execute("SELECT metadata_json FROM datasets WHERE dataset_key=?", (dataset,)).fetchone()
            metadata = json.loads(metadata)
            metadata["waterVectorLod"]["compactJoinedPolygons"] = True
            db.execute("UPDATE datasets SET metadata_json=?,data_version=? WHERE dataset_key=?",
                       (json.dumps(metadata, ensure_ascii=False),
                        datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ"), dataset))
        with closing(sqlite3.connect(work)) as db:
            db.execute("VACUUM")
        work.rename(output.resolve())


def build(source, output, workers, connected=False, initializer=None):
    if output.exists():
        raise FileExistsError(output)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        work = Path(temporary) / output.name
        shutil.copyfile(source, work)
        with closing(sqlite3.connect(work)) as db, db, ProcessPoolExecutor(max_workers=workers, initializer=initializer) as pool:
            dataset, layer = db.execute(
                "SELECT dataset_key,layer_key FROM surface_layers WHERE id='water-vector'"
            ).fetchone()
            levels = [z for z, in db.execute(
                "SELECT z FROM surface_levels WHERE dataset_key=? AND layer_key=? ORDER BY z",
                (dataset, layer),
            )]
            first, finest = levels[0], levels[-1]
            if len(levels) < 2 or levels != list(range(first, finest + 1)):
                raise ValueError("連続した水域レベルが必要です")
            query = ("SELECT x,y,payload FROM surface_vector_tiles "
                     "WHERE dataset_key=? AND layer_key=? AND z=? ORDER BY x,y")
            params = (dataset, layer, finest)
            selections = {}
            if connected:
                edges = {}
                rows = db.execute(query, params)
                count = 0
                while batch := rows.fetchmany(256):
                    jobs = ((*row, finest, first, MIN_WIDTH_PIXELS, None, CONNECTED_METRES) for row in batch)
                    for key, levels_at_tile, boundaries in pool.map(classify_features, jobs, chunksize=4):
                        selections[key] = levels_at_tile
                        if any(boundaries):
                            edges[key] = boundaries
                    count += len(batch)
                    if count % 2048 == 0 or len(batch) < 256:
                        print(f"classified: {count} tiles", flush=True)
                promoted = connected_levels(selections, edges, finest, MIN_CONNECTED_EDGE_METRES)
                print(f"connected: {promoted} polygons", flush=True)
            rows = db.execute(query, params)
            blocks = defaultdict(list)
            count = 0
            while batch := rows.fetchmany(256):
                jobs = ((*row, first, finest, selections[row[:2]]) if connected else (*row, first, finest)
                        for row in batch)
                for result in pool.map(generate_tile, jobs, chunksize=4):
                    for key, body in result:
                        blocks[key].append(body)
                count += len(batch)
                if count % 2048 == 0 or len(batch) < 256:
                    print(f"z{finest}: {count} tiles", flush=True)
            db.execute("DELETE FROM surface_vector_tiles WHERE dataset_key=? AND layer_key=? AND z<?",
                       (dataset, layer, finest))
            for z in levels[:-1]:
                keys = sorted(key for key in blocks if key[0] == z)
                if not keys:
                    raise ValueError(f"z{z} の水域がありません")
                results = pool.map(assemble, ((key, blocks.pop(key)) for key in keys), chunksize=2)
                db.executemany("INSERT INTO surface_vector_tiles VALUES (?,?,?,?,?,?)",
                               ((dataset, layer, *row) for row in results))
                print(f"z{z}: {len(keys)} tiles", flush=True)
            metadata, = db.execute("SELECT metadata_json FROM datasets WHERE dataset_key=?", (dataset,)).fetchone()
            metadata = json.loads(metadata)
            for old in ("overviewWaterGrid", "overviewWaterContour"):
                metadata.pop(old, None)
            metadata["waterVectorLod"] = {
                "sourceZoom": finest, "coordinateGrid": "finest", "referencePixels": REFERENCE_PIXELS,
                "selection": "maximum-inscribed-circle-diameter", "minimumWidthPixels": MIN_WIDTH_PIXELS,
                "simplificationPixels": SIMPLIFICATION_PIXELS,
            }
            if connected:
                metadata["waterVectorLod"]["connectedRiverWidthMetres"] = CONNECTED_METRES
                metadata["waterVectorLod"]["minimumConnectedEdgeMetres"] = MIN_CONNECTED_EDGE_METRES
            if initializer is not None:
                metadata["waterVectorLod"]["coastSimplificationPixels"] = COAST_PIXELS
            db.execute("UPDATE datasets SET metadata_json=?,data_version=? WHERE dataset_key=?",
                       (json.dumps(metadata, ensure_ascii=False),
                        datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ"), dataset))
        with closing(sqlite3.connect(work)) as db:
            db.execute("VACUUM")
        work.rename(output.resolve())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--compact", action="store_true", help="生成済みの粗いレベルで、接する面を結合する")
    parser.add_argument("--connect-rivers", action="store_true", help="タイルをまたぐ幅のある河川を残す")
    parser.add_argument("--coast-pmtiles", type=Path, help="z14 の地理院海岸線を含む PMTiles")
    args = parser.parse_args()
    if args.compact:
        if args.connect_rivers or args.coast_pmtiles is not None:
            parser.error("--compact は他の生成オプションと同時に指定できません")
        compact(args.source, args.output, args.jobs)
    else:
        initializer = partial(coastline.init, args.coast_pmtiles) if args.coast_pmtiles else None
        build(args.source, args.output, args.jobs, args.connect_rivers, initializer)
