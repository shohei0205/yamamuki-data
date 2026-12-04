//! 地域試験用の事前計算セル。自然近傍の式と全画素監査を保ち、照会間の領域を再利用する。
#[path = "natural_incremental.rs"]
mod incremental;
use crate::natural_surface::Surface;
use anyhow::{Result, ensure};
use std::sync::OnceLock;

pub fn clip(poly: &[[f64; 2]], a: f64, b: f64, c: f64) -> Vec<[f64; 2]> {
    let mut out = Vec::with_capacity(poly.len() + 1);
    if poly.is_empty() {
        return out;
    }
    let mut s = poly[poly.len() - 1];
    let mut ds = a * s[0] + b * s[1] - c;
    for &e in poly {
        let de = a * e[0] + b * e[1] - c;
        if (ds <= 0.) != (de <= 0.) {
            let t = ds / (ds - de);
            out.push([s[0] + t * (e[0] - s[0]), s[1] + t * (e[1] - s[1])]);
        }
        if de <= 0. {
            out.push(e);
        }
        s = e;
        ds = de;
    }
    out
}
fn area(p: &[[f64; 2]]) -> f64 {
    if p.len() < 3 {
        return 0.;
    }
    let a = p[0];
    (1..p.len() - 1)
        .map(|i| (p[i][0] - a[0]) * (p[i + 1][1] - a[1]) - (p[i][1] - a[1]) * (p[i + 1][0] - a[0]))
        .sum::<f64>()
        .abs()
        * 0.5
}
fn clip_into(poly: &[[f64; 2]], a: f64, b: f64, c: f64, out: &mut Vec<[f64; 2]>) {
    out.clear();
    if poly.is_empty() {
        return;
    }
    let mut s = poly[poly.len() - 1];
    let mut ds = a * s[0] + b * s[1] - c;
    for &e in poly {
        let de = a * e[0] + b * e[1] - c;
        if (ds <= 0.) != (de <= 0.) {
            let t = ds / (ds - de);
            out.push([s[0] + t * (e[0] - s[0]), s[1] + t * (e[1] - s[1])]);
        }
        if de <= 0. {
            out.push(e);
        }
        s = e;
        ds = de;
    }
}
// 有限セルは切断結果の面積だけが必要。頂点列を毎画素ごとに確保しない。
fn clipped_area(poly: &[[f64; 2]], a: f64, b: f64, c: f64) -> f64 {
    if poly.is_empty() {
        return 0.;
    }
    let mut first = None;
    let mut last = [0.; 2];
    let mut sum = 0.;
    let mut emit = |p: [f64; 2]| {
        if let Some(o) = first {
            let o: [f64; 2] = o;
            sum += (last[0] - o[0]) * (p[1] - o[1]) - (last[1] - o[1]) * (p[0] - o[0]);
        } else {
            first = Some(p);
        }
        last = p;
    };
    let mut s = poly[poly.len() - 1];
    let mut ds = a * s[0] + b * s[1] - c;
    for &e in poly {
        let de = a * e[0] + b * e[1] - c;
        if (ds <= 0.) != (de <= 0.) {
            let t = ds / (ds - de);
            emit([s[0] + t * (e[0] - s[0]), s[1] + t * (e[1] - s[1])]);
        }
        if de <= 0. {
            emit(e);
        }
        s = e;
        ds = de;
    }
    sum.abs() * 0.5
}
#[derive(Default)]
pub struct Work {
    start: usize,
    stamp: u32,
    seen: Vec<u32>,
    marked: Vec<u32>,
    stack: Vec<usize>,
    ids: Vec<usize>,
    query_cell: Vec<[f64; 2]>,
    poly: Vec<[f64; 2]>,
    temporary: Vec<[f64; 2]>,
    weights: Vec<(usize, f64)>,
}
impl Work {
    pub fn at_face(start: usize) -> Self {
        Self {
            start,
            ..Self::default()
        }
    }
    pub fn set_start(&mut self, start: usize) {
        self.start = start;
    }
}
#[derive(Default)]
pub struct RemovalWork {
    points: Vec<[f64; 3]>,
    cell: Vec<[f64; 2]>,
    temporary: Vec<[f64; 2]>,
    poly: Vec<[f64; 2]>,
}
pub struct Fast {
    pub base: Surface,
    cells: Vec<OnceLock<Vec<[f64; 2]>>>,
    fixed_slope: bool,
    fixed_gradients: OnceLock<Vec<[f64; 2]>>,
}
impl Fast {
    pub fn with_fixed_slope(mut self, enabled: bool) -> Self {
        self.fixed_slope = enabled;
        self
    }
    pub fn is_fixed_slope(&self) -> bool {
        self.fixed_slope
    }
    /// 接続が変わった頂点だけを更新し、無関係な勾配は保持する。
    fn update_fixed_gradients(&mut self, vertices: &[usize]) {
        if self.fixed_gradients.get().is_none() {
            return;
        }
        let updates = vertices
            .iter()
            .map(|&i| (i, crate::natural_local_gradient::local_gradient(self, i)))
            .collect::<Vec<_>>();
        let gradients = self.fixed_gradients.get_mut().unwrap();
        gradients.resize(self.base.points.len(), [0.; 2]);
        for (i, g) in updates {
            gradients[i] = g;
        }
    }
    /// 一点の接続変更は隣接頂点の最小二乗勾配にも影響する。
    /// その頂点が使われる旧外接円をすべて再監査の対象にする。
    pub fn influence_faces(&self, id: usize) -> std::collections::BTreeSet<usize> {
        let mut faces = self.base.incident[id]
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>();
        if self.fixed_slope {
            for &v in &self.base.neighbors[id] {
                faces.extend(self.base.incident[v].iter().copied());
            }
        }
        faces
    }

