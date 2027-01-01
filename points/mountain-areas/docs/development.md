# 山域の開発ガイド

[山域の README](../README.md) · [地点の開発ガイド](../../docs/development.md)

## 原本の編集

[山域の原本](../mountain-areas.json)を直接編集する。Wikipedia 日本語版で山域名と読み、周囲の山との関係を調べる。記事が別のページに転送された場合は転送先を確認し、`wikipediaUrl` と `provenance.revisionId` に記事の URL と版番号を記録する。表示名や親子関係は地図の用途に合わせて決める。

[国土地理院の山頂の原本](../../gsi-peaks/gsi-peaks-source.json)から、山域の広がりを確認する基準山頂を選び、`provenance.referencePeakIds` に ID を記録する。同名の山は座標で区別する。これは全所属山頂の一覧ではない。参照した原本の版は `metadata.sources` に記録する。

[ご当地アルプス](local-alps.md)のように、地域の通称を採用した根拠が別にある場合は、`provenance.localSourceUrls` に資料の HTTPS URL を配列で記録する。範囲が同じ呼び名は別名にし、一部の尾根を指す場合は子山域にする。

地理院の山頂原本に該当する山頂がない場合は、地元の資料と地理院の標高タイルを照合して境界を手で引く。`referencePeakIds` を空配列にし、`radiusKm` は指定しない。この場合は `localSourceUrls` と `provenance.terrainAnchors` が必要。後者には尾根を確認した境界内の異なる 2 地点以上を、それぞれ `longitude` と `latitude` を持つオブジェクトとして記録する。地形の基準点は山頂の地点データには追加しない。

- ID は `mountain-areas:` に小文字の英数字とハイフンで短い名前を付ける。山域名や親を変えても ID は維持する。
- 最上位の `parentId` は `null` にする。子には親の ID を指定する。階層の深さに制限はない。
- 境界は GeoJSON の Polygon または MultiPolygon で、座標は経度、緯度の順に書く。各リングの始点と終点をそろえる。隣り合う山域で境界を共有するときは座標を合わせる。
- 表示位置は山域の内側に置く。優先して表示したい山域ほど `priority` を大きくする。件数を変えたら `metadata.pointCount` と所属のテストも見直す。

## 境界案の作り直し

[テスト](#テスト)の環境に Pillow を追加し、[国土地理院の標高タイル](https://maps.gsi.go.jp/development/ichiran.html)（DEM10B）を `14/x/y.png` の形で手元に用意する。次の例では `14` までのパスを指定する。

```bash
python -m pip install Pillow==12.3.0
python -m points.mountain-areas.scripts.suggest_boundaries /path/to/DEM10B/14
```

結果は `points/mountain-areas/build/mountain-areas.json` に出る。原本と比較し、山頂の所属や表示位置を確認してから変更を取り込む。配布処理と CI は原本を使うため、タイルを用意する必要はない。

1. 子の基準山頂を親にも含める。`provenance.radiusKm` のない山域は手で引いた境界と表示位置を保つ。全国版の初回は北アルプス、穂高連峰、槍ヶ岳周辺が該当する。
2. 経度 1 度を 90 km、緯度 1 度を 111 km と近似する。基準山頂から指定半径の位置で 16 方向の標高を調べ、山頂より低い方向は高低差に応じて最大 35% 縮める。標高が欠けた方向は半径を維持する。
3. 同じ山域内の輪郭をまとめ、隣の山域と競合する部分は最も近い基準山頂の側に分ける。手描きの山域を優先し、子の範囲は親の境界で切る。座標の丸めによる重なりを防ぐため、約 1 m 内側を境界にする。
4. 最も広い部分の中心に近い基準山頂を表示位置に選ぶ。標高が 1,000 m 高いと、中心に 1 km 近いのと同じ扱いにする。

## テスト

リポジトリのルートで Python 3.12 を使う。原本と[山域用スキーマ](../../schemas/mountain-areas-v6.schema.json)を照合し、親の参照切れや循環、親からのはみ出し、同じ階層で親が共通する山域の重なりを検査する。最上位の山域同士も検査する。

```bash
python -m pip install -r points/mountain-areas/requirements.txt
python -m unittest discover -s points/mountain-areas/tests -v
```

## 生成と公開

次の例では、公開せずに `points/mountain-areas/dist/` に `mountain-areas.json.gz`、`manifest.json`、`LICENSE.txt` を作る。

```bash
GH_REPO=shohei0205/yamamuki-data python -m points.mountain-areas.scripts.release_mountain_areas prepare --version 20270101T000000Z-1-1
```

[生成 Action](../../../.github/workflows/release-mountain-areas.yml) を手動で実行すると、作業ブランチでは生成物を 7 日間保存し、main では下書き Release を作る。境界と出典を確認してから[共通の公開手順](../../../docs/publishing.md#確認済みデータの公開)に従う。
