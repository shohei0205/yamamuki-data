//! 撮影地点とカメラの向きを同時に調整する。距離は m、角度はラジアン。
use super::{Camera, TAU, fit, photos};
use std::collections::HashMap;
use yamamuki_terrain_view::TerrainSkyline;

#[derive(Clone, Copy)]
pub(super) struct Range {
    pub enabled: bool,
    pub horizontal: i32,
    pub vertical: i32,
}
impl Default for Range {
    fn default() -> Self {
        Self {
            enabled: true,
            horizontal: 50,
            vertical: 100,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Pose {
    pub camera: Camera,
    pub offset: [f64; 2],
    pub height: f64,
    // 稜線のずれを画像の高さに対する割合で表す。正解確率ではない。
    pub error: f64,
    pub peak_loss: f64,
    pub detail: f64,
}

pub(super) struct Terrain<'a> {
    pub data: &'a TerrainSkyline,
    pub origin: [f64; 2],
    pub line: &'a [f64],
    pub distances: &'a [f64],
    pub range: Range,
    pub ground: HashMap<[i32; 2], Option<f64>>,
}

// 同じ稜線が視点の移動でどう動くか、最初の視点の接平面上で近似する。
struct Ridge {
    points: Vec<Option<[f64; 3]>>,
    bins: usize,
}
impl Ridge {
    fn new(line: &[f64], distances: &[f64], camera: Camera, photo: &[[f64; 2]]) -> Option<Self> {
        let mut depths: Vec<_> = photo
            .iter()
            .filter_map(|&p| {
                let (a, _) = camera.ray(p);
                let d = super::sample(distances, a);
                d.is_finite().then_some(d)
            })
            .collect();
        if depths.len() < 10 {
            return None;
        }
        depths.sort_by(f64::total_cmp);
        let near = depths[depths.len() / 10];
        let far = depths[depths.len() * 9 / 10];
        if far < near * 1.05 {
            return None;
        }
        let bins = line.len();
        let points = (0..=bins)
            .map(|i| {
                let j = i % bins;
                let d = distances[j];
                if !d.is_finite() || !line[j].is_finite() {
                    return None;
                }
                let (east, north) = (j as f64 * TAU / bins as f64).sin_cos();
                Some([east * d, north * d, line[j].tan() * d])
            })
            .collect();
        Some(Self { points, bins })
    }

    fn shifted(&self, [east, north, up]: [f64; 3], out: &mut [f64]) {
        out.fill(f64::NAN);
        let mut last: Option<(f64, f64)> = None;
        let n = self.bins as f64;
        for point in &self.points {
            let Some([x, y, z]) = *point else {
                last = None;
                continue;
            };
            let (x, y) = (x - east, y - north);
            let u = x.atan2(y) * n / TAU;
            let v = (z - up).atan2(x.hypot(y));
            let bin = (u.round() as i32).rem_euclid(self.bins as i32) as usize;
            out[bin] = out[bin].max(v);
            if let Some((a, b)) = last {
                let dx = (u - a + n / 2.).rem_euclid(n) - n / 2.;
                // 手前と奥の稜線が離れた所には存在しない尾根を足さない。
                if dx > 1. && dx < 6. {
                    for k in 1..dx.ceil() as i32 {
                        let j = (a.round() as i32 + k).rem_euclid(self.bins as i32) as usize;
                        out[j] = out[j].max(b + (v - b) * f64::from(k) / dx);
                    }
                }
            }
            last = Some((u, v));
        }
    }
}

pub(super) fn refine_camera(
    photo: &[[f64; 2]],
    line: &[f64],
    camera: Camera,
    steps: &[f64],
) -> (f64, Camera) {
    let mut best = fit(photo, line, camera, 2);
    for &step in steps {
        let base = best.1;
        for dh in [-0.5, 0., 0.5] {
            for df in [-1., 0., 1.] {
                let candidate = Camera {
                    heading: base.heading + dh * step * base.fov,
                    fov: (base.fov * (1. + df * step)).clamp(
                        crate::OBSERVER_MIN_FOV_DEGREES.to_radians(),
                        super::max_fov(base.panorama_aspect),
                    ),
                    ..base
                };
                let next = fit(photo, line, candidate, 2);
                if next.0 < best.0 {
                    best = next;
                }
            }
        }
    }
    best
}

// 視点を変える効果が小さいときは、補正量の小さい候補を優先する。
fn cost(error: f64, [x, y, z]: [f64; 3]) -> f64 {
    error + 0.0004 * ((x / 50.).powi(2) + (y / 50.).powi(2) + (z / 100.).powi(2))
}

fn explore(
    photo: &[[f64; 2]],
    ridge: &Ridge,
    start: Pose,
    range: Range,
    mut ground: impl FnMut([i32; 2]) -> Option<f64>,
    cancelled: &impl Fn() -> bool,
) -> Pose {
    let sample: Vec<_> = photo
        .iter()
        .step_by((photo.len() / 80).max(1))
        .copied()
        .collect();
    let mut line = vec![f64::NAN; ridge.bins];
    let mut best = start;
    let mut center = [0; 3];
    let mut best_cost = f64::INFINITY;
    let mut steps = [(range.horizontal / 2).max(1), (range.vertical / 2).max(1)];
    let mut radius = 2;
    loop {
        let base = best.camera;
        let mut next = center;
        for i in -radius..=radius {
            for j in -radius..=radius {
                if cancelled() {
                    return start;
                }
                let x = center[0] + i * steps[0];
                let y = center[1] + j * steps[0];
                if x.abs() > range.horizontal || y.abs() > range.horizontal {
                    continue;
                }
                let Some(floor) = ground([x, y]) else {
                    continue;
                };
                let floor_offset = (floor - start.height).ceil().clamp(-1e6, 1e6) as i32;
                let mut heights: Vec<_> = (-radius..=radius)
                    .map(|k| center[2] + k * steps[1])
                    .collect();
                heights.push(floor_offset + 2);
                heights.sort_unstable();
                heights.dedup();
                for z in heights {
                    if z.abs() > range.vertical || z < floor_offset {
                        continue;
                    }
                    let delta = [x as f64, y as f64, z as f64];
                    ridge.shifted(delta, &mut line);
                    let steps: &[f64] = if radius == 2 {
                        &[0.04, 0.02, 0.01, 0.005]
                    } else {
                        &[0.01, 0.005, 0.0025, 0.00125]
                    };
                    let (error, camera) = refine_camera(&sample, &line, base, steps);
                    let value = cost(error, delta);
                    if value < best_cost {
                        best_cost = value;
                        best = Pose {
                            camera,
                            offset: [start.offset[0] + delta[0], start.offset[1] + delta[1]],
                            height: start.height + delta[2],
                            error,
                            ..start
                        };
                        next = [x, y, z];
                    }
                }
            }
        }
        if steps == [1, 1] {
            break;
        }
        center = next;
        steps = steps.map(|step| (step / 2).max(1));
        radius = 1;
    }
    best
}

// 空との境界と手前の尾根の両方で高さを比較する。水平移動の探索とは独立に、
// 距離差が小さくて水平位置を推定できない場合にも試す。
fn height_steps(limit: i32) -> Vec<i32> {
    let mut offsets = Vec::new();
    if limit > 0 {
        let step = ((limit + 3) / 4).max(1) as usize;
        for z in (1..=limit).rev().step_by(step) {
            offsets.extend([-z, z]);
        }
    }
    offsets
}

fn height_fit(
    photo: &[[f64; 2]],
    evidence: &super::Evidence,
    sky: &[f64],
    layers: &[Vec<f64>],
    start: Pose,
    dz: i32,
) -> Pose {
    let (_, camera) = refine_camera(
        photo,
        sky,
        start.camera,
        &[0.04, 0.02, 0.01, 0.005, 0.0025, 0.00125],
    );
    let (error, camera) = evidence.refine(photo, sky, layers, camera);
    Pose {
        height: start.height + dz as f64,
        error,
        camera,
        peak_loss: super::peak_score(photo, sky, camera),
        detail: super::detail_support(photo, sky, camera),
        ..start
    }
}

pub(super) fn best_height(
    photo: &[[f64; 2]],
    evidence: &super::Evidence,
    starts: &[Pose],
    limit: i32,
    mut profile: impl FnMut(i32) -> (Vec<f64>, Vec<Vec<f64>>),
    cancelled: &impl Fn() -> bool,
) -> Option<(usize, i32)> {
    let mut best = None;
    let mut score = f64::INFINITY;
    let mut offsets = height_steps(limit);
    let mut seen = std::collections::HashSet::new();
    let mut step = (limit + 3) / 4;
    loop {
        for z in offsets {
            if cancelled() {
                return None;
            }
            if z == 0 || z.abs() > limit || !seen.insert(z) {
                continue;
            }
            let (sky, layers) = profile(z);
            for (i, &start) in starts.iter().enumerate() {
                let p = height_fit(photo, evidence, &sky, &layers, start, z);
                let adjusted = cost(p.error, [0., 0., z as f64]);
                let rank = adjusted + evidence.prior(p.camera);
                if adjusted < start.error && rank < score {
                    best = Some((i, z));
                    score = rank;
                }
            }
        }
        let (_, center) = best?;
        if step <= 2 {
            return best;
        }
        step /= 2;
        offsets = vec![center - step, center + step];
    }
}

impl Terrain<'_> {
    pub fn adjust_height(
        &self,
        photo: &[[f64; 2]],
        evidence: &super::Evidence,
        starts: &[Pose],
        poses: &mut [Pose],
        profile: impl FnMut(i32) -> (Vec<f64>, Vec<Vec<f64>>),
        cancelled: &impl Fn() -> bool,
    ) {
        if !self.range.enabled || self.range.vertical == 0 {
            return;
        }
        let Some((i, z)) = best_height(
            photo,
            evidence,
            starts,
            self.range.vertical,
            profile,
            cancelled,
        ) else {
            return;
        };
        let start = starts[i];
        if cancelled() {
            return;
        }
        // 距離帯による近似だけでは採用せず、元の地形から再計算する。
        let world = photos::adjusted_world(self.origin, start.offset);
        let (sky, _, layers) = self.data.layers_at(world, start.height + z as f64);
        let p = height_fit(photo, evidence, &sky, &layers, start, z);
        let penalty = cost(p.error, [0., 0., z as f64]);
        if penalty < start.error - (start.error * 0.05).max(0.0002) && p.error < poses[i].error {
            poses[i] = p;
        }
    }

    pub fn adjust(
        &mut self,
        photo: &[[f64; 2]],
        evidence: &super::Evidence,
        start: Pose,
        cancelled: &impl Fn() -> bool,
    ) -> Pose {
        if !self.range.enabled
            || (self.range.horizontal == 0 && self.range.vertical == 0)
            || start.error < 0.001
            || cancelled()
        {
            return start;
        }
        let Some(ridge) = Ridge::new(self.line, self.distances, start.camera, photo) else {
            return start;
        };
        let mut candidate = explore(
            photo,
            &ridge,
            start,
            self.range,
            |delta| {
                *self.ground.entry(delta).or_insert_with(|| {
                    let offset = std::array::from_fn(|i| start.offset[i] + delta[i] as f64);
                    self.data
                        .ground(photos::adjusted_world(self.origin, offset))
                })
            },
            cancelled,
        );
        if cancelled() || (candidate.offset == start.offset && candidate.height == start.height) {
            return start;
        }
        // 見え隠れが変わるため、採用前に移動後の地点から地形全体を再投影する。
        let world = photos::adjusted_world(self.origin, candidate.offset);
        let (exact, _, layers) = self.data.layers_at(world, candidate.height);
        (candidate.error, candidate.camera) = refine_camera(
            photo,
            &exact,
            candidate.camera,
            &[0.01, 0.005, 0.0025, 0.00125],
        );
        (candidate.error, candidate.camera) =
            evidence.refine(photo, &exact, &layers, candidate.camera);
        let delta = [
            candidate.offset[0] - start.offset[0],
            candidate.offset[1] - start.offset[1],
            candidate.height - start.height,
        ];
        if cost(candidate.error, delta) < start.error - (start.error * 0.15).max(0.0007) {
            candidate.peak_loss = super::peak_score(photo, &exact, candidate.camera);
            candidate.detail = super::detail_support(photo, &exact, candidate.camera);
            candidate
        } else {
            start
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn height_search_uses_nearer_ridges_even_with_a_flat_horizon() {
        let camera = Camera {
            panorama_aspect: 0.,
            heading: 0.,
            pitch: 0.,
            roll: 0.,
            fov: 1.,
        };
        let photo: Vec<_> = (-50..=50).map(|x| [x as f64 / 100., 0.]).collect();
        let inner = vec![photo.iter().map(|p| [p[0], -0.1]).collect()];
        let evidence = super::super::Evidence {
            photo: &inner,
            ..Default::default()
        };
        let start = Pose {
            camera,
            offset: [0., 0.],
            height: 500.,
            error: 0.007,
            peak_loss: 0.,
            detail: 0.,
        };
        let make = |z: i32| {
            let layers = (0..720)
                .map(|i| {
                    let a = i as f64 * TAU / 720.;
                    vec![(-0.1 * (0.5f64).tan() * a.cos()).atan() - (z + 100) as f64 / 2500.]
                })
                .collect();
            (vec![0.; 720], layers)
        };
        // 画角も同時に調整するため、探索の最終刻み 1 m までの差を許す。
        assert!(matches!(
            best_height(&photo, &evidence, &[start], 100, make, &|| false),
            Some((0, -100..=-99))
        ));
        assert_eq!(
            best_height(&photo, &evidence, &[start], 0, make, &|| false),
            None
        );
        assert_eq!(
            best_height(&photo, &evidence, &[start], 100, make, &|| true),
            None
        );
        assert_eq!(height_steps(1), vec![-1, 1]);
        assert!(height_steps(99).contains(&-99));
    }

    #[test]
    fn parallax_recovers_position_and_rejects_underground_candidates() {
        let n = 7200;
        let line: Vec<_> = (0..n)
            .map(|i| {
                let a = i as f64 * TAU / n as f64;
                0.1 + 0.028 * (a * 18.).sin() + 0.02 * (a * 35.).cos() + 0.015 * (a * 63.).sin()
            })
            .collect();
        let distances: Vec<_> = (0..n)
            .map(|i| {
                let a = i as f64 * TAU / n as f64;
                2200. + 1150. * (a * 24.).sin()
            })
            .collect();
        let camera = Camera {
            panorama_aspect: 0.,
            heading: 0.,
            pitch: 0.,
            roll: 0.,
            fov: 0.65,
        };
        let rays: Vec<_> = (-120..=120).map(|i| [i as f64 / 100., 0.]).collect();
        assert!(Ridge::new(&line, &vec![20000.; n], camera, &rays).is_none());
        let ridge = Ridge::new(&line, &distances, camera, &rays).unwrap();
        let mut shifted = vec![0.; n];
        ridge.shifted([25., -25., 50.], &mut shifted);
        let photo: Vec<_> = rays
            .iter()
            .filter_map(|&p| {
                let angle = camera.ray(p).0;
                let y = super::super::sample(&shifted, angle).tan()
                    / angle.cos()
                    / (camera.fov / 2.).tan();
                y.is_finite().then_some([p[0], y])
            })
            .collect();
        let (error, camera) = refine_camera(&photo, &line, camera, &[0.04, 0.02, 0.01, 0.005]);
        let start = Pose {
            camera,
            offset: [0.; 2],
            height: 800.,
            error,
            peak_loss: 0.,
            detail: 0.,
        };
        let best = explore(
            &photo,
            &ridge,
            start,
            Range::default(),
            |_| Some(780.),
            &|| false,
        );
        assert!(
            (best.offset[0] - 25.).abs() <= 5.
                && (best.offset[1] + 25.).abs() <= 5.
                && (best.height - 850.).abs() <= 5.,
            "{best:?}"
        );
        assert!(best.error < error * 0.5);
        let blocked = explore(
            &photo,
            &ridge,
            start,
            Range::default(),
            |_| Some(890.),
            &|| false,
        );
        assert!(blocked.height >= 890.);
        let cancelled = explore(
            &photo,
            &ridge,
            start,
            Range::default(),
            |_| Some(780.),
            &|| true,
        );
        assert_eq!(cancelled.offset, start.offset);
    }
}
