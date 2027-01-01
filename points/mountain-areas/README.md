# 山域

[地点データの一覧](../README.md) · [開発ガイド](docs/development.md)

地図を縮小したときに、近くの山をまとめて山域名で表示するためのデータ。山頂とは別に管理するので、OSM と国土地理院のどちらの山頂にも使える。

[原本](mountain-areas.json)には、北海道から沖縄までの 168 山域を収録した。日高山脈や中国山地のような広い山域から、白馬連峰や鳳凰三山のような山群まで扱う。島や半島では、屋久島や本部半島のように地名を使って山をまとめた場所もある。

境界は山名を地図上でまとめるための目安。山頂の分布と周辺の標高から推定し、一部は手で引いた。海岸線や尾根、行政界には一致しない。山域に入らない山は個別に表示する。

| 山頂 | 山域（広い順） |
|---|---|
| 白馬岳 | 北アルプス → 後立山連峰 → 白馬連峰 |
| 北岳 | 南アルプス → 白峰三山 |
| 八経ヶ岳 | 紀伊山地 → 大峰山脈 |
| 韓国岳 | 霧島山 |
| 古見岳 | 西表島 |

## 使い方

[地点 JSON 版 6](../formats/data.md#山域の所属判定) の `type` が `area` の地点を読む。正式公開後は[地点カタログ](../README.md#公開データのカタログ)の ID `mountain-areas` で取得できる。

山名をまとめるときは、山頂の座標を含む山域を親から子へたどる。例えば奥穂高岳と北穂高岳は穂高連峰に、槍ヶ岳と南岳は槍ヶ岳周辺にまとまる。さらに広域では、両方を北アルプスにまとめられる。

山域名を置く位置には `longitude` と `latitude` を使う。山域全体を画面に収めるときは `boundary` の外接矩形を使う。

## 出典とライセンス

山域名や読み、山の位置関係は [Wikipedia 日本語版](https://ja.wikipedia.org/wiki/山脈と山地の一覧)の各記事の執筆者による情報を参照した。各地点の `wikipediaUrl` が参照記事を示す。確認した版は `provenance.revisionId` を `https://ja.wikipedia.org/w/index.php?oldid=` の末尾に付けて開ける。記事の本文や図は収録していない。資料の利用条件は [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/deed.ja)。[Wikidata](https://www.wikidata.org/) の項目に対応する場合は `wikidataUrl` を付けた（[CC0](https://www.wikidata.org/wiki/Wikidata:Licensing)）。

出典：国土地理院（最適化ベクトルタイル・日本の主な山岳標高一覧・自然地名・標高タイル）を加工して作成。[国土地理院の山頂](../gsi-peaks/README.md#出典とライセンス)の位置と[標高タイル](https://maps.gsi.go.jp/development/ichiran.html)（DEM10B）から、山域の境界と名称の表示位置を決めた。元資料の利用条件は[公共データ利用規約（第1.0版）](https://www.gsi.go.jp/kikakuchousei/kikakuchousei40182.html)を参照。
