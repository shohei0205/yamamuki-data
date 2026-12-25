# 国土地理院の湖沼・ダム（gsi-lakes-dams）

[地点データの一覧](../README.md)に戻る

山から見える湖面や堤頂に名前を表示するための[全国版の原本](gsi-lakes-dams-source.json)。湖沼 2,150 件とダム 975 件を収録した。建造物の [landmarks](../landmarks/README.md) とは別に配布する。

## 収録条件

国土地理院の最適化ベクトルタイルのズーム 14 から、湖沼の注記（321）と名称が「ダム」で終わる注記（521）を探す。湖の面積やダムの長さだけでは除外しない。水域や標高を特定できない場合、複数の名前で同じ水域を指す場合などは保留する。

| 種別 | 候補 | 収録 | 保留 |
|---|---:|---:|---:|
| 湖沼 | 4,334 | 2,150 | 2,184 |
| ダム | 1,467 | 975 | 492 |

[sites.json](sites.json) の `include` は、既に確認した 419 件の名称と位置を再生成時にも照合するために使う。ほかの候補と重複するときはこの 419 件を優先する。`review` は保留する地点と理由、`reservoirs` は湖とダムの対応。地点 ID は `gsi-lakes-dams:`、種別、ズーム 14 の各タイルを 4,096 等分した地図全体での注記の X・Y 座標から作る。注記が移動した場合は、削除と追加の差分から同じ施設かどうかを確認する。

## 表示範囲と標高の求め方

- 湖面は水域（WA 5200）と DEM10B の最頻標高を照合する。従来の広域探索では注記の周囲を最大 20 タイルまで広げ、面積 1 km² 以上の湖を確認する。ダムとの対応がある湖と全国走査で加える湖は、注記を含む水域から抽出する。
- 同じ高さの画素が少ない小さな湖では、幅約 20 m 以上の水域から約 50 m を超えて延びる細い流入河川を切り離す。岸から約 10 m 以上離れた地点の標高のうち 65% 以上が中央値の前後 1 m に収まれば、その中央値を使う。対応を指定したダムとは、表示範囲の距離が 30 m 以内で水面が天端より低いことを確認する。
- 湖沼のみに、表示用に簡略化する前の湖面積 `areaM2`（島を除き 1 m² 単位）、最小外接矩形の長辺 `boundingBoxWidthM` と短辺 `boundingBoxDepthM`（0.1 m 単位）を記録する。WGS84 楕円体上の湖面を湖の中央付近の接平面に投影し、自由に回転した長方形の面積を最小化する。奥行きは水深を表さない。
- 湖の代表点は内接円の中心から求める。表示用に約 0.05 km² 未満の島を省き、面積差 1% 以内、陸と水が入れ替わる範囲が湖面積の 5% 以内になるように岸線を簡略化する。全国版ではさらに、直前の湖面との面積差 5% 以内、陸と水の入れ替わり 15% 以内で頂点を減らす。代表点と島を保ち、注記から離れず、隣の湖と重ならない場合だけ適用する。ダムとの対応を指定した湖は追加の簡略化をしない。
- ダムは堤体（WStrA 5401）の外周で貯水池に沿う部分を表示線とする。中央 70% に置いた 41 本の横断線のうち 33 本以上で最高点を拾える標高タイルを DEM1A、DEM5A、DEM10B の順に探し、中央値を天端標高とする。標高の 80 パーセンタイルと 20 パーセンタイルの差が 2 m を超える場合は保留する。従来の優先地点は表示線の長さも 150 m 以上あることを確認する。
- 堤体と湖面を対応付けられない場合は、湖岸の直線区間に沿って 5 m ごとに断面を調べる。上流側に水面があり、下流側に落差がある最高点を直線で結ぶ。注記との距離 15 m 以内、長さ 75 m 以上、標高の幅 1.25 m 以内、直線からのずれ 6 m 以内、断面の連続率 90% 以上、落差 7 m 以上を満たす DEM1A または DEM5A の推定線を使う。該当する 93 件は表示線が堤頂の一部分だけになる場合がある。
- ダムの代表点は表示線の中点。水面標高を推定できた場合は天端が水面より高いことを確認する。比較できなかった 605 件は確認用 CSV で「水面不明」と表示する。

