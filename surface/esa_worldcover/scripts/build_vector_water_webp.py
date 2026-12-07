"""地理院の水域面と既存の ESA マスクから地表 WebP SQLite を作る。"""

import argparse
from contextlib import closing
import io
import json
import mmap
from pathlib import Path
import sqlite3
import tempfile

import numpy as np
from PIL import Image
from pmtiles.reader import Reader
from pmtiles.tile import Compression, TileType

from add_gsi_water import SOURCE, SOURCE_ZOOM, WORK_PIXELS, water_tile
import pyramid_vector_water_webp as water_pyramid
import refill_forest_from_water as forest


WATER_SOURCE = {
    **SOURCE,
    "changes": "z14 の水域面 WA を z12 で描き、ESA 水域マスクと合成して水域と森林の穴埋めに使用",
}


def vector_seed(reader, compression, x, y, baseline):
    with Image.open(io.BytesIO(baseline)) as image:
        original = np.asarray(image.convert("L").resize((WORK_PIXELS, WORK_PIXELS), Image.Resampling.BOX))
    if (original == 255).all():
        return original
    inland = water_tile(reader, compression, 12, x, y)
    return original if inland is None else np.maximum(original, np.asarray(inland))


def build(esa, reader, output, workers):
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
        metadata, = reference.execute(
            "SELECT metadata_json FROM datasets WHERE dataset_key=?", (dataset,)).fetchone()
        if "marineWater" in json.loads(metadata):
            raise ValueError("水域を置き換える前の ESA WorldCover SQLite を指定してください")

    def seed(x, y, baseline):
        return vector_seed(reader, compression, x, y, baseline)

    with tempfile.TemporaryDirectory(dir=output.parent) as temporary:
        intermediate = Path(temporary) / "water.webp.sqlite3"
        water_pyramid.build(esa, esa, intermediate, workers, seed)
        with closing(sqlite3.connect(intermediate)) as db, db:
            metadata, = db.execute("SELECT metadata_json FROM datasets WHERE dataset_key=?", (dataset,)).fetchone()
            metadata = json.loads(metadata)
            metadata["sources"] = [source for source in metadata["sources"]
                                   if source["name"] != WATER_SOURCE["name"]]
            metadata["sources"].append(WATER_SOURCE)
            metadata["marineWater"] = {
                "source": "existing ESA WorldCover water mask",
                "method": "preserve existing water and combine with GSI at z12",
            }
            names, = db.execute(
                "SELECT source_names_json FROM surface_layers WHERE dataset_key=? AND layer_key=?", (dataset, layer)
            ).fetchone()
            names = list(dict.fromkeys([*json.loads(names), WATER_SOURCE["name"]]))
            db.execute("UPDATE surface_layers SET source_names_json=? WHERE dataset_key=? AND layer_key=?",
                       (json.dumps(names, ensure_ascii=False), dataset, layer))
            db.execute("UPDATE datasets SET metadata_json=? WHERE dataset_key=?",
                       (json.dumps(metadata, ensure_ascii=False), dataset))
        forest.build(esa, intermediate, output, workers)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("esa", "gsi_pmtiles", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--jobs", type=int, default=8)
    args = parser.parse_args()
    with args.gsi_pmtiles.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as data:
        build(args.esa, Reader(lambda offset, size: data[offset:offset + size]), args.output, args.jobs)
