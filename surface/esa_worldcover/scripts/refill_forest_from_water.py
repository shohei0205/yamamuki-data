"""新しい水域マスクの下に、岸の森林から森林被覆を補う。"""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from functools import lru_cache
import io
import json
from pathlib import Path
import shutil
import sqlite3
import tempfile
import threading

import numpy as np
from PIL import Image, ImageDraw
import shapely
from shapely.geometry import box

from pyramid_vector_water_webp import encode_mask
from water_ocean_geometry import WORLD, ocean_at, polygons, source_ocean

SIDE = 384
VOTE_RADIUS = 24
BANK_REACH = 6
WATER_THRESHOLD = 136
_thread = threading.local()

def initialize_marine(parts):
    _thread.index = shapely.STRtree(shapely.from_wkb(parts))
    shapely.prepare(_thread.index.geometries)


@lru_cache(maxsize=360)
def decode_mask(payload):
    with Image.open(io.BytesIO(payload)) as image:
        return np.asarray(image.convert("L"))


def window(tiles, x, y, halo):
    size = SIDE + 2 * halo
    result = np.zeros((size, size), dtype=np.uint8)
    for dy in (-1, 0, 1):
        for dx in (-1, 0, 1):
            payload = tiles.get((x + dx, y + dy))
            if payload is None:
                continue
            left, top = dx * SIDE + halo, dy * SIDE + halo
            a, b = max(0, left), max(0, top)
            c, d = min(size, left + SIDE), min(size, top + SIDE)
            result[b:d, a:c] = decode_mask(payload)[b-top:d-top, a-left:c-left]
    return result


def marine_mask(index, x, y, halo):
    tile_side = WORLD >> 12
    units = tile_side / SIDE
    left, top = x * tile_side - halo * units, y * tile_side - halo * units
    size = SIDE + 2 * halo
    sea = ocean_at(index, box(left, top, left + size * units, top + size * units))
    raster = Image.new("1", (size, size))
    draw = ImageDraw.Draw(raster)
    for part in polygons(sea):
        for i, ring in enumerate((part.exterior, *part.interiors)):
            draw.polygon([((a-left)/units - .5, (b-top)/units - .5) for a,b in ring.coords],
                         fill=int(i == 0))
    return np.asarray(raster)


def neighborhood_count(mask, radius):
    side = 2 * radius + 1
    padded = np.pad(mask, radius)
    summed = np.pad(padded.cumsum(0, dtype=np.int32).cumsum(1, dtype=np.int32), ((1, 0), (1, 0)))
    return summed[side:, side:] - summed[:-side, side:] - summed[side:, :-side] + summed[:-side, :-side]


def fill_forest(forest, old_water, water, sea, vote_radius=VOTE_RADIUS, reach=BANK_REACH):
    # 旧水域のうち完全に水に覆われていた画素は、以前の穴埋めを除いてから再判定する。
    affected = ((old_water >= WATER_THRESHOLD) | (water >= WATER_THRESHOLD)) & ~sea
    base = np.where(affected & (old_water == 255), 0, forest).astype(np.uint8)
    dry = ~affected & ~sea
    bank = dry & (forest >= 136)
    if not affected.any() or not bank.any():
        return base
    eligible = affected & (2 * neighborhood_count(bank, vote_radius) > neighborhood_count(dry, vote_radius))
    connected = bank.copy()
    for _ in range(reach):
        neighbors = np.zeros_like(connected)
        neighbors[1:] |= connected[:-1]
        neighbors[:-1] |= connected[1:]
        neighbors[:, 1:] |= connected[:, :-1]
        neighbors[:, :-1] |= connected[:, 1:]
        connected |= eligible & neighbors
    base[eligible & connected] = 255
    return base