表示用の近似なので、実際の水位や測量した堤頂線とは異なる。ブラウザ版 [viewer.html](../viewer.html) とネイティブ版で湖面と堤頂線を確認できる。

## 生成手順

原本を更新するときだけ手元で生成する。以下はリポジトリ直下で Python 3.12 と Git Bash を使う例。既に元データがある場合はそのパスを指定する。

```bash
python -m pip install -r points/gsi-lakes-dams/requirements.txt
cache=points/gsi-lakes-dams/build/cache
python -m points.gsi-peaks.scripts.download_vector --cache "$cache"
python -m points.gsi-lakes-dams.scripts.generate \
  --archive "$cache/optimal_bvmap-v1.pmtiles" --dem "$cache/DEM10B" --fetch-dem
```

山頂データと共用できる PMTiles 全体は約 17 GB。取得済みの分割キャッシュを使う場合は `--archive` に `開始バイト-長さ.range` のあるフォルダを指定する。全国のズーム 14 のディレクトリと本文が必要。

`--fetch-dem` は必要になった PNG を 1 件ずつ取得する。DEM10B/14、DEM5A/15、DEM1A/17 の下にそれぞれ `{x}/{y}.png` を保存する。404 は同じ場所の `.missing` に記録し、通信エラーは処理を止める。元データを更新するときは別のキャッシュを使う。手元のタイルで再計算するときは `--fetch-dem` を外し、必要なら `--workers 8` などで並列数を指定する。地理院の更新や取得済みの標高タイルの違いで結果が変わり得る。

### 原本の更新

1. `build/gsi-lakes-dams.csv` で候補ごとの収録・保留理由や標高を調べる。`build/candidates.json` は堤頂線の補完前の中間ファイル。同じ元データ・抽出処理・設定で後処理だけやり直すときは、生成コマンドに `--candidates points/gsi-lakes-dams/build/candidates.json` を加える。
2. `build/gsi-lakes-dams-source.json` をビューワーで開き、湖岸や堤頂線を確認する。問題があれば生成処理や収録条件を直して再生成する。
3. 確認した原本と [snapshot.json](snapshot.json) を対で更新する。出典要約には生成日時、参照元、候補数、種別ごとの件数、原本と収録条件の SHA-256 を記録する。配信元の作成日が不明なため `sourceDate` は null とする。

```bash
cd points/gsi-lakes-dams
cp build/gsi-lakes-dams-source.json build/snapshot.json .
git add gsi-lakes-dams-source.json snapshot.json
cd ../..
```

原本は ID 順に 1 地点 1 行とし、生成日時を含めない。PR の実行概要で追加・削除、名称・標高・形状・代表点の変更件数を確認できる。

## テスト

```bash
python -m unittest discover -s points/gsi-lakes-dams/tests -v
python -m unittest discover -s points/tests -v
GH_REPO=shohei0205/yamamuki-data python -m points.gsi-lakes-dams.scripts.release prepare --version 20261225T010203Z-1-1
```

全国版の原本を照合し、合成タイルや標高断面を使ったテストを行う。ブラウザ版のテストには Node.js が必要。最後のコマンドの版は例で、配布用ファイルは `dist/` に保存する。

## 配布手順

[国土地理院の湖沼・ダムの下書き生成 Action](../../.github/workflows/release-gsi-lakes-dams.yml) を手動実行する。コミットした原本と出典要約を検査し、作成者を加えて gzip、manifest、LICENSE を作る。地理院の元データや受け渡し用の下書きは不要。作業ブランチでは生成物を artifact に 7 日間保存する。`main` では下書き Release を作成する。[共通の公開手順](../../README.md#確認済みデータの公開)で試用公開し、確認後に正式公開する。正式版の参照先は `points/gsi-lakes-dams/manifest.json`。

## 出典とライセンス

出典：国土地理院（最適化ベクトルタイル・標高タイル）を加工して作成。[国土地理院コンテンツ利用規約（PDL-1.0）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html) を参照。OSM は使わない。
