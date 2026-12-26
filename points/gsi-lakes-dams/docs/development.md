# 国土地理院の湖沼・ダムの開発ガイド

[国土地理院の湖沼・ダムの利用方法](../README.md) · [地点データの開発ガイド](../../docs/development.md) · [共通の公開手順](../../../docs/publishing.md)

## 収録候補の管理

[sites.json](../sites.json) の `include` は、既に確認した 419 件の名称と位置を再生成時にも照合するために使う。ほかの候補と重複するときはこの 419 件を優先する。`review` は保留する地点と理由、`reservoirs` は湖とダムの対応。地点 ID は `gsi-lakes-dams:`、種別、ズーム 14 の各タイルを 4,096 等分した地図全体での注記の X・Y 座標から作る。注記が移動した場合は、削除と追加の差分から同じ施設かどうかを確認する。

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

1. `build/gsi-lakes-dams.csv` で候補ごとの収録・保留理由や標高を調べる。`build/candidates.json` は堤頂線と湖面を補完する前の中間ファイル。同じ元データ・抽出処理・設定で後処理だけやり直すときは、生成コマンドに `--candidates points/gsi-lakes-dams/build/candidates.json` を加える。
2. `build/reservoirs.csv` で湖面の補完候補の判定、補完前後の面積、元の湖面からの最大延長の概算を確認する。最大延長は簡略化前の形状から求める。流入河川や別の貯水池を取り込んでいないか、`build/gsi-lakes-dams-source.json` をビューワーで開き、湖岸や堤頂線を確認する。問題があれば生成処理や収録条件を直して再生成する。
3. 確認した原本と [snapshot.json](../snapshot.json) を対で更新する。出典要約には生成日時、参照元、候補数、種別ごとの件数、原本と収録条件の SHA-256 を記録する。配信元の作成日が不明なため `sourceDate` は null とする。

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

[国土地理院の湖沼・ダムの下書き生成 Action](../../../.github/workflows/release-gsi-lakes-dams.yml) を手動実行する。コミットした原本と出典要約を検査し、作成者を加えて gzip、manifest、LICENSE を作る。地理院の元データや受け渡し用の下書きは不要。作業ブランチでは生成物を artifact に 7 日間保存する。`main` では下書き Release を作成する。[共通の公開手順](../../../docs/publishing.md#確認済みデータの公開)で試用公開し、確認後に正式公開する。正式版の参照先は `points/gsi-lakes-dams/manifest.json`。
