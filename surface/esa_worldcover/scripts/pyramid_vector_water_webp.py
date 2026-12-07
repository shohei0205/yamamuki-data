"""最詳細の水域マスクを従来の6タップで縮小し、可逆 WebP にする。"""

import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from datetime import datetime, timezone
import io
import json
from pathlib import Path
import shutil
import sqlite3
import tempfile
import zlib

import numpy as np
from PIL import Image

from add_gsi_water import WORK_PIXELS, downsample, output_mask


def decode_mask(payload):
    with Image.open(io.BytesIO(payload)) as image:
        values = np.asarray(image.convert("L"))
    if values.shape != (WORK_PIXELS, WORK_PIXELS):
        raise ValueError("作業用マスクは 512 × 512 画素である必要があります")
    return values


def retain_outside_finest(filtered, fallback, children, step):
    if not children:
        return fallback
    if len(children) == step * step:
        return filtered
    covered = np.zeros((step, step), dtype=bool)
    for x, y in children:
        covered[y, x] = True
    indices = np.arange(filtered.shape[0]) * step // filtered.shape[0]
    return np.where(covered[np.ix_(indices, indices)], filtered, fallback)


def encode_mask(image):
    target = io.BytesIO()
    image.convert("RGB").save(target, "WEBP", lossless=True, method=4)
    return target.getvalue()


def convert(item):
    z, x, y, body, baseline, source_level, footprint, seed = item
    pixels = 512 if z < 10 else 384
    if not footprint:
        return x, y, None, baseline
    if source_level is not None:
        values = downsample(source_level, x, y)
    elif seed is not None:
        values = seed(x, y, baseline)
    elif body is not None:
        values = decode_mask(body)
    else:
        values = np.zeros((WORK_PIXELS, WORK_PIXELS), dtype=np.uint8)
    compressed = zlib.compress(values.tobytes(), 1) if z > 5 and values.any() else None
    result = output_mask(values, pixels)
    step = 1 << (12 - z)
    if len(footprint) < step * step:
        with Image.open(io.BytesIO(baseline)) as image:
            fallback = np.asarray(image.convert("L"))
        result = Image.fromarray(retain_outside_finest(np.asarray(result), fallback, footprint, step))
    return x, y, compressed, encode_mask(result)

def build(source, esa, output, workers, seed=None):
    if output.exists():
        raise FileExistsError(output)
    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        work = Path(temporary) / output.name
        shutil.copyfile(source, work)
        with (closing(sqlite3.connect(work)) as db,
              closing(sqlite3.connect(esa)) as reference,
              db, ThreadPoolExecutor(max_workers=workers) as pool):
            dataset, layer = db.execute(
                "SELECT dataset_key,layer_key FROM surface_layers WHERE id='water'").fetchone()
            esakeys = reference.execute(
                "SELECT dataset_key,layer_key FROM surface_layers WHERE id='water'").fetchone()
            coverage = defaultdict(list)
            for x, y in reference.execute(
                "SELECT x,y FROM surface_tiles WHERE dataset_key=? AND layer_key=? AND z=12",
                esakeys,
            ):
                for z in range(5, 13):
                    step = 1 << (12 - z)
                    coverage[z, x // step, y // step].append((x % step, y % step))
            sources = None
            for z in reversed(range(5, 13)):
                seeds = {}
                if z == 12 and seed is None:
                    seeds = {(x, y): body for x, y, body in db.execute(
                        "SELECT x,y,payload FROM surface_tiles WHERE dataset_key=? AND layer_key=? AND z=12",
                        (dataset, layer),
                    )}
                baseline = reference.execute(
                    "SELECT x,y,payload FROM surface_tiles WHERE dataset_key=? AND layer_key=? AND z=? ORDER BY x,y",
                    (*esakeys, z),
                ).fetchall()
                parents = {}
                jobs = ((z, x, y, seeds.get((x,y)), body, sources, coverage.get((z,x,y), ()), seed)
                        for x,y,body in baseline)
                for x, y, prepared, payload in pool.map(convert, jobs):
                    if prepared is not None:
                        parents[x, y] = prepared
                    db.execute(
                        "INSERT OR REPLACE INTO surface_tiles VALUES (?,?,?,?,?,2,?)",
                        (dataset, layer, z, x, y, payload),
                    )
                sources = parents
                print(f"z{z}: {len(baseline)} tiles", flush=True)
            db.execute(
                "UPDATE surface_levels SET tile_pixels=CASE WHEN z<10 THEN 512 ELSE 384 END WHERE dataset_key=? AND layer_key=?",
                (dataset, layer),
            )
            db.execute("UPDATE surface_layers SET settings_json=json_set(settings_json,'$.sampleBits',4) WHERE dataset_key=? AND layer_key=?", (dataset, layer))
            metadata, = db.execute("SELECT metadata_json FROM datasets WHERE dataset_key=?", (dataset,)).fetchone()
            metadata = json.loads(metadata)
            metadata.setdefault("waterRaster", {}).update({
                "encoding": "webp-lossless",
                "sourceZoom": 12, "workingPixels": WORK_PIXELS, "downsamplingWeights": [1, 5, 10, 10, 5, 1],
                "sampleBits": 4, "outsideFinestCoverage": "original ESA water mask",
            })
            db.execute("UPDATE datasets SET metadata_json=?,data_version=? WHERE dataset_key=?",
                       (json.dumps(metadata, ensure_ascii=False),
                        datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ"), dataset))
        with closing(sqlite3.connect(work)) as db:
            db.execute("VACUUM")
        work.rename(output.resolve())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for argument in ("source", "esa", "output"):
        parser.add_argument(argument, type=Path)
    parser.add_argument("--jobs", type=int, default=8)
    args = parser.parse_args()
    build(args.source, args.esa, args.output, args.jobs)
