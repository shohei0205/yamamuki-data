//! 遠くの山が雲で隠れていても、手前の尾根から独立に向きを求める。
use super::{Camera, Pose, TAU, detect};

// 短い線と、草地や人工物の境界のように直線に近い線を除く。
// 画像の座標は高さを 2 とする。左右の傾きは起伏に含めない。
fn distinctive(path: &[[f64; 2]], aspect: f64) -> bool {
    if path.len() < 48 {
        return false;
    }
    let [x, y] = path[0];
    let [u, v] = path[path.len() - 1];
    if (u - x).abs() < 0.8 * aspect {
        return false;
    }
    let slope = (v - y) / (u - x);
    let mean = path.iter().map(|p| p[1] - p[0] * slope).sum::<f64>() / path.len() as f64;
    path.iter()
        .map(|p| (p[1] - p[0] * slope - mean).powi(2))
        .sum::<f64>()
        > path.len() as f64 * 0.018_f64.powi(2)
}

// 単発の一致より、隣り合う点が続けて合う区間を評価する。
fn support(path: &[[f64; 2]], layers: &[Vec<f64>], c: Camera) -> (f64, f64) {
    let t = 2. * (c.fov / 2.).tan();
    let n = layers.len();
    let mut prev = 0.;
    let mut sum = 0.;
    let mut err = 0.;
    for &p in path {
        let (a, e) = c.ray(p);
        let i = ((a / TAU).rem_euclid(1.) * n as f64).round() as usize % n;
        let d = layers[i]
            .iter()
            .map(|v| (v - e).abs() / t)
            .fold(0.015, f64::min);
        let s = 1. / (1. + (d / 0.004).powi(2));
        sum += prev * s;
        err += d;
        prev = s;
    }
    (sum / path.len() as f64, err / path.len() as f64)
}
fn refine(path: &[[f64; 2]], layers: &[Vec<f64>], mut c: Camera) -> (f64, Camera) {
    let mut best = support(path, layers, c).0;
    for step in [0.008, 0.004, 0.002, 0.001, 0.0005, 0.00025] {
        for _ in 0..2 {
            for axis in 0..4 {
                let base = c;
                for s in [-step, step] {
                    let mut v = base;
                    match axis {
                        0 => v.heading += s * v.fov,
                        1 => v.pitch += s * v.fov,
                        2 => v.roll += s,
                        _ => v.fov *= 1. + 2. * s,
                    }
                    if v.roll.abs() > 0.35
                        || v.pitch.abs() > 1.45
                        || !(crate::OBSERVER_MIN_FOV_DEGREES..=super::max_fov(v.panorama_aspect).to_degrees()).contains(&v.fov.to_degrees())
                    {
                        continue;
                    }
                    let val = support(path, layers, v).0;
                    if val > best {
                        best = val;
                        c = v;
                    }
                }
            }
        }
    }
    (best, c)
}
// 方角と画角ごとに、各点と地形の尾根の高さの差を上下角に換算して投票する。
// 同じ上下角を支持する点が多い候補から回転も含めて合わせ直す。
fn search(
    path: &[[f64; 2]],
    layers: &[Vec<f64>],
    hint: f64,
    panorama_aspect: f64,
    cancelled: &impl Fn() -> bool,
) -> Option<(f64, Camera, f64)> {
    let pts: Vec<_> = path
        .iter()
        .step_by(path.len().div_ceil(120))
        .copied()
        .collect();
    let mut seeds = Vec::new();
    let n = layers.len();
    let angles: Vec<_> = if panorama_aspect > 0. {
        (6..=36).map(|i| 2. * ((10. * i as f64).to_radians() / (2. * panorama_aspect)).atan()).collect()
    } else {
        [0.94, 0.975, 1., 1.04].map(|r| hint * r).to_vec()
    };
    for angle in angles {
        if cancelled() {
            return None;
        }
        let fov = angle.clamp(
            crate::OBSERVER_MIN_FOV_DEGREES.to_radians(),
            super::max_fov(panorama_aspect),
        );
        let t = 2. * (fov / 2.).tan();
        let pitch = (pts.iter().map(|p| p[1]).sum::<f64>() / pts.len() as f64 * t / 2.).atan();
        let c = Camera {
            panorama_aspect,
            heading: 0.,
            pitch,
            fov,
            roll: 0.,
        };
        let rays: Vec<_> = pts
            .iter()
            .map(|&p| {
                let (a, e) = c.ray(p);
                (
                    ((a / TAU).rem_euclid(1.) * n as f64).round() as usize,
                    e,
                    if panorama_aspect > 0. { 1. } else { a.cos() },
                )
            })
            .collect();
        for k in (0..n).step_by((n / 720).max(1)) {
            let mut votes = [0u32; 161];
            for &(off, e, cs) in &rays {
                for &h in &layers[(k + off) % n] {
                    let bin = 80. + (e - h) / (cs * t * 0.003);
                    if (1. ..160.).contains(&bin) {
                        let j = bin as usize;
                        votes[j - 1] += 1;
                        votes[j] += 2;
                        votes[j + 1] += 1;
                    }
                }
            }
            let (j, _) = votes.iter().enumerate().max_by_key(|(_, v)| *v).unwrap();
            let c = Camera {
                heading: k as f64 * TAU / n as f64,
                pitch: pitch + (j as f64 - 79.5) * 0.003 * t,
                ..c
            };
            seeds.push((support(&pts, layers, c).0, c));
        }
    }
    seeds.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut refined = Vec::new();
    for &(_, c) in seeds.iter().take(24) {
        refined.push(refine(&pts, layers, c));
    }
    refined.sort_by(|a, b| b.0.total_cmp(&a.0));
    let &(best, c) = refined.first()?;
    // 離れた方角に同程度の一致があるときは決め打ちしない。
    if best < 0.62
        || refined
            .iter()
            .any(|&(score, other)| (other.heading - c.heading).cos() < 0.99 && score > best - 0.04)
    {
        return None;
    }
    let (confidence, error) = support(path, layers, c);
    if confidence < 0.62
        || path
            .chunks(path.len().div_ceil(4))
            .any(|part| support(part, layers, c).0 < 0.30)
    {
        return None;
    }
    Some((confidence, c, error))
}

