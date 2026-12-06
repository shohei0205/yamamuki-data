"""国土地理院の水域面を最も細かいレベルで描き、縮小して地表 SQLite に重ねる。"""

import argparse
import gzip
import io
import json
import sqlite3
import zlib
from contextlib import closing
from pathlib import Path

import numpy as np
from mapbox_vector_tile.decoder import TileData
from PIL import Image, ImageChops, ImageDraw, features
from pmtiles.reader import Reader
from pmtiles.tile import Compression, TileType

SOURCE_ZOOM = 14
WORK_PIXELS = 512
SOURCE = {
    "name": "国土地理院最適化ベクトルタイル",
    "source": "https://github.com/gsi-cyberjapan/optimal_bvmap",
    "license": "国土地理院コンテンツ利用規約 https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html",
    "attribution": "国土地理院最適化ベクトルタイルを加工して作成",
    "changes": "z14 の水域面 WA を最も細かい地表レベルで描画し、既存の低域通過フィルターで縮小した被覆率を水域マスクに合成",
}


def water_sample(body, side, compression):
    if compression == Compression.GZIP:
        body = gzip.decompress(body)
    tile = TileData(body, default_options={"y_coord_down": True})
    for index in reversed(range(len(tile.tile.layers))):
        if tile.tile.layers[index].name != "WA":
            del tile.tile.layers[index]
    layer = tile.get_message().get("WA")
    if not layer:
        return None

    sample = Image.new("L", (side, side))
    scale = side / layer["extent"]

    def pixels(ring):
        return [(x * scale - 0.5, y * scale - 0.5) for x, y in ring]

    for feature in layer["features"]:
        geometry = feature["geometry"]
        if geometry["type"] == "Polygon":
            polygons = [geometry["coordinates"]]
        elif geometry["type"] == "MultiPolygon":
            polygons = geometry["coordinates"]
        else:
            continue
        for exterior, *holes in polygons:
            if not holes:
                ImageDraw.Draw(sample).polygon(pixels(exterior), fill=255)
                continue
            # 穴はその面にだけ適用する。別の面が穴に重なる場合も水域として残す。
            polygon = Image.new("L", sample.size)
            draw = ImageDraw.Draw(polygon)
            draw.polygon(pixels(exterior), fill=255)
            for hole in holes:
                draw.polygon(pixels(hole), fill=0)
            sample = ImageChops.lighter(sample, polygon)
    return sample


def water_tile(reader, compression, z, x, y):
    count = 1 << (SOURCE_ZOOM - z)
    side = WORK_PIXELS // count
    combined = None
    for dy in range(count):
        for dx in range(count):
            body = reader.get(SOURCE_ZOOM, x * count + dx, y * count + dy)
            if body is None:
                continue
            sample = water_sample(body, side, compression)
            if sample is None:
                continue
            if combined is None:
                combined = Image.new("L", (WORK_PIXELS, WORK_PIXELS))
            combined.paste(sample, (dx * side, dy * side))
    return combined


def unpack(data):
    return np.frombuffer(zlib.decompress(data), dtype=np.uint8).reshape(WORK_PIXELS, WORK_PIXELS)


