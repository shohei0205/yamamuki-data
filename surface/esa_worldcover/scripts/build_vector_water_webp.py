"""地理院と海岸線のベクトルから、既存形式の地表 WebP SQLite を作る。"""

import argparse
from contextlib import closing
import json
import mmap
from pathlib import Path
import sqlite3
import tempfile
import threading

import numpy as np
from PIL import Image, ImageDraw
from pmtiles.reader import Reader
from pmtiles.tile import Compression, TileType
import shapely
from shapely.geometry import box

from add_gsi_water import SOURCE, SOURCE_ZOOM, WORK_PIXELS, water_tile
import pyramid_vector_water_webp as water_pyramid
import refill_forest_from_water as forest
from water_ocean_geometry import OCEAN_NAME, OCEAN_SOURCE, WORLD, ocean_at, polygons, source_ocean


WATER_SOURCES = (
    {**SOURCE, "changes": "z14 の水域面 WA を z12 で描画し、粗いレベルの水域と森林の穴埋めに使用"},
    {
        "name": OCEAN_NAME, "source": OCEAN_SOURCE,
        "attribution": "© OpenStreetMap contributors",
        "license": "ODbL 1.0 https://opendatacommons.org/licenses/odbl/1-0/",
        "changes": "ESA WorldCover の収録範囲内で海域を描画し、森林の穴埋め対象から海を除外",
    },
)


def ocean_pixels(geometry, left, top, extent):
    resolution = WORK_PIXELS * 2
    scale = resolution / extent
    mask = Image.new("L", (resolution, resolution))
    draw = ImageDraw.Draw(mask)
    for part in polygons(geometry):
        for index, ring in enumerate((part.exterior, *part.interiors)):
            draw.polygon([((x - left) * scale - .5, (y - top) * scale - .5) for x, y in ring.coords],
                         fill=255 if index == 0 else 0)
    return np.asarray(mask.resize((WORK_PIXELS, WORK_PIXELS), Image.Resampling.BOX))


def vector_seed(reader, compression, ocean, x, y):
    extent = WORLD >> 12
    left, top = x * extent, y * extent
    frame = box(left, top, left + extent, top + extent)
    marine = ocean_at(ocean, frame)
    if marine.equals(frame):
        return np.full((WORK_PIXELS, WORK_PIXELS), 255, dtype=np.uint8)
    inland = water_tile(reader, compression, 12, x, y)
    sea = ocean_pixels(marine, left, top, extent)
    return sea if inland is None else np.maximum(sea, np.asarray(inland))


def build(esa, reader, ocean_archive, output, workers):
    if output.exists():
        raise FileExistsError(output)
    header = reader.header()
    compression = header["tile_compression"]
    if (header["tile_type"] != TileType.MVT or not header["min_zoom"] <= SOURCE_ZOOM <= header["max_zoom"]
            or compression not in (Compression.NONE, Compression.GZIP)):
        raise ValueError("地理院の z14 水域面に対応した PMTiles を指定してください")
    with closing(sqlite3.connect(esa.resolve().as_uri() + "?mode=ro", uri=True)) as reference:
        dataset, layer = reference.execute(
            "SELECT dataset_key,layer_key FROM surface_layers WHERE id='water'").fetchone()
        footprint = reference.execute(
            "SELECT min(x),min(y),max(x),max(y) FROM surface_tiles WHERE dataset_key=? AND layer_key=? AND z=12",
            (dataset, layer),
        ).fetchone()
    if footprint[0] is None:
        raise ValueError("ESA 由来の z12 水域がありません")
    left, top, right, bottom = footprint
    extent = WORLD >> 12
    bounds = (left * extent, top * extent, (right + 1) * extent, (bottom + 1) * extent)
    parts = shapely.to_wkb(list(source_ocean(ocean_archive, bounds)))
    if not len(parts):
        raise ValueError("対象地域の海域ポリゴンがありません")
    # GEOS の形状は処理スレッドごとに持つ。
    storage = threading.local()

    def seed(x, y):
        if not hasattr(storage, "ocean"):
            storage.ocean = shapely.STRtree(shapely.from_wkb(parts))
            shapely.prepare(storage.ocean.geometries)
        return vector_seed(reader, compression, storage.ocean, x, y)

    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        intermediate = Path(temporary) / "water.webp.sqlite3"
        water_pyramid.build(esa, esa, intermediate, workers, seed)
        with closing(sqlite3.connect(intermediate)) as db, db:
            metadata, = db.execute("SELECT metadata_json FROM datasets WHERE dataset_key=?", (dataset,)).fetchone()
            metadata = json.loads(metadata)
            source_names = {source["name"] for source in WATER_SOURCES}
            metadata["sources"] = [source for source in metadata["sources"]
                                   if source["name"] not in source_names]
            metadata["sources"].extend(WATER_SOURCES)
            metadata["marineWater"] = {"coverage": "ESA WorldCover z12", "source": OCEAN_NAME}
            names, = db.execute(
                "SELECT source_names_json FROM surface_layers WHERE dataset_key=? AND layer_key=?", (dataset, layer)
            ).fetchone()
            names = list(dict.fromkeys([*json.loads(names), SOURCE["name"], OCEAN_NAME]))
            db.execute("UPDATE surface_layers SET source_names_json=? WHERE dataset_key=? AND layer_key=?",
                       (json.dumps(names, ensure_ascii=False), dataset, layer))
            db.execute("UPDATE datasets SET metadata_json=? WHERE dataset_key=?",
                       (json.dumps(metadata, ensure_ascii=False), dataset))
        forest.build(esa, intermediate, ocean_archive, output, workers)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("esa", "gsi_pmtiles", "ocean_zip", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--jobs", type=int, default=8)
    args = parser.parse_args()
    with args.gsi_pmtiles.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as data:
        build(args.esa, Reader(lambda offset, size: data[offset:offset + size]),
              args.ocean_zip, args.output, args.jobs)