def average_quadrant(child, parent_side):
    child_side = child.shape[0]
    quadrant = parent_side // 2
    step, units = (2, 1) if child_side == parent_side else (3, 2)
    if child_side * units != quadrant * step:
        raise ValueError("森林タイルの寸法が一致しません")
    offsets = np.arange(quadrant) * step
    first, weight = offsets // units, units - offsets % units
    other = step - weight
    values = child.astype(np.uint16) // 17
    horizontal = values[:, first] * weight + values[:, first + 1] * other
    averaged = horizontal[first] * weight[:, None] + horizontal[first + 1] * other[:, None]
    return (((averaged + step * step // 2) // (step * step)) * 17).astype(np.uint8)


def at_level(db, dataset, layer, z):
    return {(x, y): body for x,y,body in db.execute(
        "SELECT x,y,payload FROM surface_tiles WHERE dataset_key=? AND layer_key=? AND z=?",
        (dataset, layer, z),
    )}


def record_provenance(db, new, dataset, forest_key, water_key, new_keys, pixels):
    new_meta, version = new.execute(
        "SELECT metadata_json,data_version FROM datasets WHERE dataset_key=?", (new_keys[0],)).fetchone()
    new_meta = json.loads(new_meta)
    old_meta, = db.execute("SELECT metadata_json FROM datasets WHERE dataset_key=?", (dataset,)).fetchone()
    old_meta = json.loads(old_meta)
    sources = {source["name"]: source for source in old_meta["sources"]}
    sources.update((source["name"], source) for source in new_meta["sources"])
    old_meta["sources"] = list(sources.values())
    for key in ("waterRaster", "marineWater"):
        old_meta[key] = new_meta[key]
    old_meta["forestUnderlay"] = {
        "sourceZoom": 12, "baseline": "ESA forest mask",
        "water": "vector-derived water mask", "bankVoteRadius": VOTE_RADIUS,
        "maximumBankReach": BANK_REACH, "recomputedPixels": pixels,
    }
    water_sources, = new.execute(
        "SELECT source_names_json FROM surface_layers WHERE dataset_key=? AND layer_key=?", new_keys).fetchone()
    water_sources = json.loads(water_sources)
    for layer_key in (water_key, forest_key):
        old_names, = db.execute(
            "SELECT source_names_json FROM surface_layers WHERE dataset_key=? AND layer_key=?",
            (dataset, layer_key),
        ).fetchone()
        names = list(dict.fromkeys([*json.loads(old_names), *water_sources]))
        db.execute("UPDATE surface_layers SET source_names_json=? WHERE dataset_key=? AND layer_key=?",
                   (json.dumps(names, ensure_ascii=False), dataset, layer_key))
    db.execute("UPDATE datasets SET metadata_json=?,data_version=? WHERE dataset_key=?",
               (json.dumps(old_meta, ensure_ascii=False),version,dataset))


def build(reference, water, ocean, output, workers):
    if output.exists():
        raise FileExistsError(output)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        work = Path(temporary) / output.name
        shutil.copyfile(reference, work)
        with (closing(sqlite3.connect(work)) as db, closing(sqlite3.connect(water)) as new,
              db):
            dataset, forest_key = db.execute("SELECT dataset_key,layer_key FROM surface_layers WHERE id='forest'").fetchone()
            water_key, = db.execute("SELECT layer_key FROM surface_layers WHERE dataset_key=? AND id='water'", (dataset,)).fetchone()
            new_keys = new.execute("SELECT dataset_key,layer_key FROM surface_layers WHERE id='water'").fetchone()
            forest = at_level(db, dataset, forest_key, 12)
            old_water = at_level(db, dataset, water_key, 12)
            current = at_level(new, *new_keys, 12)
            if forest.keys() != current.keys():
                raise ValueError("森林と水域の z12 収録範囲が一致しません")
            side = WORLD >> 12
            bounds = (min(x for x,y in forest)*side, min(y for x,y in forest)*side,
                      (max(x for x,y in forest)+1)*side, (max(y for x,y in forest)+1)*side)
            parts = shapely.to_wkb(list(source_ocean(ocean, bounds)))
            print("forest marine mask ready", flush=True)
            halo = VOTE_RADIUS + BANK_REACH

            def generate(key):
                x, y = key
                base = decode_mask(forest[key])
                before = decode_mask(old_water[key])
                after = decode_mask(current[key])
                if not ((before >= WATER_THRESHOLD) | (after >= WATER_THRESHOLD)).any():
                    return key, None, 0
                if not any(forest.get((x+dx,y+dy)) and decode_mask(forest[x+dx,y+dy]).any()
                           for dy in (-1, 0, 1) for dx in (-1, 0, 1)):
                    return key, None, 0
                sea = marine_mask(_thread.index, x, y, halo)
                core = (slice(halo, halo+SIDE), slice(halo, halo+SIDE))
                if sea[core].all():
                    return key, None, 0
                filled = fill_forest(window(forest, x, y, halo), window(old_water, x, y, halo),
                                     window(current, x, y, halo), sea)[core]
                changed = int(np.count_nonzero(filled != base))
                return key, encode_mask(Image.fromarray(filled)) if changed else None, changed

            update_forest = ("UPDATE surface_tiles SET payload=?,encoding=2 "
                             "WHERE dataset_key=? AND layer_key=? AND z=? AND x=? AND y=?")
            changed = {}
            pixels = 0
            with ThreadPoolExecutor(max_workers=workers, initializer=initialize_marine, initargs=(parts,)) as pool:
                for i, ((x, y), payload, count) in enumerate(pool.map(generate, sorted(forest)), start=1):
                    if payload:
                        db.execute(update_forest, (payload, dataset, forest_key, 12, x, y))
                        changed[x, y] = payload
                        pixels += count
                    if i % 2048 == 0:
                        print(f"forest z12: {i}/{len(forest)} checked", flush=True)
            print(f"forest z12: {len(changed)} tiles, {pixels} pixels", flush=True)
            for z in range(11, 4, -1):
                parents = {}
                for (x, y), body in changed.items():
                    key = (x // 2, y // 2)
                    if key not in parents:
                        row = db.execute(
                            "SELECT payload FROM surface_tiles WHERE dataset_key=? AND layer_key=? AND z=? AND x=? AND y=?",
                            (dataset, forest_key, z, *key),
                        ).fetchone()
                        if row is None:
                            continue
                        parents[key] = decode_mask(row[0]).copy()
                    parent = parents[key]
                    side = parent.shape[0] // 2
                    left, top = x % 2 * side, y % 2 * side
                    parent[top:top+side, left:left+side] = average_quadrant(decode_mask(body), parent.shape[0])
                changed = {key: encode_mask(Image.fromarray(value)) for key, value in parents.items()}
                db.executemany(update_forest,
                               ((body, dataset, forest_key, z, x, y) for (x,y), body in changed.items()))
                print(f"forest z{z}: {len(changed)} tiles", flush=True)
            for z in range(5, 13):
                replacement = at_level(new, *new_keys, z)
                if replacement.keys() != at_level(db, dataset, water_key, z).keys():
                    raise ValueError(f"水域の z{z} 収録範囲が一致しません")
                db.executemany(
                    "UPDATE surface_tiles SET payload=?,encoding=2 WHERE dataset_key=? AND layer_key=? AND z=? AND x=? AND y=?",
                    ((body, dataset, water_key, z, x, y) for (x,y), body in replacement.items()),
                )
            record_provenance(db, new, dataset, forest_key, water_key, new_keys, pixels)
        with closing(sqlite3.connect(work)) as db:
            db.execute("VACUUM")
        work.rename(output.resolve())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("esa", "water", "detailed_ocean", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--jobs", type=int, default=8)
    args = parser.parse_args()
    build(args.esa, args.water, args.detailed_ocean, args.output, args.jobs)
