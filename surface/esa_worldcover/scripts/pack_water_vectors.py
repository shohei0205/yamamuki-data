"""水域 MVT の PMTiles を Viewer で開ける山むき SQLite に変換する。"""

import argparse
import json
import mmap
import sqlite3
import tempfile
from contextlib import closing
from datetime import datetime, timezone
from pathlib import Path

from pmtiles.reader import Reader, all_tiles
from pmtiles.tile import Compression, TileType

SCHEMA = Path(__file__).resolve().parents[2] / "common/src/schema.sql"
SOURCE = "国土地理院最適化ベクトルタイル"


def convert(source, output, version):
    if output.exists():
        raise FileExistsError(output)
    with source.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as archive:
        def read(offset, size):
            body = archive[offset:offset+size]
            if len(body) != size:
                raise ValueError("PMTiles が途中で終わっています")
            return body

        reader = Reader(read)
        header = reader.header()
        info = reader.metadata()
        if header["tile_type"] != TileType.MVT or header["tile_compression"] != Compression.GZIP:
            raise ValueError("gzip 圧縮の MVT を含む PMTiles が必要です")
        if [item["id"] for item in info.get("vector_layers", [])] != ["water"]:
            raise ValueError("water レイヤーだけを含む PMTiles が必要です")

        with tempfile.TemporaryDirectory(dir=output.parent) as temp:
            database = Path(temp) / output.name
            with closing(sqlite3.connect(database)) as db, db:
                db.executescript(SCHEMA.read_text(encoding="utf-8"))
                db.execute("PRAGMA foreign_keys=ON")
                db.executescript("""
                    CREATE TABLE surface_vector_tiles (
                        dataset_key INTEGER NOT NULL,
                        layer_key INTEGER NOT NULL,
                        z INTEGER NOT NULL,
                        x INTEGER NOT NULL CHECK(x >= 0 AND x < (1 << z)),
                        y INTEGER NOT NULL CHECK(y >= 0 AND y < (1 << z)),
                        payload BLOB NOT NULL CHECK(length(payload) > 0),
                        PRIMARY KEY(dataset_key, layer_key, z, x, y),
                        FOREIGN KEY(dataset_key, layer_key, z) REFERENCES surface_levels
                    ) WITHOUT ROWID, STRICT;
                """)
                metadata = {
                    "sources": [{
                        "name": SOURCE,
                        "source": "https://github.com/gsi-cyberjapan/optimal_bvmap",
                        "attribution": f"{SOURCE}を加工して作成",
                        "license": "国土地理院コンテンツ利用規約 https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html",
                        "changes": "水域面をベクトルタイルに変換",
                    }],
                    "sourceArchiveHeaderSha256": info.get("sourceArchiveHeaderSha256"),
                }
                db.execute("INSERT INTO datasets VALUES (1, ?, 'surface', ?, ?, 1, ?)",
                           ("gsi-water-vector", "地理院の水域面（ベクトル）", version,
                            json.dumps(metadata, ensure_ascii=False)))
                db.execute("INSERT INTO surface_layers VALUES (1, 1, 'water-vector', 'mask', 20, ?, ?)",
                           (json.dumps([SOURCE], ensure_ascii=False),
                            json.dumps({"color": [114, 172, 204, 255], "vectorEncoding": "mvt-gzip"})))
                levels = range(header["min_zoom"], header["max_zoom"] + 1)
                db.executemany("INSERT INTO surface_levels VALUES (1, 1, ?, ?, 256)",
                               ((z, f"z{z}") for z in levels))
                db.executemany("INSERT INTO surface_vector_tiles VALUES (1, 1, ?, ?, ?, ?)",
                               ((z, x, y, body) for (z, x, y), body in all_tiles(read)))
                stored = db.execute("SELECT z, count(*) FROM surface_vector_tiles GROUP BY z ORDER BY z").fetchall()
                if [z for z, _ in stored] != list(levels) or sum(n for _, n in stored) != header["addressed_tiles_count"]:
                    raise ValueError("PMTiles と SQLite の収録範囲が一致しません")
            database.rename(output.resolve())
    return stored


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--version", default=datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ"))
    args = parser.parse_args()
    for z, count in convert(args.source, args.output, args.version):
        print(f"z{z}: {count}")


if __name__ == "__main__":
    main()