pub(super) fn candidate(
    paths: &[detect::Line],
    aspect: f64,
    layers: &[Vec<f64>],
    hint: f64,
    before: Pose,
    cancelled: &impl Fn() -> bool,
) -> Option<(f64, Pose)> {
    if layers.is_empty() || !hint.is_finite() || hint <= 0. {
        return None;
    }
    paths
        .iter()
        .filter(|path| distinctive(path, aspect))
        .take(3)
        .filter_map(|path| {
            let (confidence, camera, error) = search(path, layers, hint, before.camera.panorama_aspect, cancelled)?;
            Some((
                confidence,
                Pose {
                    camera,
                    error,
                    ..before
                },
            ))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(x: f64) -> [f64; 2] {
        [x, 0.2 + 0.055 * (7. * x).sin() + 0.027 * (18. * x).cos()]
    }

    #[test]
    fn finds_ridge_crossing_north_and_rejects_ambiguous_direction() {
        let camera = Camera {
            panorama_aspect: 0.,
            heading: 359.5_f64.to_radians(),
            pitch: 0.10,
            roll: 0.,
            fov: 0.95,
        };
        let path: Vec<_> = (0..500).map(|i| point(i as f64 / 250. - 1.)).collect();
        assert!(distinctive(&path, 1.5));
        let mut layers = vec![vec![]; 7200];
        for i in 0..10000 {
            let (a, e) = camera.ray(point(i as f64 / 5000. - 1.));
            let index = ((a / TAU).rem_euclid(1.) * 7200.).round() as usize % 7200;
            layers[index] = vec![e];
        }
        let (_, found, _) = search(&path, &layers, camera.fov, 0., &|| false).unwrap();
        assert!((found.heading - camera.heading).cos() > 0.99999);
        assert!((found.pitch - camera.pitch).abs() < 0.005);
        for i in 1800..5400 {
            layers[i] = layers[(i + 3600) % 7200].clone();
        }
        assert!(search(&path, &layers, camera.fov, 0., &|| false).is_none());
    }

    #[test]
    fn ignores_straight_and_short_edges() {
        let line: Vec<_> = (0..200)
            .map(|i| {
                let x = i as f64 / 100. - 1.;
                [x, 0.3 * x]
            })
            .collect();
        assert!(!distinctive(&line, 1.5));
        let short: Vec<_> = (0..100).map(|i| point(i as f64 / 200.)).collect();
        assert!(!distinctive(&short, 1.5));
    }
}
