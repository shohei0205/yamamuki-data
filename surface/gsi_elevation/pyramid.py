"""既存の標高 WebP タイルから、被覆範囲を保って下位 LOD を作る。"""

import argparse
from collections import defaultdict
from functools import lru_cache
import json
from pathlib import Path

import numpy as np
from PIL import Image

from generate import PIXELS, NODATA


def downsample(child):
    height, width = child.shape
    blocks = child.reshape(height // 2, 2, width // 2, 2)
    valid = blocks != NODATA
    count = valid.sum(axis=(1, 3))
    total = np.where(valid, blocks, 0).sum(axis=(1, 3))
    return np.where(count == 0, NODATA, (total + count // 2) // np.maximum(count, 1)).astype(np.uint8)


def add_border(cores, x, y):
    tile = np.full((PIXELS + 2, PIXELS + 2), NODATA, dtype=np.uint8)
    tile[1:-1, 1:-1] = cores[x, y]
    for dy in (-1, 0, 1):
        for dx in (-1, 0, 1):
            if (dx == 0 and dy == 0) or (x + dx, y + dy) not in cores:
                continue
            other = cores[x + dx, y + dy]
            span = { -1: (0, -1), 0: (slice(1, -1), slice(None)), 1: (-1, 0) }
            row, src_row = span[dy]
            col, src_col = span[dx]
            tile[row, col] = other[src_row, src_col]
    return tile


def build(source, output, min_zoom):
    metadata = json.loads((source / "tiles.json").read_text(encoding="utf-8"))
    if metadata["pixels"] != PIXELS or metadata["nodata"] != NODATA:
        raise ValueError("標高タイルの寸法または欠損値に対応していません")
    if not 0 <= min_zoom < metadata["zoom"] <= 30:
        raise ValueError("下位のズームを 0 以上で指定してください")
    output.mkdir()

    @lru_cache(maxsize=8)
    def base(x, y):
        with Image.open(source / f"{x}-{y}.webp") as image:
            return np.asarray(image.convert("L"))[1:-1, 1:-1].copy()

    coordinates = metadata["tiles"]
    previous = None
    half = PIXELS // 2
    for z in range(metadata["zoom"] - 1, min_zoom - 1, -1):
        children = defaultdict(list)
        for x, y in coordinates:
            children[x // 2, y // 2].append((x, y))
        cores = {}
        for coordinate, tiles in children.items():
            core = np.full((PIXELS, PIXELS), NODATA, dtype=np.uint8)
            for x, y in tiles:
                samples = base(x, y) if previous is None else previous[x, y]
                col, row = (x % 2) * half, (y % 2) * half
                core[row:row + half, col:col + half] = downsample(samples)
            cores[coordinate] = core
        directory = output / f"z{z}"
        directory.mkdir()
        size = 0
        for x, y in cores:
            path = directory / f"{x}-{y}.webp"
            Image.fromarray(add_border(cores, x, y)).save(path, format="WEBP", lossless=True, method=4)
            size += path.stat().st_size
        coordinates = sorted(cores, key=lambda pair: (pair[1], pair[0]))
        manifest = {**metadata, "zoom": z, "tiles": coordinates, "bytes": {"webp": size}}
        (directory / "tiles.json").write_text(json.dumps(manifest, ensure_ascii=False) + "\n", encoding="utf-8")
        print(f"z{z}: {len(coordinates)} tiles, {size:,} bytes", flush=True)
        previous = cores


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--min-zoom", type=int, default=5)
    args = parser.parse_args()
    build(args.source, args.output, args.min_zoom)
