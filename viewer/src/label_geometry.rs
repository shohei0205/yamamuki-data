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
    pub fn visible(&self, hits: &[Hit], aspect: f32) -> Option<Hit> {
        if self.cells.is_empty() {
            // 画面上で最も長い連続区間の中点に近い候補を使う。
            let dist = |a: Hit, b: Hit| ((a[0] - b[0]) * aspect).hypot(a[1] - b[1]);
            let mut longest = -1.;
            let mut best = None;
            for run in hits.split(|p| p[3] < 0.5).filter(|run| !run.is_empty()) {
                let length = run.windows(2).map(|s| dist(s[0], s[1])).sum::<f32>();
                if length > longest {
                    longest = length;
                    let mut d = 0.;
                    best = Some(run[0]);
                    for s in run.windows(2) {
                        let next = d + dist(s[0], s[1]);
                        if next + d > length {
                            break;
                        }
                        best = Some(s[1]);
                        d = next;
                    }
                }
            }
            return best;
        }
        let mut cells = self.cells.clone();
        let mut largest = Vec::new();
        for start in 0..cells.len() {
            if cells[start].is_none() {
                continue;
            }
            let mut pending = vec![start];
            let mut group = Vec::new();
            while let Some(i) = pending.pop() {
                let Some(k) = cells[i].take() else { continue };
                if hits[k][3] < 0.5 {
                    continue;
                }
                group.push(hits[k]);
                if i % GRID > 0 {
                    pending.push(i - 1);
                }
                if i % GRID + 1 < GRID {
                    pending.push(i + 1);
                }
                if i >= GRID {
                    pending.push(i - GRID);
                }
                if i + GRID < cells.len() {
                    pending.push(i + GRID);
                }
            }
            if group.len() > largest.len() {
                largest = group;
            }
        }
        // 重心自体は陸地の場合があるため、必ず実際に見えた水面から選ぶ。
        let mean = |i: usize| largest.iter().map(|p| p[i]).sum::<f32>() / largest.len() as f32;
        if largest.is_empty() {
            return None;
        }
        let (x, y) = (mean(0), mean(1));
        let d = |p: &Hit| ((p[0] - x) * aspect).hypot(p[1] - y);
        largest.into_iter().min_by(|a, b| d(a).total_cmp(&d(b)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dam_uses_longest_visible_section() {
        let line = Geometry::LineString(vec![[138., 36.], [138.1, 36.]])
            .samples()
            .unwrap();
        assert_eq!(line.positions.len(), 65);
        let mut hits = vec![[0.; 4]; 65];
        assert_eq!(line.visible(&hits, 1.), None);
        for i in [1, 2, 40, 41, 42, 43, 44] {
            hits[i] = [i as f32 / 64., 0., 200., 1.];
        }
        assert_eq!(line.visible(&hits, 1.), Some(hits[42]));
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
