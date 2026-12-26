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
    // 代表点が画面外でも、湖岸や堤頂の一部が見える場合は残す。
    bounds: [f64; 4],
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
        let mut mesh = Self {
            bounds: [f64::MAX, f64::MAX, f64::MIN, f64::MIN],
            ..Self::default()
        };
        let mut events = Vec::new();
        for (i, &(a, b)) in edges.iter().enumerate() {
            if a == b {
                continue;
            }
            for axis in 0..2 {
                mesh.bounds[axis] = mesh.bounds[axis].min(a[axis]).min(b[axis]);
                mesh.bounds[axis + 2] = mesh.bounds[axis + 2].max(a[axis]).max(b[axis]);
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

    pub(crate) fn in_view(&self, camera: &crate::selection::Camera) -> bool {
        !self.lines.is_empty() && camera.may_be_visible(self.bounds.map(|v| v * WORLD))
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

// 湖ごとに、同じ緯度帯を通る辺だけを調べる。座標は地形と同じ地図中心からの差。
pub(crate) fn lake_edges(layers: &[ShapeLayer], center: XY) -> Vec<[f32; 4]> {
    let mut data = vec![[0.; 4]];
    let xy = |p: XY| {
        [
            (p[0] * WORLD - center[0]) as f32,
            (p[1] * WORLD - center[1]) as f32,
        ]
    };
    let mut lakes = Vec::new();
    for layer in layers {
        if layer.shape.fill.is_empty() {
            continue;
        }
        let mut bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for &(a, _) in &layer.shape.lines {
            let [x, y] = xy(a);
            bounds[0] = bounds[0].min(x);
            bounds[1] = bounds[1].min(y);
            bounds[2] = bounds[2].max(x);
            bounds[3] = bounds[3].max(y);
        }
        if bounds[3] > bounds[1] && bounds[2] > bounds[0] {
            lakes.push((bounds, layer));
        }
    }
    if !lakes.is_empty() {
        write_lakes(&mut lakes, &xy, &mut data);
    }
    data[0][0] = data.len() as f32;
    data
}

// 湖を範囲の長辺方向で二分する。親の直後に子を並べ、範囲外なら子孫をまとめて飛ばす。
fn write_lakes(
    lakes: &mut [([f32; 4], &ShapeLayer)],
    xy: &impl Fn(XY) -> [f32; 2],
    data: &mut Vec<[f32; 4]>,
) {
    let (mut bounds, layer) = lakes[0];
    if lakes.len() > 1 {
        for &(b, _) in &lakes[1..] {
            for i in 0..2 {
                bounds[i] = bounds[i].min(b[i]);
                bounds[i + 2] = bounds[i + 2].max(b[i + 2]);
            }
        }
        let axis = usize::from(bounds[3] - bounds[1] > bounds[2] - bounds[0]);
        let mid = lakes.len() / 2;
        let key = |b: [f32; 4]| b[axis] + b[axis + 2];
        lakes.select_nth_unstable_by(mid, |a, b| key(a.0).total_cmp(&key(b.0)));
        let start = data.len();
        data.push(bounds);
        data.push([0.; 4]);
        let (left, right) = lakes.split_at_mut(mid);
        write_lakes(left, xy, data);
        write_lakes(right, xy, data);
        data[start + 1][2] = data.len() as f32;
        return;
    }
    let n = (layer.shape.lines.len() / 8).clamp(1, 64);
    let bin =
        |y: f32| (((y - bounds[1]) / (bounds[3] - bounds[1]) * n as f32) as usize).min(n - 1);
    let mut bands = vec![Vec::new(); n];
    for &(a, b) in &layer.shape.lines {
        let [x, y] = xy(a);
        let [u, v] = xy(b);
        if y != v {
            for band in &mut bands[bin(y.min(v))..=bin(y.max(v))] {
                band.push([x, y, u, v]);
            }
        }
    }
    let start = data.len();
    data.push(bounds);
    data.push([layer.elevation as f32, n as f32, 0., 0.]);
    data.resize(start + 2 + n, [0.; 4]);
    for (i, edges) in bands.into_iter().enumerate() {
        data[start + 2 + i] = [data.len() as f32, edges.len() as f32, 0., 0.];
        data.extend(edges);
    }
    data[start + 1][2] = data.len() as f32;
}

impl crate::TrackLayer {
    pub(crate) fn instances(&self, center: XY, scale: f32, out: &mut Vec<[f32; 12]>) {
        let [r, g, b_color, _] = self.color.to_normalized_gamma_f32();
        let mut append = |a: crate::TrackPoint, b: crate::TrackPoint, cursor: bool| {
            let xy = |p: XY| [(p[0] * WORLD - center[0]) as f32, (p[1] * WORLD - center[1]) as f32];
            let [ax, ay] = xy(a.world);
            let [bx, by] = xy(b.world);
            out.push([
                ax, ay, bx, by,
                a.height.unwrap_or_default() as f32, b.height.unwrap_or_default() as f32,
                f32::from(a.height.is_some()), f32::from(b.height.is_some()),
                r, g, b_color, if cursor { -scale } else { scale },
            ]);
        };
        if let [p] = self.points.as_ref() {
            append(*p, *p, true);
        }
        for edge in self.points.windows(2) {
            append(edge[0], edge[1], false);
        }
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
            // 堤頂線だけだと、地形に堤体が含まれない場所で宙に浮く。
            // 下端を標高 0 m に置き、地表より下は深度テストで隠す。
            if kind == 2. && z > 0. {
                out.push([ax, ay, bx, by, 0., 0., 0., 0., z, 3., focus, 0.]);
            }
            out.push([ax, ay, bx, by, 0., 0., 0., 0., z, kind, focus, 0.]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shape_visibility_uses_the_whole_outline() {
        let mut camera = crate::selection::Camera::default();
        camera.set_map_view([0.88, 0.4], 13., -0.18, 0.216, [2034., 1276.]);
        let a = [0.878, 0.4];
        let b = [0.882, 0.4];
        let c = [0.88, 0.402];
        let lake = PointShape::new(&[(a, b), (b, c), (c, a)], true).unwrap();
        let dam = PointShape::new(&[(a, b)], false).unwrap();
        let far = PointShape::new(&[([0.90, 0.4], [0.901, 0.4])], false).unwrap();
        for globe in [false, true] {
            camera.globe = globe;
            assert!(lake.in_view(&camera));
            assert!(dam.in_view(&camera));
            assert!(!far.in_view(&camera));
        }
    }

    #[test]
    fn lake_index_skips_distant_groups() {
        let layers: Vec<_> = (0..128).rev().map(|i| {
            let x = i as f64 * STEP;
            let [a, b, c] = [[x, 0.], [x + STEP / 2., 0.], [x, STEP]];
            ShapeLayer {
                shape: Arc::new(PointShape::new(&[(a, b), (b, c), (c, a)], true).unwrap()),
                elevation: i as f64,
                selected: false,
            }
        }).collect();
        let data = lake_edges(&layers, [0., 0.]);
        for k in 0..128 {
            let x = k as f32 * 1000. + 125.;
            let mut i = 1;
            let mut visited = 0;
            let mut hits = Vec::new();
            while i < data.len() {
                visited += 1;
                let bounds = data[i];
                let info = data[i + 1];
                let next = info[2] as usize;
                assert!(next > i && next <= data.len());
                if x >= bounds[0] && x < bounds[2] {
                    if info[1] == 0. {
                        i += 2;
                        continue;
                    }
                    hits.push(info[0] as usize);
                }
                i = next;
            }
            assert_eq!(hits, [k]);
            assert!(visited <= 15);
        }
    }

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
