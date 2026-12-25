//! 景色モードで、地形に隠れていない堤頂や湖面から表示位置を選ぶ。
use crate::points::project;
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::sync::Arc;
use yamamuki_terrain_view::PointShape;

type XY = [f64; 2];
type Hit = [f32; 4];
const GRID: usize = 48;

#[derive(Deserialize)]
#[serde(tag = "type", content = "coordinates")]
pub enum Geometry {
    LineString(Vec<XY>),
    Polygon(Vec<Vec<XY>>),
}

pub struct Samples {
    pub positions: Vec<XY>,
    pub shape: Arc<PointShape>,
    // 湖面だけ、各格子に対応する照会番号を持つ。島や陸地は空欄。
    cells: Vec<Option<usize>>,
}

fn world([lon, lat]: XY) -> Result<XY> {
    ensure!(
        (-180. ..=180.).contains(&lon) && (-85. ..=85.).contains(&lat),
        "表示範囲の座標が不正です"
    );
    Ok(project(lat, lon))
}

fn distance(a: XY, b: XY) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

impl Geometry {
    pub fn samples(self) -> Result<Samples> {
        match self {
            Self::LineString(coords) => {
                let line = coords.into_iter().map(world).collect::<Result<Vec<_>>>()?;
                let length: f64 = line.windows(2).map(|s| distance(s[0], s[1])).sum();
                ensure!(length > 0., "ダムの表示線に長さがありません");
                let mut positions = Vec::new();
                let mut offset = 0.;
                for pair in line.windows(2) {
                    let (a, b) = (pair[0], pair[1]);
                    let span = distance(a, b);
                    if span == 0. {
                        continue;
                    }
                    while positions.len() < 64 {
                        let t = (length * positions.len() as f64 / 64. - offset) / span;
                        if t > 1. {
                            break;
                        }
                        positions.push([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
                    }
                    offset += span;
                }
                positions.push(*line.last().unwrap());
                Ok(Samples {
                    positions,
                    cells: Vec::new(),
                    shape: Arc::new(PointShape::new(
                        &line.windows(2).map(|p| (p[0], p[1])).collect::<Vec<_>>(),
                        false,
                    )?),
                })
            }
            Self::Polygon(rings) => {
                let mut min = [1_f64; 2];
                let mut max = [0_f64; 2];
                let mut edges = Vec::new();
                for ring in rings {
                    ensure!(
                        ring.len() >= 4 && ring.first() == ring.last(),
                        "湖面の輪郭が閉じていません"
                    );
                    let ring = ring.into_iter().map(world).collect::<Result<Vec<_>>>()?;
                    for pair in ring.windows(2) {
                        for i in 0..2 {
                            min[i] = min[i].min(pair[0][i]);
                            max[i] = max[i].max(pair[0][i]);
                        }
                        edges.push((pair[0], pair[1]));
                    }
                }
                let at = |axis: usize, i: usize| {
                    min[axis] + (max[axis] - min[axis]) * (i as f64 + 0.5) / GRID as f64
                };
                let mut positions = Vec::new();
                let mut cells = vec![None; GRID * GRID];
                for row in 0..GRID {
                    let y = at(1, row);
                    // 外周と穴をまとめて走査し、交点の間を交互に採用する。
                    let mut xs: Vec<_> = edges
                        .iter()
                        .filter_map(|(a, b)| {
                            ((a[1] > y) != (b[1] > y))
                                .then(|| a[0] + (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]))
                        })
                        .collect();
                    xs.sort_by(f64::total_cmp);
                    for col in 0..GRID {
                        let x = at(0, col);
                        if xs.partition_point(|&v| v < x) % 2 == 1 {
                            cells[row * GRID + col] = Some(positions.len());
                            positions.push([x, y]);
                        }
                    }
                }
                Ok(Samples {
                    positions,
                    cells,
                    shape: Arc::new(PointShape::new(&edges, true)?),
                })
            }
        }
    }
}

impl Samples {
    pub fn is_lake(&self) -> bool {
        !self.cells.is_empty()
    }

