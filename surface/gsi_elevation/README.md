# 国土地理院 全国標高データ

地理院タイルの DEM10B から全国の標高タイルを生成し、可逆 WebP で SQLite に収録する。

## 標高と等高線の比較

比較用の画面では、可逆 WebP から描く等高線と、元の標高値から抽出した 100 m 間隔のベクトル等高線を、同じ XYZ ズーム 10 の区画で見比べられる。

Python に NumPy と WebP 対応の Pillow を用意する。入力には [DEM10B の PNG](https://maps.gsi.go.jp/development/demtile.html) を `14/<x>/<y>.png` に並べたものを使う。リポジトリのルートから実行する。

```powershell
python surface/gsi_elevation/generate.py D:/Work/EarthData/GSI/DEM10B/14 build/elevation-preview --bounds 906 401 908 402 --standalone-preview
```

生成先の `index.html` をブラウザーで直接開く。タイルを選び、標高帯、WebP から描く等高線と標高帯、ベクトルの等高線を切り替える。拡大率は最大 32 倍。拡大後はドラッグで移動できる。生成時に各方式のファイルサイズの合計を表示する。

広い範囲を扱う場合は、`--standalone-preview` を省略すると表示に必要なタイルだけを読み込める。 `python -m http.server 8765 --bind 127.0.0.1 --directory build/elevation-preview` で配信し、[比較画面](http://127.0.0.1:8765/) を開く。

- `--bounds` はズーム 10 の範囲を `X_MIN Y_MIN X_MAX Y_MAX` の順で指定する。両端を含む。
- `--step` は WebP の標高の刻みを 25、50、100 m から選ぶ。既定は 25 m。
- `--tolerance` は等高線を簡略化するときの許容誤差をタイル画素で指定する。既定は 1 画素。

全国分は、全国の DEM10B を用意して次を実行する。`--all` は入力ファイルがある全区画を対象にし、有効な標高があるタイルだけを書き出す。

```powershell
python surface/gsi_elevation/generate.py D:/Work/EarthData/GSI/DEM10B/14 build/elevation-japan-z10 --all --jobs 8
```

[データビューワ](../../viewer/README.md#標高と等高線) に生成先の `tiles.json` をドラッグ＆ドロップする。タイルファイルは同じディレクトリに置く。

## 全国標高 SQLite の生成と配布

標高のみの SQLite に z5〜z12 を収録するには、全国の z12 タイルを DEM10B から生成し、z5〜z11 に縮小する。下位レベルは直上の 2 × 2 画素の有効値を平均し、同じ標高コードに丸める。

```powershell
python surface/gsi_elevation/generate.py D:/Work/EarthData/GSI/DEM10B/14 build/elevation-japan-z12 --all --zoom 12 --webp-only --jobs 8
python surface/gsi_elevation/pyramid.py build/elevation-japan-z12 build/elevation-lod --min-zoom 5
$generated = [DateTime]::UtcNow
$version = $generated.ToString("yyyyMMddTHHmmssZ")
$levels = 5..11 | ForEach-Object { "build/elevation-lod/z$_/tiles.json" }
cargo run --release --manifest-path surface/Cargo.toml -p surface-tool -- pack-elevation build/gsi-elevation-z12.sqlite3 $version $levels build/elevation-japan-z12/tiles.json
cargo run --release --manifest-path surface/Cargo.toml -p surface-tool -- validate build/gsi-elevation-z12.sqlite3
```

出力は[地表 SQLite の版2](../formats/sqlite.md#標高の画素と変換式)。変換式の係数・基準標高・欠損値は標高レイヤーに記録する。ビューワの「地表を開く」で標高 SQLite を追加すると、色別標高・等高線・標高から計算する陰影を使える。

配布準備の `-Dataset` には `gsi_elevation` を指定し、`gsi-elevation-z12.sqlite3`、同名の manifest、`LICENSE.txt` を用意する。加工・検査で最大ズームが z9・z10・z11 の分割版と各 manifest を追加する。範囲配布用の `gsi-elevation-z12.range.bin` と `gsi-elevation-z12.range.manifest.json` も作成する。ビューワでは、これらを開いて必要な区画だけを取得できる。タグは `gsi-elevation-<配布識別子>`。

```powershell
pwsh -NoProfile -File surface/scripts/prepare_release.ps1 -Dataset gsi_elevation -Package all -Database build/gsi-elevation-z12.sqlite3 -OutputDirectory build/gsi-elevation-release -DataTimestamp $generated.ToString("yyyy-MM-ddTHH:mm:ssZ")
```

下書き作成から正式公開までは[地表データの公開](../README.md#地表データの公開)を参照。

## 出力

- `tiles.json` にタイル座標、画素数、標高の刻み、基準標高、欠損値、出典、合計容量を記録する。
- `<x>-<y>.webp` は可逆 WebP。512 × 512 画素の四辺に補間用の 1 画素を足している。有効値は 0〜254、255 は欠損で、標高は `画素値 × 刻み + 基準標高` で復元する。基準標高は 25・50 m 刻みでは −50 m、100 m 刻みでは −100 m。既定の範囲は −50〜6,300 m。元の標高を丸め、範囲外は端の値にそろえる。
- `<x>-<y>.bin.gz` は gzip 圧縮した等高線。100 m 以上で 100 m ごとに元の標高値から線を抽出する。各線はリトルエンディアンの標高（符号付き 16 ビット）、点数（符号なし 32 ビット）、座標の順。座標はタイル左上を原点とする 1/16 画素単位で、前の点からの X、Y 差分をそれぞれ ZigZag と可変長整数で記録する。各線の最初の点の基準は (0, 0)。四辺をまたぐ線を収録しているので、描画時はタイルの表示範囲で切り取る。
- WebP からの描画では欠損画素を除いて標高を補間し、100 m・500 m に色の境界を置く。等高線は 500 m ごとの線を強調し、画面上の太さを拡大率から独立させる。

## PNG に変換して容量を比べる

既存の地表 SQLite の標高タイルだけを 8 ビットグレースケール PNG に変換して容量を比較できる。タイル座標、標高コード、森林・水域を保った出力を別ファイルに作る。

```powershell
python surface/gsi_elevation/to_png.py build/surface-elevation.sqlite3 build/surface-elevation-png.sqlite3 elevation-png --jobs 8
```

## 確認

```powershell
python -m unittest discover -s surface/gsi_elevation
```

地理院タイル（標高タイル）を加工して作成。[データの説明](https://maps.gsi.go.jp/development/demtile.html)・[国土地理院コンテンツ利用規約](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)。
