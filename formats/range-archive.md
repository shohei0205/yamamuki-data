# 範囲ダウンロード用アーカイブ形式

[配布 manifest の仕様](manifest.md#範囲配布の索引) · [山むき SQLite コンテナ仕様](sqlite.md)

範囲配布版では、地表や地形を表示に必要な区画だけ HTTP Range で取得できる。Release には従来の全国 SQLite と併せて、アーカイブ `*.range.bin` と外部索引 `*.range.manifest.json` を添付する。区画の索引はファイル末尾に入っており、保存済みのアーカイブは単体で開ける。外部 manifest には索引を取得するための位置と検証情報を載せる。

## 区画の決め方

座標は [地表 SQLite 仕様の XYZ](../surface/formats/sqlite.md#座標と画面上の配置) と同じ。区画の座標は、収録するタイルのズームに応じて z5 または z9 の祖先にそろえる。元タイルの座標・解像度はそのまま保存する。

| データ | 粗い側の z5 区画 | 詳細側の z9 区画 |
|---|---|---|
| ESA WorldCover | z5〜z8 | z9〜z12 |
| 国土地理院 DEM の地形 | z6〜z8 | z9〜z13 |

区画ズームを `q` とすると、元タイル `(z, x, y)` の配布区画は `(q, x >> (z - q), y >> (z - q))`。収録タイルのない区画は作らない。アーカイブ内では z5 区画を先に置き、z9 区画を続ける。同じ区画ズーム内は、四分木を北西・北東・南西・南東の順にたどる Morton 順で並べる。

一区画の SQLite は、対応する [地表 SQLite](../surface/formats/sqlite.md) または [地形 SQLite](../terrain/formats/sqlite.md) として単独で開ける。地形の区画はアーカイブ内で個別に gzip 圧縮しており、取得時に展開する。粗い地形区画には、差分復号に必要な親をたどり、区画外にある親も収録する場合がある。詳細地形区画の親参照は同じ z9 区画内で完結する。地形では、配布区画の座標だけで SQLite 内の全タイルの地理範囲を判断せず、SQLite の収録範囲も参照する。

## ファイルのバイト配置

```text
[区画1][区画2]…[gzip 圧縮した内蔵索引][索引の長さ 8 バイト][YMRANGE1]
```

- 地表は区画 SQLite のバイト列、地形は区画 SQLite を個別に gzip レベル6で圧縮したバイト列を順に連結する。区画間に区切りや詰め物は入れない。
- 索引は UTF-8、BOM なしの JSON オブジェクトを gzip 圧縮して記録する。
- 最後の 16 バイトは、圧縮後の索引の長さを表す符号なし 64 ビット整数（リトルエンディアン）と、ASCII の識別子 `YMRANGE1`。長さに末尾の 16 バイトは含めない。
- アーカイブ全体が `N` バイト、圧縮後の索引が `L` バイトなら、索引は `N - 16 - L` バイト目から始まる。最後の区画はその直前で終わる。

## 内蔵索引のデータ構造

gzip 展開後の JSON は [内蔵索引の JSON Schema](../schemas/range-index.schema.json) に従う。オブジェクトは次の項目を持つ。

| 項目 | JSON の型 | 内容 |
|---|---|---|
| `schemaFormat` | string | 地表は `yamamuki-surface-range`、地形は `yamamuki-terrain-range` |
| `schemaVersion` | integer | `1`。外部 manifest の `dataSchemaVersion` と一致する |
| `datasetId` | string | 区画 SQLite の `datasets.id` と同じ値 |
| `version` | string | 区画 SQLite の `datasets.data_version` と同じ配布版 |
| `title` | string | 任意。表示名。外部 manifest の `name` と同じ値 |
| `downloadUrl` | string | アーカイブの配布 URL。外部 manifest から開く場合は、その manifest の URL を使う |
| `surface_layers` | array | 地表で任意。外部 manifest と同じ形式のレイヤー一覧 |
| `rangeSectionGroups` | array | 同じ配布区画ズームと収録レベルの組でまとめたグループ。1 件以上 |

各グループは次の項目を持つ。グループは `z`、次に `levels` の数値配列の辞書順に並ぶ。

| 項目 | JSON の型 | 内容 |
|---|---|---|
| `z` | integer | 配布区画のズーム。5 または 9 |
| `levels` | array | 収録する元タイルのズーム。1 件以上の整数を重複なく昇順に並べる。z5 区画は 5〜8、z9 区画は 9〜13 |
| `encoding` | string | 地表は `raw` で SQLite のバイト列をそのまま収録する。地形は `gzip` で区画ごとに圧縮する |
| `sections` | array | グループ内の区画を `offset` 順に並べた配列。1 件以上 |

各区画は次の項目を持つ。同じ XYZ は索引全体で一度だけ現れる。

| 項目 | JSON の型 | 内容 |
|---|---|---|
| `x`, `y` | integer | 区画の XYZ のうち x と y。0 以上で `2^z` 未満 |
| `offset` | integer | アーカイブ先頭からの開始バイト位置。全区画を `offset` で並べ直すと最初は 0、以降は直前の `offset + sizeBytes` と一致する |
| `sizeBytes` | integer | アーカイブ内で区画が占めるバイト数。gzip 区画では圧縮後の値。正の整数 |
| `sha256` | string | アーカイブ内の区画の SHA-256。gzip 区画では圧縮後のバイト列を対象とする。小文字の16進数64文字 |
| `uncompressedSizeBytes` | integer | `encoding` が `gzip` の区画では必須。展開後のデータのバイト数。正の整数 |
| `uncompressedSha256` | string | `encoding` が `gzip` の区画では必須。展開後のデータの SHA-256。小文字の16進数64文字 |

## 取得と検証

### HTTP で区画を取得する

1. [外部 manifest](manifest.md#範囲配布の索引) でデータ版を確認する。索引がキャッシュにあれば、`rangeIndex.sha256` で照合して再利用する。
2. 索引が必要なときは `rangeIndex` の開始位置とサイズを使って 1 回の HTTP Range で取得する。`206 Partial Content` と `Content-Range`、バイト数、圧縮後の SHA-256 を照合し、gzip を展開する。
3. 内蔵索引の形式・版・データセットが manifest と一致することを確認する。`rangeSectionGroups` を展開し、指定範囲に重なる区画を `offset` 順で選ぶ。全国の粗いデータだけ取得する場合は、すべての z5 区画を選ぶ。
4. `downloadUrl` に `Range: bytes=開始-終了` と `Accept-Encoding: identity` を付けて GET を送る。開始は `offset`、終了は `offset + sizeBytes - 1`。開始位置が 4096、サイズが 8192 バイトなら `Range: bytes=4096-12287` を指定する。ファイル上で隣接する区画は一度の Range で取得できる。
5. `206 Partial Content` と `Content-Range` を照合し、取得した区画ごとのバイト数と SHA-256 を確認する。gzip 区画は展開し、`uncompressedSizeBytes` と `uncompressedSha256` を確認してから SQLite として保存する。

索引と各区画の取得では、`Content-Range` の開始・終了・アーカイブ全体のサイズを照合する。アーカイブ全体を取得した場合は、外部 manifest の `sizeBytes` と `sha256` を使って検証できる。

### 保存済みアーカイブを開く

末尾の 16 バイトから識別子と索引の長さを取得し、索引を読み出して展開する。区画を取得する操作では、索引に記載された位置とサイズで区画を切り出し、HTTP 取得と同じ手順で検証・展開する。
