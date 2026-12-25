# 湖沼とダム（gsi-landmarks）

[地点データの一覧](../README.md)に戻る

山から見えている湖面や堤体の上に名前を置くための地点データ。対象は [sites.json](sites.json) で選んだ 12 湖と 5 ダム。全国の全施設を網羅するものではない。建造物の [landmarks](../landmarks/README.md) とは別に配布する。

## 収録候補

| 湖沼 | ダム | 天端標高の資料 |
|---|---|---|
| 黒部湖 | 黒部ダム | [現地案内図の紹介（1,454 m）](https://netlog.jpn.org/r271-635/2024/09/tateyama-02.html) |
| 宮ヶ瀬湖 | 宮ヶ瀬ダム | [関東地方整備局（290 m）](https://www.ktr.mlit.go.jp/ktr_content/content/000643299.pdf#page=7) |
| 奥多摩湖 | 小河内ダム | [東京都水道局（530 m）](https://www.waterworks.metro.tokyo.lg.jp/suigen/antei/ogochi/) |
| 奥利根湖 | 矢木沢ダム | [水資源機構（856 m）](https://www.water.go.jp/kanto/numata/03_yagisawa/yagisawa002.html) |
| ならまた湖 | 奈良俣ダム | [水資源機構（896 m）](https://www.water.go.jp/kanto/numata/04_naramata/naramata002.html) |
| 琵琶湖、中禅寺湖、芦ノ湖、河口湖、諏訪湖 | — | — |
| 霞ヶ浦（西浦）、北浦 | — | — |

## 表示範囲の求め方

1. ズーム 14 の最適化ベクトルタイルで湖沼の注記（321）とダムの注記（521）を名称で探す。対象範囲内で一意に特定できない場合は停止する。
2. 水域（WA 5200）をタイル境界で切って結合する。注記から 1 タイル幅以内の水域で DEM10B の最頻値を求め、推定水面標高とする。現在の水位や満水位とは異なる。
3. 推定値との差が 0.75 m 以内の画素を含む 4 × 4 画素の区画を約 30 m 広げ、水域と重ねる。細い水路を切り離し、注記を含む面を優先し、注記が陸上の場合は付近で最大の面を採用する。代表点は簡略化した面に内接する円の中心から求める。霞ヶ浦と北浦は標高だけでは分離できないため、北利根橋と神宮橋付近にそれぞれ区切り線（`outlet`）を指定する。流入河川の一部が残る場合や細い入り江が途切れる場合がある。
4. ダム面（WStrA 5401）の外周を折れ角で分けて、湖面に最も長く沿う部分を採用する。黒部ダムでは両翼を含めるため折れ角の上限を 53 度から 85 度に緩める。線の中点を代表点にする。線は名前を置くための近似で、測量した堤頂線や公称堤頂長とは異なる。
5. 天端標高は斜面を拾いやすい DEM から推定せず、上表の資料から入力する。湖面が天端以上になった場合は停止する。

表示用の湖面では、面積が約 0.05 km² 未満の島を省く。その後、湖ごとに岸線を簡略化し、緯度経度を小数 4〜7 桁に丸める。小島を省いた湖面と比べて面積差が 1% 以内で、陸と水が入れ替わる範囲の合計が湖面積の 5% 以内に収まる形を選ぶ。条件を満たさない場合は代表点の計算に使った形に戻す。小島や細い入り江では、実際の陸上に水面や名前が表示されることがある。

[地点 JSON 版 6](../formats/data.md) の代表座標と標高は一覧、検索、方位計算に使う。ネイティブ版は景色モードで `labelGeometry` から表示位置を選ぶ。俯瞰と景色の両方で、湖面とダムの線を地形に重ねて表示できる。

## 生成手順

リポジトリ直下で Python 3.12 を使う。元データは既存のローカルキャッシュを優先する。

- [最適化ベクトルタイルの PMTiles](https://cyberjapandata.gsi.go.jp/xyz/optimal_bvmap-v1/optimal_bvmap-v1.pmtiles) は [国土地理院の山頂](../gsi-peaks/README.md) と共用できる。対象範囲のズーム 14 を保持した部分ファイルでもよい。
- [標高タイル DEM10B](https://maps.gsi.go.jp/development/ichiran.html) の PNG を `DEM10B/14/{x}/{y}.png` に置く。対象は各 `bounds`（西端・南端・東端・北端の順）の水域を含むタイル。生成処理は通信しない。

```bash
python -m pip install -r points/gsi-landmarks/requirements.txt
python -m points.gsi-landmarks.scripts.generate --archive optimal_bvmap-v1.pmtiles --dem DEM10B
GH_REPO=shohei0205/yamamuki-data python -m points.gsi-landmarks.scripts.release prepare --version 20261225T000000Z-1-1
```

原本は `points/gsi-landmarks/build/gsi-landmarks.json`。検査後に `dist/` に gzip、manifest、LICENSE を作る。版は例。新しい対象は名称と固定 ID、探索範囲を追加し、ダムは天端標高と出典も記載する。再生成のたびに別の湖との結合や範囲の欠落、標高を確認する。

## テスト

```bash
python -m unittest discover -s points/gsi-landmarks/tests -v
```

合成タイルで島・流入河川・欠損標高・分割されたダム面を検査し、原本から配布用のファイルとカタログを作って照合する。

## 配布手順

確認済みの原本だけを受け渡し用の下書きに添付する。次は Git Bash での例。

```bash
file=points/gsi-landmarks/build/gsi-landmarks.json
tag=input-gsi-landmarks-$(date -u +%Y%m%dT%H%M%SZ)
sha256sum "$file"
gh release create "$tag" "$file" --target main --draft --latest=false --title "[draft] $tag" --notes '<!-- yamamuki-data:temporary-draft:v1 -->'
```

[下書き生成 Action](../../.github/workflows/release-gsi-landmarks.yml) の `source_tag` に上のタグ、`sha256` に原本の SHA-256 を指定する。作業ブランチでは検査済み配布ファイルを artifact に保存する。main では `gsi-landmarks-<版>` の配布用下書きを別に作る。受け渡し用は公開しない。配布用を[共通の公開手順](../../README.md#確認済みデータの公開)で試用公開し、確認後に正式公開する。正式版の参照先は `points/gsi-landmarks/manifest.json`。

## 出典とライセンス

出典：国土地理院（最適化ベクトルタイル・標高タイル）を加工して作成。[国土地理院コンテンツ利用規約（PDL-1.0）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html) を参照。ダムの天端標高は上表の資料を参照し、各提供元の利用条件に従う。OSM は使わない。