    pub fn visible(&self, hits: &[Hit], aspect: f32) -> Option<Hit> {
        let mut sum = [0.; 2];
        let mut total = 0.;
        let mut add = |point: Hit, weight: f32| {
            sum[0] += point[0] * weight;
            sum[1] += point[1] * weight;
            total += weight;
        };
        if self.is_lake() {
            // 投影後の隣接する格子点で三角形を作り、画面上の面積で重み付けする。
            // 島や見えないマスをまたぐ三角形は作らない。
            for row in 0..GRID - 1 {
                for col in 0..GRID - 1 {
                    let i = row * GRID + col;
                    let mut vertices = [[0.; 4]; 4];
                    let mut n = 0;
                    for j in [i, i + 1, i + GRID + 1, i + GRID] {
                        if let Some(k) = self.cells[j]
                            && hits[k][3] >= 0.5
                        {
                            vertices[n] = hits[k];
                            n += 1;
                        }
                    }
                    let a = vertices[0];
                    for k in 2..n {
                        let b = vertices[k - 1];
                        let c = vertices[k];
                        let area =
                            ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs();
                        for p in [a, b, c] {
                            add(p, area);
                        }
                    }
                }
            }
        } else {
            // 隠れた区間を除き、各線分の中点を画面上の長さで重み付けする。
            for pair in hits.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                if a[3] >= 0.5 && b[3] >= 0.5 {
                    let length = ((a[0] - b[0]) * aspect).hypot(a[1] - b[1]);
                    add(a, length);
                    add(b, length);
                }
            }
        }
        let visible = hits.iter().copied().filter(|p| p[3] >= 0.5);
        // 格子が一列しか見えない場合などは、候補点の平均を使う。
        if total == 0. {
            for p in visible.clone() {
                sum[0] += p[0];
                sum[1] += p[1];
                total += 1.;
            }
            if total == 0. {
                return None;
            }
        }
        // 重心が陸地や地形の裏にあっても、丸印は必ず見えている候補点に置く。
        let distance = |p: &Hit| ((p[0] - sum[0] / total) * aspect).hypot(p[1] - sum[1] / total);
        visible.min_by(|a, b| distance(a).total_cmp(&distance(b)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dam_centroid_includes_both_visible_sections() {
        let line = Geometry::LineString(vec![[138., 36.], [138.1, 36.]])
            .samples()
            .unwrap();
        assert_eq!(line.positions.len(), 65);
        let mut hits = vec![[0.; 4]; 65];
        assert_eq!(line.visible(&hits, 1.), None);
        for i in [1, 2, 40, 41, 42, 43, 44] {
            hits[i] = [i as f32 / 64., 0., 200., 1.];
        }
        assert_eq!(line.visible(&hits, 1.), Some(hits[40]));
    }

    #[test]
    fn lake_centroid_weights_projected_area() {
        let lake = Geometry::Polygon(vec![vec![[0., 0.], [1., 0.], [1., 1.], [0., 1.], [0., 0.]]])
            .samples()
            .unwrap();
        let hits: Vec<_> = (0..GRID * GRID)
            .map(|i| {
                let x = (i % GRID) as f32 / (GRID - 1) as f32;
                [x * x, (i / GRID) as f32 / (GRID - 1) as f32, 10., 1.]
            })
            .collect();
        let hit = lake.visible(&hits, 1.).unwrap();
        assert!((hit[0] - 0.5).abs() < 0.02);
        assert!((hit[1] - 0.5).abs() < 0.02);
    }

    #[test]
    fn lake_excludes_island_and_hidden_shore() {
        let ring = |a, b| vec![[a, a], [a, b], [b, b], [b, a], [a, a]];
        let lake = Geometry::Polygon(vec![ring(0., 1.), ring(0.25, 0.75)])
            .samples()
            .unwrap();
        assert!(lake.cells[GRID * GRID / 2 + GRID / 2].is_none());
        let hits: Vec<_> = lake
            .positions
            .iter()
            .map(|&xy| {
                let [lat, lon] = crate::points::unproject(xy);
                [
                    lon as f32,
                    lat as f32,
                    42.,
                    if lon < 0.05 || lon > 0.8 { 1. } else { 0. },
                ]
            })
            .collect();
        assert!(lake.visible(&hits, 1.).unwrap()[0] > 0.8);
    }
}
