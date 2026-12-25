"""地理院の PMTiles を走査する。取得済みの分割キャッシュにも対応する。"""

from bisect import bisect_right
from functools import lru_cache
import gzip
import mmap

from mapbox_vector_tile.Mapbox.vector_tile_pb2 import tile
from pmtiles.reader import MmapSource, Reader
from pmtiles.tile import deserialize_directory, find_tile, tileid_to_zxy, zxy_to_tileid

from .generate import ZOOM, SIDE


def ranges(folder):
    # 同じ区間を含む短いキャッシュが後に並んでも、長い方を見失わない。
    spans = []
    for start, size in sorted(tuple(map(int, f.stem.split("-"))) for f in folder.glob("*.range")):
        if not spans or start + size > sum(spans[-1]):
            spans.append((start, size))
    starts = [s for s, _ in spans]

    @lru_cache(maxsize=8)
    def mapped(start, size):
        with (folder / f"{start}-{size}.range").open("rb") as f:
            return mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)

    def read(offset, length):
        idx = bisect_right(starts, offset) - 1
        if idx < 0:
            raise OSError(f"PMTiles の範囲が不足しています: {offset}")
        start, size = spans[idx]
        chunk = mapped(start, size)[offset-start:offset-start+length]
        if len(chunk) != length:
            raise OSError(f"PMTiles の範囲が不足しています: {offset}+{length}")
        return chunk

    return read


class Archive:
    def __init__(self, path):
        if path.is_dir():
            self.read = ranges(path)
        else:
            with path.open("rb") as file:
                self.read = MmapSource(file)
        self.header = Reader(self.read).header()
        self.root = self.header["root_offset"], self.header["root_length"]
        self.directory = lru_cache(maxsize=128)(
            lambda o, n, read=self.read: deserialize_directory(read(o, n)))

    def get(self, z, x, y):
        tid = zxy_to_tileid(z, x, y)
        location = self.root
        for _ in range(4):
            entry = find_tile(self.directory(*location), tid)
            if entry is None:
                return None
            if entry.run_length:
                return self.read(self.header["tile_data_offset"] + entry.offset, entry.length)
            location = self.header["leaf_directory_offset"] + entry.offset, entry.length
        raise ValueError("PMTiles のディレクトリが深すぎます")

    def tiles(self):
        first = (4**ZOOM - 1) // 3
        end = first + 4**ZOOM

        yield from self.visit(self.root, end, first, end)

    def visit(self, location, limit, first, end):
        items = self.directory(*location)
        for i, item in enumerate(items):
            stop = items[i+1].tile_id if i+1 < len(items) else limit
            if item.tile_id >= end or stop <= first:
                continue
            if not item.run_length:
                yield from self.visit((self.header["leaf_directory_offset"] + item.offset, item.length), stop, first, end)
                continue
            if item.tile_id + item.run_length <= first:
                continue
            payload = self.read(self.header["tile_data_offset"] + item.offset, item.length)
            for tid in range(max(first, item.tile_id), min(end, item.tile_id + item.run_length)):
                yield tileid_to_zxy(tid), payload


def labels(payload, x, y):
    # 注記以外のレイヤーは座標を復号しない。点の MoveTo は原点からの差分。
    raw = gzip.decompress(payload) if payload.startswith(b"\x1f\x8b") else payload
    if b"Anno" not in raw:
        return
    message = tile.FromString(raw)
    for layer in message.layers:
        if layer.name != "Anno":
            continue
        for feature in layer.features:
            if feature.type != 1 or len(feature.geometry) != 3:
                continue
            tags = feature.tags
            attrs = {layer.keys[k]: layer.values[v] for k, v in zip(tags[::2], tags[1::2])}
            if "vt_code" not in attrs or "vt_text" not in attrs:
                continue
            code = attrs["vt_code"].ListFields()[0][1]
            name = attrs["vt_text"].string_value
            if code != 321 and not (code == 521 and name.endswith("ダム")):
                continue
            _, u, v = feature.geometry
            u, v = [(a >> 1) ^ -(a & 1) for a in (u, v)]
            if name and 0 <= u <= layer.extent and 0 <= v <= layer.extent:
                yield code, name, round((x+u/layer.extent)*SIDE), round((y+v/layer.extent)*SIDE)


def scan(archive):
    found = {}
    for (_, x, y), payload in archive.tiles():
        for item in labels(payload, x, y):
            found[item] = None
    if not found:
        raise ValueError("ズーム14の湖沼・ダム注記がありません")
    return list(found)
