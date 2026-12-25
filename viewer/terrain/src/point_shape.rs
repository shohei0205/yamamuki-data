//! 水域の輪郭を水平な帯に分ける。座標は地形と同じ正規化メルカトル座標。
use crate::shared_data::WORLD;
use anyhow::{Result, ensure};
use std::collections::BTreeMap;
use std::sync::Arc;

type XY = [f64; 2];
type Edge = (XY, XY);
// 球面から弦までのずれを抑える。対角線が約 1.4 km のとき約 4 cm。
const STEP: f64 = 1000. / WORLD;
const LIMIT: usize = 500_000;

#[derive(Default)]
pub struct PointShape {
    fill: Vec<[XY; 4]>,
    lines: Vec<Edge>,
}

#[derive(Clone)]
pub struct ShapeLayer {
    pub shape: Arc<PointShape>,
    pub elevation: f64,
    pub selected: bool,
}

fn mix(a: XY, b: XY, t: f64) -> XY {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

fn at((a, b): Edge, y: f64) -> XY {
    let t = (y - a[1]) / (b[1] - a[1]);
    [a[0] + (b[0] - a[0]) * t, y]
}

impl PointShape {
    pub fn new(edges: &[Edge], lake: bool) -> Result<Self> {
        let mut mesh = Self::default();
        let mut events = Vec::new();
        for (i, &(a, b)) in edges.iter().enumerate() {
            if a == b {
                continue;
            }
            let n = ((a[0] - b[0]).hypot(a[1] - b[1]) / STEP).ceil() as usize;
            ensure!(mesh.lines.len() + n <= LIMIT, "地点の輪郭が長すぎます");
            for k in 0..n {
                mesh.lines.push((
                    mix(a, b, k as f64 / n as f64),
                    mix(a, b, (k + 1) as f64 / n as f64),
                ));
            }
            if lake && a[1] != b[1] {
                events.push((a[1].min(b[1]), i, true));
                events.push((a[1].max(b[1]), i, false));
            }
        }
        events.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut active = Vec::<usize>::new();
        let mut strips = BTreeMap::<(usize, usize), f64>::new();
        let mut i = 0;
        while i < events.len() {
            let y = events[i].0;
            while i < events.len() && events[i].0 == y {
                let (_, index, start) = events[i];
                if start {
                    active.push(index);
                } else {
                    active.retain(|&v| v != index);
                }
                i += 1;
            }
            // 交点を左右で組にし、島の内側は塗らない。左右の辺が変わらない帯は連結する。
            if let Some(next) = events.get(i) {
                let mid = (y + next.0) * 0.5;
                active.sort_unstable_by(|&a, &b| {
                    at(edges[a], mid)[0].total_cmp(&at(edges[b], mid)[0])
                });
            }
            let mut current = BTreeMap::new();
            for pair in active.chunks_exact(2) {
                let key = (pair[0], pair[1]);
                current.insert(key, strips.remove(&key).unwrap_or(y));
            }
            for ((left, right), top) in strips {
                mesh.strip(edges[left], edges[right], top, y)?;
            }
            strips = current;
        }
        Ok(mesh)
    }

    fn strip(&mut self, left: Edge, right: Edge, top: f64, bottom: f64) -> Result<()> {
        let span = |edge| (at(edge, top)[0] - at(edge, bottom)[0]).hypot(bottom - top);
        let rows = (span(left).max(span(right)) / STEP).ceil().max(1.) as usize;
        for row in 0..rows {
            let y = |r: usize| top + (bottom - top) * r as f64 / rows as f64;
            let a = at(left, y(row));
            let b = at(right, y(row));
            let c = at(left, y(row + 1));
            let d = at(right, y(row + 1));
            let cols = ((b[0] - a[0]).max(d[0] - c[0]) / STEP).ceil().max(1.) as usize;
            ensure!(
                self.fill.len() + cols <= LIMIT,
                "地点の表示範囲が大きすぎます"
            );
            for col in 0..cols {
                let u = col as f64 / cols as f64;
                let v = (col + 1) as f64 / cols as f64;
                self.fill
                    .push([mix(a, b, u), mix(a, b, v), mix(c, d, u), mix(c, d, v)]);
            }
        }
        Ok(())
    }
}

impl ShapeLayer {
    pub(crate) fn instances(&self, center: XY, out: &mut Vec<[f32; 12]>) {
        // 地図中心を引いてから単精度に変換し、拡大時の桁落ちを防ぐ。
        let xy = |p: XY| {
            [
                (p[0] * WORLD - center[0]) as f32,
                (p[1] * WORLD - center[1]) as f32,
            ]
        };
        let z = self.elevation as f32;
        let focus = f32::from(self.selected);
        for &[a, b, c, d] in &self.shape.fill {
            let [ax, ay] = xy(a);
            let [bx, by] = xy(b);
            let [cx, cy] = xy(c);
            let [dx, dy] = xy(d);
            out.push([ax, ay, bx, by, cx, cy, dx, dy, z, 0., focus, 0.]);
        }
        let kind = if self.shape.fill.is_empty() { 2. } else { 1. };
        for &(a, b) in &self.shape.lines {
            let [ax, ay] = xy(a);
            let [bx, by] = xy(b);
            out.push([ax, ay, bx, by, 0., 0., 0., 0., z, kind, focus, 0.]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lake_keeps_hole_and_follows_curvature() {
        let mut edges = Vec::new();
        for (a, b) in [(0., 6.), (2., 4.)] {
            let ring = [[a, a], [a, b], [b, b], [b, a], [a, a]].map(|p| p.map(|v| v * STEP));
            edges.extend(ring.windows(2).map(|p| (p[0], p[1])));
        }
        let lake = PointShape::new(&edges, true).unwrap();
        let mut area = 0.;
        for &[a, b, c, d] in &lake.fill {
            area += (b[0] - a[0] + d[0] - c[0]) * (c[1] - a[1]) * 0.5;
            assert!(b[0] - a[0] <= STEP * 1.001 && c[1] - a[1] <= STEP * 1.001);
            assert!(
                a[0] >= 4. * STEP || b[0] <= 2. * STEP || a[1] >= 4. * STEP || c[1] <= 2. * STEP
            );
        }
        assert!((area / STEP.powi(2) - 32.).abs() < 1e-6);
        let dam = PointShape::new(&edges[..1], false).unwrap();
        assert!(dam.fill.is_empty() && dam.lines.len() >= 6);
    }
}