def downsample(children, x, y):
    # raster.rs の lpf_half と同じ係数・位相・丸め。外側 2 画素は隣接タイルから読む。
    side = WORK_PIXELS
    mosaic = np.zeros((2 * side + 4, 2 * side + 4), dtype=np.uint8)
    for dy in range(-1, 3):
        for dx in range(-1, 3):
            data = children.get((2 * x + dx, 2 * y + dy))
            if data is None:
                continue
            left, top = 2 + dx * side, 2 + dy * side
            x0, y0 = max(0, left), max(0, top)
            x1, y1 = min(mosaic.shape[1], left + side), min(mosaic.shape[0], top + side)
            mosaic[y0:y1, x0:x1] = unpack(data)[y0-top:y1-top, x0-left:x1-left]
    weights = (1, 5, 10, 10, 5, 1)
    horizontal = sum(mosaic[:, i:i+2*side:2].astype(np.uint16) * w for i, w in enumerate(weights))
    horizontal = (horizontal + 16) // 32
    vertical = sum(horizontal[i:i+2*side:2, :] * w for i, w in enumerate(weights))
    return ((vertical + 16) // 32).astype(np.uint8)


def output_mask(values, pixels):
    # 4 ビット化と 512→384 の面積加重は既存のパック処理と同じ順序で適用する。
    values = (values.astype(np.uint16) + 8) // 17
    if pixels == 384:
        weights = ((3, 1, 0, 0), (0, 2, 2, 0), (0, 0, 1, 3))
        weights = np.asarray(weights, dtype=np.uint16)
        blocks = values.reshape(128, 4, 128, 4)
        values = ((np.einsum("ai,risj,bj->rasb", weights, blocks, weights) + 8) // 16).reshape(384, 384)
    elif pixels != WORK_PIXELS:
        raise ValueError(f"対応していない地表タイル寸法です: {pixels}")
    return Image.fromarray((values * 17).astype(np.uint8))


def pyramid(reader, compression, candidates, selected_tiles):
    finest = max(candidates)
    fine_keys = set(candidates[finest])
    if selected_tiles:
        if any(z != finest or (x, y) not in fine_keys for z, x, y in selected_tiles):
            raise ValueError(f"試作対象は収録済みの z{finest} タイルを指定してください")
        fine_keys = {(x, y) for _, x, y in selected_tiles}

    children = {}
    for x, y in sorted(fine_keys):
        mask = water_tile(reader, compression, finest, x, y)
        if mask is not None and mask.getbbox():
            children[x, y] = zlib.compress(mask.tobytes(), level=1)
    for z in range(finest, min(candidates) - 1, -1):
        for (x, y), pixels in sorted(candidates.get(z, {}).items()):
            if (x, y) in children:
                yield z, x, y, output_mask(unpack(children[x, y]), pixels)
        if z == min(candidates):
            break
        parents = {}
        possible = set()
        for x, y in children:
            for px in {(x - 1) // 2, x // 2, (x + 1) // 2}:
                for py in {(y - 1) // 2, y // 2, (y + 1) // 2}:
                    if 0 <= px < 1 << (z - 1) and 0 <= py < 1 << (z - 1):
                        possible.add((px, py))
        for x, y in sorted(possible):
            values = downsample(children, x, y)
            if values.any():
                parents[x, y] = zlib.compress(values.tobytes(), level=1)
        children = parents


def add_water(db, reader, selected_tiles):
    header = reader.header()
    compression = header["tile_compression"]
    if header["tile_type"] != TileType.MVT or not header["min_zoom"] <= SOURCE_ZOOM <= header["max_zoom"]:
        raise ValueError("z14 の MVT を含む PMTiles を指定してください")
    if compression not in (Compression.NONE, Compression.GZIP):
        raise ValueError(f"対応していない PMTiles のタイル圧縮です: {compression}")

    with db:
        (dataset, layer, sources, metadata) = db.execute("""
            SELECT dataset_key, layer_key, source_names_json, metadata_json
            FROM surface_layers JOIN datasets USING (dataset_key)
            WHERE datasets.id='esa-worldcover-japan' AND surface_layers.id='water'
        """).fetchone()
        sources, metadata = json.loads(sources), json.loads(metadata)
        candidates = db.execute("""
            SELECT DISTINCT t.z, t.x, t.y, w.tile_pixels
            FROM surface_tiles t
            JOIN surface_levels w ON w.dataset_key=t.dataset_key AND w.z=t.z AND w.layer_key=?
            WHERE t.dataset_key=?
            ORDER BY t.z, t.x, t.y
        """, (layer, dataset)).fetchall()
        levels = {}
        for z, x, y, pixels in candidates:
            levels.setdefault(z, {})[x, y] = pixels
        if not levels or max(levels) > SOURCE_ZOOM:
            raise ValueError("地表のレベル構成が正しくありません")

        updated = 0
        for z, x, y, overlay in pyramid(reader, compression, levels, selected_tiles):
            if not overlay.getbbox():
                continue
            key = (dataset, layer, z, x, y)
            old = db.execute("""
                SELECT payload FROM surface_tiles
                WHERE dataset_key=? AND layer_key=? AND z=? AND x=? AND y=?
            """, key).fetchone()
            if old:
                with Image.open(io.BytesIO(old[0])) as image:
                    base = image.convert("RGB").getchannel("G")
                if base.size != overlay.size:
                    raise ValueError(f"既存の水域タイルの寸法が異なります: {z}/{x}/{y}")
                merged = ImageChops.lighter(base, overlay)
                if not ImageChops.difference(base, merged).getbbox():
                    continue
            else:
                merged = overlay
            payload = io.BytesIO()
            merged.save(payload, "WEBP", lossless=True)
            db.execute("""
                INSERT INTO surface_tiles VALUES (?, ?, ?, ?, ?, 2, ?)
                ON CONFLICT (dataset_key, layer_key, z, x, y) DO UPDATE
                SET encoding=excluded.encoding, payload=excluded.payload
            """, (*key, payload.getvalue()))
            updated += 1

        if updated and SOURCE["name"] not in sources:
            sources.append(SOURCE["name"])
            metadata["sources"].append(SOURCE)
            db.execute("UPDATE surface_layers SET source_names_json=? WHERE dataset_key=? AND layer_key=?",
                       (json.dumps(sources, ensure_ascii=False), dataset, layer))
            db.execute("UPDATE datasets SET metadata_json=? WHERE dataset_key=?",
                       (json.dumps(metadata, ensure_ascii=False), dataset))
    return updated


def tile_key(value):
    try:
        z, x, y = map(int, value.split("/"))
        if 0 <= z <= SOURCE_ZOOM and 0 <= x < 1 << z and 0 <= y < 1 << z:
            return z, x, y
    except ValueError:
        pass
    raise argparse.ArgumentTypeError("タイルは z/x/y で指定してください")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("database", type=Path, help="生成直後の地表 SQLite")
    parser.add_argument("pmtiles", type=Path, help="国土地理院最適化ベクトルタイルのローカルファイル")
    parser.add_argument("--tile", type=tile_key, action="append", help="試作対象の z/x/y。複数指定可")
    args = parser.parse_args()
    if not features.check("webp"):
        parser.error("WebP 対応の Pillow が必要です")

    with args.pmtiles.open("rb") as archive, closing(
        sqlite3.connect(args.database.resolve().as_uri() + "?mode=rw", uri=True)
    ) as db:
        def read(offset, length):
            archive.seek(offset)
            data = archive.read(length)
            if len(data) != length:
                raise ValueError("PMTiles が途中で終わっています")
            return data

        updated = add_water(db, Reader(read), set(args.tile or []))
    print(f"水域マスクを更新したタイル: {updated}")


if __name__ == "__main__":
    main()
