"""地理院 DEM10B から標高 WebP と等高線ベクトルの比較用タイルを作る。"""

import argparse
from base64 import b64encode
from collections import defaultdict
from concurrent.futures import ProcessPoolExecutor
from functools import lru_cache
import gzip
import io
import json
from pathlib import Path
import shutil
import struct

import numpy as np
from PIL import Image

SOURCE_ZOOM = 14
OUTPUT_ZOOM = 10
PIXELS = 512
SOURCE_TILES = 1 << (SOURCE_ZOOM - OUTPUT_ZOOM)
SAMPLES = PIXELS // SOURCE_TILES
NODATA = 255


@lru_cache(maxsize=160)
def read_dem(path, samples=SAMPLES):
    if not path.is_file():
        return np.full((samples, samples), np.nan)
    with Image.open(path) as image:
        stride = 256 // samples
        rgb = np.asarray(image.convert("RGB"), dtype=np.int32)[stride // 2::stride, stride // 2::stride]
    encoded = (rgb[:, :, 0] << 16) | (rgb[:, :, 1] << 8) | rgb[:, :, 2]
    signed = np.where(encoded > 0x800000, encoded - 0x1000000, encoded)
    return np.where(encoded == 0x800000, np.nan, signed * 0.01)


def read_tile(source, x, y, zoom=OUTPUT_ZOOM):
    # 隣のタイルと同じ画素を参照し、タイル境界をまたぐ補間に使う。
    tile = np.full((PIXELS + 2, PIXELS + 2), np.nan)
    source_tiles = 1 << (SOURCE_ZOOM - zoom)
    samples = PIXELS // source_tiles
    for row in range(-1, source_tiles + 1):
        for column in range(-1, source_tiles + 1):
            src = read_dem(source / str(x * source_tiles + column) / f"{y * source_tiles + row}.png", samples)
            left, top = 1 + column * samples, 1 + row * samples
            right, bottom = min(left + samples, PIXELS + 2), min(top + samples, PIXELS + 2)
            x0, y0 = max(left, 0), max(top, 0)
            tile[y0:bottom, x0:right] = src[y0 - top:bottom - top, x0 - left:right - left]
    return tile


def elevation_webp(tile, step):
    values = np.floor((np.nan_to_num(tile) - elevation_offset(step)) / step + 0.5)
    pixels = np.where(np.isfinite(tile), np.clip(values, 0, 254), NODATA).astype(np.uint8)
    output = io.BytesIO()
    Image.fromarray(pixels).save(output, format="WEBP", lossless=True, method=4)
    return output.getvalue()


def elevation_offset(step):
    return -((50 + step - 1) // step) * step


def isolines(tile, height):
    above = tile >= height
    valid = np.isfinite(tile)
    horizontal = above[:, :-1] != above[:, 1:]
    vertical = above[:-1, :] != above[1:, :]
    complete = valid[:-1, :-1] & valid[1:, :-1] & valid[:-1, 1:] & valid[1:, 1:]
    rows, columns = np.nonzero(complete & (horizontal[:-1] | vertical[:, 1:] | horizontal[1:] | vertical[:, :-1]))
    links = defaultdict(list)
    points = {}

    for y, x in zip(rows.tolist(), columns.tolist()):
        # 辺の位置と方向をキーにして、座標の丸め前に隣接セルをつなぐ。
        edges = [
            (horizontal[y, x], (x, y, 0)),
            (vertical[y, x + 1], (x + 1, y, 1)),
            (horizontal[y + 1, x], (x, y + 1, 0)),
            (vertical[y, x], (x, y, 1)),
        ]
        crossed = [key for crosses, key in edges if crosses]
        if len(crossed) == 4:
            center_above = tile[y:y + 2, x:x + 2].mean() >= height
            if center_above != above[y, x]:
                crossed = crossed[1:] + crossed[:1]
        for first, second in zip(crossed[::2], crossed[1::2]):
            links[first].append(second)
            links[second].append(first)
        for key in crossed:
            if key in points:
                continue
            px, py, vertical_edge = key
            start = tile[py, px]
            end = tile[py + vertical_edge, px + 1 - vertical_edge]
            fraction = (height - start) / (end - start)
            points[key] = (
                px - 0.5 + fraction * (1 - vertical_edge),
                py - 0.5 + fraction * vertical_edge,
            )

    for start in sorted(links, key=lambda key: len(links[key]) == 2):
        while links[start]:
            chain = [points[start]]
            current = start
            while links[current]:
                neighbor = links[current].pop()
                links[neighbor].remove(current)
                chain.append(points[neighbor])
                current = neighbor
                if current == start:
                    break
            yield chain


def simplify(chain, tolerance):
    kept = {0, len(chain) - 1}
    pending = [(0, len(chain) - 1)]
    while pending:
        first, last = pending.pop()
        ax, ay = chain[first]
        bx, by = chain[last]
        dx, dy = bx - ax, by - ay
        length_sq = dx * dx + dy * dy
        distance_sq, split = tolerance * tolerance, None
        for index in range(first + 1, last):
            x, y = chain[index]
            x, y = x - ax, y - ay
            fraction = min(1, max(0, (x * dx + y * dy) / length_sq)) if length_sq else 0
            error = (x - dx * fraction) ** 2 + (y - dy * fraction) ** 2
            if error > distance_sq:
                distance_sq, split = error, index
        if split is not None:
            kept.add(split)
            pending.extend(((first, split), (split, last)))
    return [chain[index] for index in sorted(kept)]


def simplify_inside_tile(chain, tolerance):
    # 境界近くの線を両タイルで同じ位置に保つ。
    anchors = [0]
    for index, (x, y) in enumerate(chain[1:-1], start=1):
        if not (1 < x < PIXELS - 1 and 1 < y < PIXELS - 1):
            anchors.append(index)
    anchors.append(len(chain) - 1)
    path = [chain[0]]
    for first, last in zip(anchors, anchors[1:]):
        path.extend(simplify(chain[first:last + 1], tolerance)[1:])
    return path


def append_delta(output, value):
    encoded = 2 * value if value >= 0 else -2 * value - 1
    while encoded >= 128:
        output.append((encoded & 127) | 128)
        encoded >>= 7
    output.append(encoded)


def contour_data(tile, tolerance):
    valid = tile[np.isfinite(tile)]
    output = bytearray()
    if valid.size:
        for height in range(100, int(valid.max()) + 1, 100):
            for chain in isolines(tile, height):
                path = simplify_inside_tile(chain, tolerance)
                if len(path) == 2 and path[0] == path[1]:
                    continue
                output.extend(struct.pack("<hI", height, len(path)))
                previous_x = previous_y = 0
                for x, y in path:
                    ix, iy = round(x * 16), round(y * 16)
                    append_delta(output, ix - previous_x)
                    append_delta(output, iy - previous_y)
                    previous_x, previous_y = ix, iy
    return gzip.compress(output, compresslevel=6, mtime=0)


def write_tile(task):
    source, output, x, y, step, tolerance, zoom, webp_only = task
    tile = read_tile(source, x, y, zoom)
    if not np.isfinite(tile[1:-1, 1:-1]).any():
        return None
    basename = f"{x}-{y}"
    webp = elevation_webp(tile, step)
    (output / f"{basename}.webp").write_bytes(webp)
    contour_bytes = 0
    if not webp_only:
        contours = contour_data(tile, tolerance)
        (output / f"{basename}.bin.gz").write_bytes(contours)
        contour_bytes = len(contours)
    return x, y, len(webp), contour_bytes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="DEM10B のズーム14ディレクトリ")
    parser.add_argument("output", type=Path, help="新しく作る出力ディレクトリ")
    area = parser.add_mutually_exclusive_group(required=True)
    area.add_argument("--bounds", nargs=4, type=int, metavar=("X_MIN", "Y_MIN", "X_MAX", "Y_MAX"))
    area.add_argument("--all", action="store_true", help="入力にある全タイルを対象にする")
    parser.add_argument("--jobs", type=int, default=1, help="並列に処理する数")
    parser.add_argument("--zoom", type=int, choices=(10, 11, 12, 13), default=OUTPUT_ZOOM)
    parser.add_argument("--webp-only", action="store_true", help="標高 WebP と一覧だけを作る")
    parser.add_argument("--step", type=int, choices=(25, 50, 100), default=25)
    parser.add_argument("--tolerance", type=float, default=1, help="等高線の簡略化の許容誤差（タイル画素）")
    parser.add_argument("--standalone-preview", action="store_true", help="比較画面に全タイルを埋め込む")
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("並列数は 1 以上を指定してください")
    if args.webp_only and args.standalone_preview:
        parser.error("WebP 単独出力に比較画面は含められません")
    if not np.isfinite(args.tolerance) or args.tolerance < 0:
        parser.error("簡略化の許容誤差は 0 以上の有限値を指定してください")
    if not args.source.is_dir():
        parser.error("DEM10B の入力ディレクトリがありません")
    if args.bounds:
        x0, y0, x1, y1 = args.bounds
        if not (0 <= x0 <= x1 < 2 ** args.zoom and 0 <= y0 <= y1 < 2 ** args.zoom):
            parser.error("指定したズームのタイル範囲を、最小側から順に指定してください")
        coordinates = [(x, y) for y in range(y0, y1 + 1) for x in range(x0, x1 + 1)]
    else:
        source_tiles = 1 << (SOURCE_ZOOM - args.zoom)
        present = {
            (int(path.parent.name) // source_tiles, int(path.stem) // source_tiles)
            for path in args.source.glob("*/*.png")
            if path.parent.name.isdecimal() and path.stem.isdecimal()
        }
        coordinates = sorted(present, key=lambda pair: (pair[1], pair[0]))
    args.output.mkdir()
    sizes = {"webp": 0, "contours": 0}
    tiles = []
    tasks = ((args.source, args.output, x, y, args.step, args.tolerance, args.zoom, args.webp_only)
             for x, y in coordinates)
    with ProcessPoolExecutor(max_workers=args.jobs) as pool:
        results = map(write_tile, tasks) if args.jobs == 1 else pool.map(write_tile, tasks, chunksize=16)
        for index, result in enumerate(results, start=1):
            if result is not None:
                x, y, webp_bytes, contour_bytes = result
                sizes["webp"] += webp_bytes
                sizes["contours"] += contour_bytes
                tiles.append([x, y])
            if index % 200 == 0:
                print(f"{index}/{len(coordinates)} tiles processed", flush=True)
    if not tiles:
        parser.exit(1, "指定した範囲に有効な標高がありません\n")
    metadata = {
        "zoom": args.zoom, "pixels": PIXELS, "step": args.step, "offset": elevation_offset(args.step),
        "nodata": NODATA, "tiles": tiles, "bytes": sizes,
        "attribution": "地理院タイル（標高タイル）を加工して作成",
    }
    (args.output / "tiles.json").write_text(json.dumps(metadata, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    preview = Path(__file__).with_name("preview.html")
    index = args.output / "index.html"
    if args.standalone_preview:
        names = ["tiles.json"]
        for x, y in tiles:
            names.extend((f"{x}-{y}.webp", f"{x}-{y}.bin.gz"))
        embedded = {name: b64encode((args.output / name).read_bytes()).decode("ascii") for name in names}
        html = preview.read_text(encoding="utf-8")
        html = html.replace('<script type="module">', '<script type="module">\n  const embedded = ' + json.dumps(embedded) + ';', 1)
        index.write_text(html, encoding="utf-8", newline="\n")
    elif not args.webp_only:
        shutil.copyfile(preview, index)
    print(f"{len(tiles)} tiles, WebP {sizes['webp']:,} bytes, contours {sizes['contours']:,} bytes")


if __name__ == "__main__":
    main()