    pub fn certified(points: Vec<[f64; 3]>) -> Result<Self> {
        let base = Surface::certified(points)?;
        let cells = (0..base.points.len()).map(|_| OnceLock::new()).collect();
        Ok(Self {
            base,
            cells,
            fixed_slope: false,
            fixed_gradients: OnceLock::new(),
        })
    }
    pub fn new(points: Vec<[f64; 3]>) -> Result<Self> {
        let base = Surface::new(points)?;
        let cells = (0..base.points.len()).map(|_| OnceLock::new()).collect();
        Ok(Self {
            base,
            cells,
            fixed_slope: false,
            fixed_gradients: OnceLock::new(),
        })
    }
    // 元の面の検証済み点から一つだけ削除するため、XY重複の再検査は不要。
    pub fn without_point(&self, index: usize) -> Result<Self> {
        ensure!(index < self.base.points.len(), "削除する頂点番号が不正です");
        let points = self
            .base
            .points
            .iter()
            .enumerate()
            .filter_map(|(i, &p)| (i != index).then_some(p))
            .collect();
        let base = Surface::verified_subset(points)?;
        let cells = (0..base.points.len()).map(|_| OnceLock::new()).collect();
        Ok(Self {
            base,
            cells,
            fixed_slope: self.fixed_slope,
            fixed_gradients: OnceLock::new(),
        })
    }
    // 削減試行の大半は棄却される。照会した点のセルだけ従来と同じ式で作る。
    fn cell(&self, i: usize) -> &Vec<[f64; 2]> {
        self.cells[i].get_or_init(|| {
            let base = &self.base;
            if base.topology.hull.contains(&i) {
                return Vec::new();
            }
            let p = base.points[i];
            let mut ring = base.incident[i]
                .iter()
                .map(|&t| [base.circles[t][0] - p[0], base.circles[t][1] - p[1]])
                .collect::<Vec<_>>();
            ring.sort_by(|a, b| a[1].atan2(a[0]).total_cmp(&b[1].atan2(b[0])));
            let valid = ring.len() >= 3
                && base.neighbors[i].iter().all(|&j| {
                    let q = base.points[j];
                    let d = [q[0] - p[0], q[1] - p[1]];
                    let sq = d[0] * d[0] + d[1] * d[1];
                    ring.iter()
                        .all(|v| v[0] * d[0] + v[1] * d[1] - sq * 0.5 <= 1e-9 * sq.max(1.))
                });
            if valid { ring } else { Vec::new() }
        })
    }
    pub fn basis_borrowed<'w>(&self, q: [f64; 2], w: &'w mut Work) -> Result<&'w [(usize, f64)]> {
        self.fill_basis(q, w)?;
        Ok(&w.weights)
    }
    pub fn basis(&self, q: [f64; 2], w: &mut Work) -> Result<Vec<(usize, f64)>> {
        self.fill_basis(q, w)?;
        Ok(w.weights.clone())
    }
    fn fill_basis(&self, q: [f64; 2], w: &mut Work) -> Result<()> {
        w.weights.clear();
        let (face, bary) = self.base.locate(q, w.start)?;
        w.start = face;
        for i in 0..3 {
            let e = 3 * face + (i + 1) % 3;
            if bary[i].abs() < 1e-11 && self.base.topology.halfedges[e] == delaunator::EMPTY {
                w.weights.extend((0..3).filter_map(|j| {
                    (bary[j] > 0.).then_some((self.base.topology.triangles[3 * face + j], bary[j]))
                }));
                return Ok(());
            }
        }
        w.seen.resize(self.base.circles.len(), 0);
        w.marked.resize(self.base.points.len(), 0);
        if w.stamp == u32::MAX {
            w.seen.fill(0);
            w.marked.fill(0);
            w.stamp = 0;
        }
        w.stamp += 1;
        w.stack.clear();
        w.ids.clear();
        w.stack.push(face);
        while let Some(t) = w.stack.pop() {
            if w.seen[t] == w.stamp {
                continue;
            }
            w.seen[t] = w.stamp;
            let c = self.base.circles[t];
            if t != face && (c[0] - q[0]).powi(2) + (c[1] - q[1]).powi(2) > c[2] * (1. + 1e-12) {
                continue;
            }
            for e in 3 * t..3 * t + 3 {
                let v = self.base.topology.triangles[e];
                if w.marked[v] != w.stamp {
                    w.marked[v] = w.stamp;
                    w.ids.push(v);
                }
                let h = self.base.topology.halfedges[e];
                if h != delaunator::EMPTY {
                    w.stack.push(h / 3);
                }
            }
        }
        for &v in &w.ids {
            let p = self.base.points[v];
            if (p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) < 1e-18 {
                w.weights.push((v, 1.));
                return Ok(());
            }
        }
        let fallback = w.ids.iter().any(|&i| self.cell(i).is_empty());
        w.query_cell.clear();
        if fallback {
            let mut bound = 128000.;
            let mut closed = false;
            for _ in 0..40 {
                w.query_cell.clear();
                w.query_cell.extend([
                    [-bound, -bound],
                    [bound, -bound],
                    [bound, bound],
                    [-bound, bound],
                ]);
                for &v in &w.ids {
                    let p = self.base.points[v];
                    let dx = p[0] - q[0];
                    let dy = p[1] - q[1];
                    clip_into(
                        &w.query_cell,
                        dx,
                        dy,
                        (dx * dx + dy * dy) * 0.5,
                        &mut w.temporary,
                    );
                    std::mem::swap(&mut w.query_cell, &mut w.temporary);
                }
                if w.query_cell
                    .iter()
                    .all(|p| p[0].abs() < bound * 0.999999 && p[1].abs() < bound * 0.999999)
                {
                    closed = true;
                    break;
                }
                bound *= 2.;
            }
            ensure!(closed, "照会セルが閉じません");
        }
        let mut total = 0.;
        for &v in &w.ids {
            let p = self.base.points[v];
            let vx = p[0] - q[0];
            let vy = p[1] - q[1];
            let a = if fallback {
                w.poly.clear();
                w.poly.extend_from_slice(&w.query_cell);
                for &u in &self.base.neighbors[v] {
                    let r = self.base.points[u];
                    let ux = r[0] - q[0];
                    let uy = r[1] - q[1];
                    clip_into(
                        &w.poly,
                        ux - vx,
                        uy - vy,
                        (ux * ux + uy * uy - vx * vx - vy * vy) * 0.5,
                        &mut w.temporary,
                    );
                    std::mem::swap(&mut w.poly, &mut w.temporary);
                    if w.poly.is_empty() {
                        break;
                    }
                }
                area(&w.poly)
            } else {
                clipped_area(self.cell(v), vx, vy, -(vx * vx + vy * vy) * 0.5)
            };
            if a > 0. {
                w.weights.push((v, a));
                total += a;
            }
        }
        ensure!(
            total > 1e-15 && total.is_finite(),
            "自然近傍の面積が不正です"
        );
        for v in &mut w.weights {
            v.1 /= total;
        }
        Ok(())
    }
    /// 点を削除せず、削除後の一点のSibson値を近傍Voronoi分割から求める。
    /// 旧星形領域の外の空円に触れる場合は使用せず、通常の仮想削除へ戻す。
    pub fn evaluate_without_vertex(&self, id: usize, q: [f64; 2]) -> Result<Option<f64>> {
        let mut work = RemovalWork::default();
        self.evaluate_without_vertex_work(id, q, &mut work)
    }
    pub fn evaluate_without_vertex_work(
        &self,
        id: usize,
        q: [f64; 2],
        work: &mut RemovalWork,
    ) -> Result<Option<f64>> {
        if self.fixed_slope {
            return Ok(None);
        }
        let ns = &self.base.neighbors[id];
        if ns.len() < 3 || ns.len() > 64 || self.base.topology.hull.contains(&id) {
            return Ok(None);
        }
        for f in self
            .base
            .faces_for_point_from(q, self.base.incident[id][0])?
        {
            if !self.base.topology.triangles[f * 3..f * 3 + 3].contains(&id) {
                return Ok(None);
            }
        }
        let RemovalWork {
            points,
            cell,
            temporary: temp,
            poly,
        } = work;
        points.clear();
        points.extend(ns.iter().map(|&k| {
            let p = self.base.points[k];
            [p[0] - q[0], p[1] - q[1], p[2]]
        }));
        let mut radius = points.iter().map(|p| p[0].hypot(p[1])).fold(1., f64::max) * 4.;
        let mut closed = false;
        for _ in 0..8 {
            cell.clear();
            cell.extend([
                [-radius, -radius],
                [radius, -radius],
                [radius, radius],
                [-radius, radius],
            ]);
            for p in points.iter() {
                clip_into(cell, p[0], p[1], (p[0] * p[0] + p[1] * p[1]) * 0.5, temp);
                std::mem::swap(cell, temp);
            }
            if cell.len() >= 3
                && cell
                    .iter()
                    .all(|v| v[0].abs() < radius * 0.999999 && v[1].abs() < radius * 0.999999)
            {
                closed = true;
                break;
            }
            radius *= 2.;
        }
        if !closed {
            return Ok(None);
        }
        let mut total = 0.;
        let mut height = 0.;
        let base = points[0][2];
        for (i, p) in points.iter().enumerate() {
            poly.clear();
            poly.extend_from_slice(cell);
            for (j, r) in points.iter().enumerate() {
                if i == j {
                    continue;
                }
                clip_into(
                    poly,
                    r[0] - p[0],
                    r[1] - p[1],
                    (r[0] * r[0] + r[1] * r[1] - p[0] * p[0] - p[1] * p[1]) * 0.5,
                    temp,
                );
                std::mem::swap(poly, temp);
                if poly.is_empty() {
                    break;
                }
            }
            let a = area(poly);
            total += a;
            height += a * (p[2] - base);
        }
        if total <= 1e-15 || !total.is_finite() {
            return Ok(None);
        }
        let value = base + height / total;
        Ok(value.is_finite().then_some(value))
    }
    pub fn evaluate(&self, q: [f64; 2], w: &mut Work) -> Result<f64> {
        if self.fixed_slope {
            let gradients = self
                .fixed_gradients
                .get_or_init(|| crate::natural_local_gradient::local_gradients(self));
            return crate::local_slope::Prepared::borrowed(self, gradients).evaluate(q, 1., w);
        }
        self.fill_basis(q, w)?;
        let value = w
            .weights
            .iter()
            .map(|&(i, a)| a * self.base.points[i][2])
            .sum::<f64>();
        ensure!(value.is_finite(), "補間値が非有限です");
        Ok(value)
    }
    /// Sibsonの正の面積座標と一次精度から、区画内の標高差の上界を求める。
    /// サンプルを省いて推測するのではなく、支持点と元画素の区間を比較する。
    pub fn affine_error_bound(
        &self,
        rect: [f64; 4],
        samples: impl Iterator<Item = ([f64; 2], f64)>,
    ) -> Result<f64> {
        self.affine_error_bound_from(rect, samples, 0)
    }
    pub fn affine_error_bound_from(
        &self,
        rect: [f64; 4],
        samples: impl Iterator<Item = ([f64; 2], f64)>,
        start: usize,
    ) -> Result<f64> {
        let [up, down] = self.affine_error_bounds_from(rect, samples, start)?;
        Ok(up.max(down))
    }
    /// 同じ支持区間から上向き・下向きを別々に証明する。非対称な許容誤差に用いる。
    pub fn affine_error_bounds_from(
        &self,
        rect: [f64; 4],
        samples: impl Iterator<Item = ([f64; 2], f64)>,
        start: usize,
    ) -> Result<[f64; 2]> {
        // H0の正の面積重みによる区間保証は、H1の接平面には流用しない。
        if self.fixed_slope {
            return Ok([f64::INFINITY; 2]);
        }
        self.interval_error_bounds_from(rect, samples, start, false, f64::INFINITY)
    }
    /// H1はH0と接平面の正の重み付き平均。両方の区間で独立に囲む。
    pub fn hermite_error_bounds_from(
        &self,
        rect: [f64; 4],
        samples: impl Iterator<Item = ([f64; 2], f64)>,
        start: usize,
    ) -> Result<[f64; 2]> {
        ensure!(self.fixed_slope, "固定係数曲面の区間評価です");
        self.interval_error_bounds_from(rect, samples, start, true, f64::INFINITY)
    }
    /// 許容値以下と証明できないことが確定したら、残りの区間計算を省く。
    pub fn hermite_error_bounds_until(
        &self,
        rect: [f64; 4],
        samples: impl Iterator<Item = ([f64; 2], f64)>,
        start: usize,
        limit: f64,
    ) -> Result<[f64; 2]> {
        ensure!(
            self.fixed_slope && limit >= 0.,
            "固定係数曲面の非負許容値が必要です"
        );
        self.interval_error_bounds_from(rect, samples, start, true, limit)
    }
    fn interval_error_bounds_from(
        &self,
        rect: [f64; 4],
        samples: impl Iterator<Item = ([f64; 2], f64)>,
        start: usize,
        tangents: bool,
        stop_above: f64,
    ) -> Result<[f64; 2]> {
        let center = [(rect[0] + rect[2]) * 0.5, (rect[1] + rect[3]) * 0.5];
        let (face, _) = self.base.locate(center, start)?;
        let ids = &self.base.topology.triangles[face * 3..face * 3 + 3];
        let [a, b, c] = [
            self.base.points[ids[0]],
            self.base.points[ids[1]],
            self.base.points[ids[2]],
        ];
        let ab = [b[0] - a[0], b[1] - a[1]];
        let ac = [c[0] - a[0], c[1] - a[1]];
        let det = ab[0] * ac[1] - ab[1] * ac[0];
        let gx = ((b[2] - a[2]) * ac[1] - (c[2] - a[2]) * ab[1]) / det;
        let gy = (ab[0] * (c[2] - a[2]) - ac[0] * (b[2] - a[2])) / det;
        let plane = |q: [f64; 2]| a[2] + gx * (q[0] - a[0]) + gy * (q[1] - a[1]);
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        let gradients = tangents.then(|| {
            self.fixed_gradients
                .get_or_init(|| crate::natural_local_gradient::local_gradients(self))
        });
        let mut magnitude = a[2].abs();
        for face in self.base.faces_for_rect_walk_from(rect, face)? {
            for &i in &self.base.topology.triangles[3 * face..3 * face + 3] {
                let p = self.base.points[i];
                let v = p[2] - plane([p[0], p[1]]);
                lo = lo.min(v);
                hi = hi.max(v);
                if let Some(gradients) = gradients {
                    let g = gradients[i];
                    for x in [rect[0], rect[2]] {
                        for y in [rect[1], rect[3]] {
                            let residual = v + (g[0] - gx) * (x - p[0]) + (g[1] - gy) * (y - p[1]);
                            lo = lo.min(residual);
                            hi = hi.max(residual);
                            magnitude = magnitude.max(
                                p[2].abs()
                                    + plane([x, y]).abs()
                                    + (g[0] * (x - p[0])).abs()
                                    + (g[1] * (y - p[1])).abs(),
                            );
                        }
                    }
                }
            }
        }
        if tangents && hi - lo > 2. * stop_above {
            return Ok([f64::INFINITY; 2]);
        }
        let mut raw_lo = f64::INFINITY;
        let mut raw_hi = f64::NEG_INFINITY;
        for (q, z) in samples {
            if tangents {
                ensure!(
                    q[0] >= rect[0]
                        && q[0] <= rect[2]
                        && q[1] >= rect[1]
                        && q[1] <= rect[3]
                        && z.is_finite(),
                    "区間内の有限サンプルが必要です"
                );
                magnitude = magnitude.max(z.abs() + plane(q).abs());
            }
            let v = z - plane(q);
            raw_lo = raw_lo.min(v);
            raw_hi = raw_hi.max(v);
            if tangents && (hi - raw_lo).max(raw_hi - lo) > stop_above {
                return Ok([f64::INFINITY; 2]);
            }
        }
        if tangents && raw_lo == f64::INFINITY {
            return Ok([0.; 2]);
        }
        if tangents
            && ![lo, hi, raw_lo, raw_hi, magnitude]
                .iter()
                .all(|v| v.is_finite())
        {
            return Ok([f64::INFINITY; 2]);
        }
        ensure!(
            [lo, hi, raw_lo, raw_hi].iter().all(|v| v.is_finite()),
            "区間誤差を計算できません"
        );
        let margin = 0.02f64
            .max(128. * f64::EPSILON * (1. + lo.abs() + hi.abs() + raw_lo.abs() + raw_hi.abs()))
            .max(if tangents {
                512. * f64::EPSILON * magnitude
            } else {
                0.
            });
        Ok([hi - raw_lo + margin, raw_hi - lo + margin])
    }
    pub fn deletion_box(&self, i: usize, margin: f64) -> [f64; 4] {
        let mut b = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for t in self.influence_faces(i) {
            let c = self.base.circles[t];
            let r = c[2].sqrt() + margin;
            b[0] = b[0].min(c[0] - r);
            b[1] = b[1].min(c[1] - r);
            b[2] = b[2].max(c[0] + r);
            b[3] = b[3].max(c[1] + r);
        }
        b
    }
    pub fn insertion_box(&self, q: [f64; 2]) -> [f64; 4] {
        let mut b = [q[0], q[1], q[0], q[1]];
        for t in self
            .base
            .faces_for_point(q)
            .unwrap_or_else(|_| self.base.faces_for_rect([q[0], q[1], q[0], q[1]]))
        {
            let ids = &self.base.topology.triangles[t * 3..t * 3 + 3];
            if self.fixed_slope {
                for &id in ids {
                    let d = self.deletion_box(id, 0.);
                    b[0] = b[0].min(d[0]);
                    b[1] = b[1].min(d[1]);
                    b[2] = b[2].max(d[2]);
                    b[3] = b[3].max(d[3]);
                }
            }
            let c = self.base.circles[t];
            let r = c[2].sqrt();
            b[0] = b[0].min(c[0] - r);
            b[1] = b[1].min(c[1] - r);
            b[2] = b[2].max(c[0] + r);
            b[3] = b[3].max(c[1] + r);
        }
        b
    }
    pub fn closed_cells(&self) -> Result<Vec<Vec<[f64; 2]>>> {
        let lo = self
            .base
            .points
            .iter()
            .fold([f64::INFINITY; 2], |a, p| [a[0].min(p[0]), a[1].min(p[1])]);
        let hi = self
            .base
            .points
            .iter()
            .fold([f64::NEG_INFINITY; 2], |a, p| {
                [a[0].max(p[0]), a[1].max(p[1])]
            });
        let radius = ((hi[0] - lo[0]).max(hi[1] - lo[1])) * 8.;
        self.cells
            .iter()
            .enumerate()
            .map(|(i, _)| {
                let c = self.cell(i);
                if !c.is_empty() {
                    return Ok(c.clone());
                }
                let p = self.base.points[i];
                let mut poly = vec![
                    [-radius, -radius],
                    [radius, -radius],
                    [radius, radius],
                    [-radius, radius],
                ];
                for &j in &self.base.neighbors[i] {
                    let r = self.base.points[j];
                    let dx = r[0] - p[0];
                    let dy = r[1] - p[1];
                    poly = clip(&poly, dx, dy, (dx * dx + dy * dy) * 0.5);
                }
                ensure!(!poly.is_empty(), "GPUの外周セルが空です");
                Ok(poly)
            })
            .collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rectangle_cavity_walk_matches_circle_index() {
        let mut points = vec![
            [-100., -100., 0.],
            [100., -100., 0.],
            [100., 100., 0.],
            [-100., 100., 0.],
        ];
        for k in 0..400 {
            points.push([
                ((k * 71) % 409) as f64 / 8. - 25.,
                ((k * 173) % 419) as f64 / 8. - 25.,
                0.,
            ]);
        }
        let m = Fast::certified(points).unwrap();
        for k in 0..300 {
            let x = ((k * 127) % 337) as f64 / 8. - 22.;
            let y = ((k * 41) % 331) as f64 / 8. - 22.;
            let size = (k % 17) as f64 * 0.5;
            let rect = [x, y, x + size, y + size];
            let mut a = m.base.faces_for_rect(rect);
            let mut b = m.base.faces_for_rect_walk(rect).unwrap();
            a.sort_unstable();
            b.sort_unstable();
            assert_eq!(a, b);
        }
    }
    #[test]
    fn matches_baseline_and_affine() {
        let p = vec![
            [-100., -100., -499.],
            [100., -100., -99.],
            [-100., 100., 101.],
            [100., 100., 501.],
            [0., 0., 8.],
            [5., 8., 2.],
            [-9., 7., 20.],
        ];
        let f = Fast::new(p).unwrap();
        let mut a = 0;
        let mut w = Work::default();
        for y in -12..12 {
            for x in -12..12 {
                let q = [x as f64 + 0.25, y as f64 + 0.4];
                assert!(
                    (f.evaluate(q, &mut w).unwrap() - f.base.evaluate(q, &mut a).unwrap()).abs()
                        < 1e-7
                );
            }
        }
    }
    #[test]
    fn affine_interval_contains_direct_error() {
        let p = vec![
            [-100., -100., 0.],
            [100., -100., 20.],
            [-100., 100., -10.],
            [100., 100., 60.],
            [0., 0., 70.],
            [14., -16., 9.],
            [-20., 9., 45.],
        ];
        let m = Fast::new(p).unwrap();
        let mut w = Work::default();
        for x in -4..4 {
            for y in -4..4 {
                let rect = [
                    x as f64 * 12.,
                    y as f64 * 12.,
                    x as f64 * 12. + 9.,
                    y as f64 * 12. + 9.,
                ];
                let q = (0..10)
                    .flat_map(|dy| {
                        (0..10).map(move |dx| {
                            (
                                [rect[0] + dx as f64, rect[1] + dy as f64],
                                (dx * dy) as f64 * 0.1,
                            )
                        })
                    })
                    .collect::<Vec<_>>();
                let bound = m.affine_error_bound(rect, q.iter().copied()).unwrap();
                let actual = q
                    .iter()
                    .map(|&(q, z)| (m.evaluate(q, &mut w).unwrap() - z).abs())
                    .fold(0., f64::max);
                assert!(actual <= bound + 1e-8, "{actual} > {bound}");
                let [up, down] = m
                    .affine_error_bounds_from(rect, q.iter().copied(), 0)
                    .unwrap();
                for &(q, z) in &q {
                    let delta = m.evaluate(q, &mut w).unwrap() - z;
                    assert!(delta <= up + 1e-8 && -delta <= down + 1e-8);
                }
            }
        }
    }
    #[test]
    fn hermite_interval_contains_every_sample_after_local_edits() -> Result<()> {
        for offset in [[0., 0.], [35000000., 14000000.]] {
            for rough in [false, true] {
                let mut m = Fast::certified(
                    (-4..=4)
                        .flat_map(|y| {
                            (-4..=4).map(move |x| {
                                [
                                    offset[0] + x as f64 * 25.,
                                    offset[1] + y as f64 * 25.,
                                    if rough {
                                        ((x * 13 + y * 17 + 1000) % 31) as f64 * 12.
                                    } else {
                                        100. + x as f64 * 2. + y as f64
                                    },
                                ]
                            })
                        })
                        .collect(),
                )?
                .with_fixed_slope(true);
                for phase in 0..4 {
                    if phase == 1 {
                        m.insert_local([
                            offset[0] + 7.3,
                            offset[1] + 8.7,
                            if rough {
                                500.
                            } else {
                                100. + 7.3 * 0.08 + 8.7 * 0.04
                            },
                        ])?;
                    }
                    let undo = if phase == 2 {
                        Some(m.remove_local(40)?)
                    } else {
                        None
                    };
                    let mut work = Work::default();
                    for y in -3..3 {
                        for x in -3..3 {
                            let rect = [
                                offset[0] + x as f64 * 14.,
                                offset[1] + y as f64 * 14.,
                                offset[0] + x as f64 * 14. + 10.,
                                offset[1] + y as f64 * 14. + 10.,
                            ];
                            let samples = (0..=10)
                                .flat_map(|dy| {
                                    (0..=10).map(move |dx| {
                                        (
                                            [rect[0] + dx as f64, rect[1] + dy as f64],
                                            100. + 0.08 * (rect[0] + dx as f64 - offset[0])
                                                + 0.04 * (rect[1] + dy as f64 - offset[1]),
                                        )
                                    })
                                })
                                .collect::<Vec<_>>();
                            let [up, down] =
                                m.hermite_error_bounds_from(rect, samples.iter().copied(), 0)?;
                            for limit in [0.01, 1., 15.625, 37.5, 125.] {
                                let bounded = m.hermite_error_bounds_until(
                                    rect,
                                    samples.iter().copied(),
                                    0,
                                    limit,
                                )?;
                                assert_eq!(
                                    bounded[0].max(bounded[1]) <= limit,
                                    up.max(down) <= limit
                                );
                            }
                            for &(q, z) in &samples {
                                let d = m.evaluate(q, &mut work)? - z;
                                assert!(
                                    d <= up && -d <= down,
                                    "offset={offset:?} rough={rough} phase={phase} d={d} bounds={up}/{down}"
                                );
                            }
                            if !rough {
                                assert!(up.max(down) < 1., "平面の誤差上限が大きすぎます");
                            }
                        }
                    }
                    if let Some(undo) = undo {
                        m.undo_remove_local(undo);
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn direct_voronoi_removal_matches_global_rebuild() {
        let mut points = vec![
            [0., 0., 0.],
            [40075016., 0., 0.],
            [40075016., 40075016., 0.],
            [0., 40075016., 0.],
        ];
        for y in 0..17 {
            for x in 0..17 {
                points.push([
                    35000000. + x as f64 * 10. + ((x * 3 + y * 7) % 13) as f64 / 16.,
                    14000000. + y as f64 * 10. + ((x * 7 + y * 3) % 11) as f64 / 16.,
                    ((x * 13 + y * 17) % 101) as f64,
                ]);
            }
        }
        let m = Fast::certified(points.clone()).unwrap();
        let mut count = 0;
        for id in (75..220).step_by(7) {
            let expected = Fast::certified(
                points
                    .iter()
                    .enumerate()
                    .filter_map(|(k, &p)| (k != id).then_some(p))
                    .collect(),
            )
            .unwrap();
            let mut w = Work::default();
            for dx in [-0.031, 0., 0.031] {
                for dy in [-0.031, 0., 0.031] {
                    let q = [points[id][0] + dx, points[id][1] + dy];
                    if let Some(h) = m.evaluate_without_vertex(id, q).unwrap() {
                        let want = expected.evaluate(q, &mut w).unwrap();
                        assert!((h - want).abs() < 1e-7, "id={id} q={q:?} {h} != {want}");
                        count += 1;
                    }
                }
            }
        }
        assert!(count > 100, "checked {count}");
    }
    #[test]
    fn directional_bound_preserves_asymmetric_error() {
        let m = Fast::certified(vec![
            [-100., -100., 0.],
            [100., -100., 0.],
            [-100., 100., 0.],
            [100., 100., 0.],
        ])
        .unwrap();
        let samples = vec![([-1., -1.], 10.), ([1., 1.], 10.)];
        let [up, down] = m
            .affine_error_bounds_from([-1., -1., 1., 1.], samples.into_iter(), 0)
            .unwrap();
        assert!(up < 0. && down >= 10. && down < 10.1);
        assert!((up * 4.).max(down) < 25.);
        assert!(up.max(down) * 4. > 25.);
    }
    #[test]
    fn streaming_clipped_area_matches_polygon() {
        let p = vec![[-3., -3.], [2., -3.], [4., 1.], [0., 5.], [-4., 2.]];
        for a in -4..4 {
            for b in -4..4 {
                for c in -5..5 {
                    let (a, b, c) = (a as f64, b as f64, c as f64);
                    let expected = area(&clip(&p, a, b, c));
                    let actual = clipped_area(&p, a, b, c);
                    assert!((actual - expected).abs() < 1e-12);
                }
            }
        }
    }
    #[test]
    fn insertion_cavity_matches_full_circle_index() {
        let mut points = vec![
            [-1000., -1000., 0.],
            [1000., -1000., 0.],
            [-1000., 1000., 0.],
            [1000., 1000., 0.],
        ];
        for y in 0..20 {
            for x in 0..20 {
                points.push([x as f64 * 8. - 80., y as f64 * 8. - 80., (x + y) as f64]);
            }
        }
        let f = Fast::new(points.clone()).unwrap();
        let mut queries = Vec::new();
        for y in -25..25 {
            for x in -25..25 {
                queries.push([x as f64 * 3.17 + 0.123, y as f64 * 2.71 + 0.789]);
            }
        }
        for p in points.iter().skip(4) {
            for d in [0., -1e-8, 1e-8] {
                queries.push([p[0] + d, p[1] + d]);
            }
        }
        for q in queries {
            let mut actual = f.base.faces_for_point(q).unwrap();
            actual.sort_unstable();
            let mut expected = f.base.faces_for_rect([q[0], q[1], q[0], q[1]]);
            expected.sort_unstable();
            assert_eq!(actual, expected, "query={q:?}");
            let mut bounds = [q[0], q[1], q[0], q[1]];
            for t in expected {
                let c = f.base.circles[t];
                let r = c[2].sqrt();
                bounds = [
                    bounds[0].min(c[0] - r),
                    bounds[1].min(c[1] - r),
                    bounds[2].max(c[0] + r),
                    bounds[3].max(c[1] + r),
                ];
            }
            assert_eq!(f.insertion_box(q), bounds);
        }
    }
    #[test]
    fn verified_deletion_matches_full_rebuild() {
        let points = vec![
            [-100., -100., 0.],
            [100., -100., 0.],
            [-100., 100., 0.],
            [100., 100., 0.],
            [0., 0., 10.],
            [20., 10., 3.],
            [-20., -10., -2.],
        ];
        let f = Fast::new(points.clone()).unwrap();
        for index in 4..points.len() {
            let trial = f.without_point(index).unwrap();
            let expected = Fast::new(
                points
                    .iter()
                    .enumerate()
                    .filter_map(|(i, &p)| (i != index).then_some(p))
                    .collect(),
            )
            .unwrap();
            assert_eq!(
                trial.base.topology.triangles,
                expected.base.topology.triangles
            );
            assert_eq!(trial.base.neighbors, expected.base.neighbors);
            assert_eq!(
                trial.closed_cells().unwrap(),
                expected.closed_cells().unwrap()
            );
        }
    }
    #[test]
    fn lazy_cells_and_index_preserve_eager_results_exactly() {
        let mut points = vec![
            [-100., -100., 0.],
            [100., -100., 0.],
            [-100., 100., 0.],
            [100., 100., 0.],
        ];
        for y in 0..9 {
            for x in 0..9 {
                points.push([
                    -80. + x as f64 * 20.,
                    -80. + y as f64 * 20.,
                    (x * x + y * 3) as f64,
                ]);
            }
        }
        let lazy = Fast::new(points.clone()).unwrap();
        let eager = Fast::new(points).unwrap();
        assert!(lazy.cells.iter().all(|c| c.get().is_none()));
        assert!(lazy.base.circle_index.get().is_none());
        for i in 0..eager.cells.len() {
            eager.cell(i);
        }
        let rect = [-11., -15., 12., 19.];
        let mut a = lazy.base.faces_for_rect(rect);
        let mut b = eager.base.faces_for_rect(rect);
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b);
        assert!(lazy.base.circle_index.get().is_some());
        let mut lw = Work::default();
        let mut ew = Work::default();
        for y in -7..7 {
            for x in -7..7 {
                let q = [x as f64 * 10. + 0.123, y as f64 * 10. + 0.789];
                assert_eq!(
                    lazy.evaluate(q, &mut lw).unwrap().to_bits(),
                    eager.evaluate(q, &mut ew).unwrap().to_bits()
                );
            }
        }
        assert_eq!(lazy.closed_cells().unwrap(), eager.closed_cells().unwrap());
    }
    #[test]
    fn guards_are_closed_for_gpu() {
        let f = Fast::new(vec![
            [-100., -100., 0.],
            [100., -100., 0.],
            [-100., 100., 0.],
            [100., 100., 0.],
            [0., 0., 10.],
        ])
        .unwrap();
        assert!(f.closed_cells().unwrap().iter().all(|c| c.len() >= 3));
    }
}
