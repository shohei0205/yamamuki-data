//! 空との境界と、霞の濃さが変わる山どうしの境界を分けてたどる。
use anyhow::{Result, ensure};
use eframe::egui;

pub(super) type Line = Vec<[f64; 2]>;

// 横に長い写真では雲や手前の木を横切って一本の線を引かず、
// 空から遠景の青い斜面へ変わる点を、近くの列でも続いている場所だけ残す。
pub(super) fn panorama_horizon(image: &egui::ColorImage) -> Option<Line> {
    let [w, h] = image.size;
    if w < 48 || h < 24 { return None; }
    let mut rows = vec![None; w];
    for x in 1..w-1 {
        let color = |y: usize| {
            let mut light = 0.;
            let mut blue = 0.;
            for u in x-1..=x+1 {
                let p = image[(u, y)];
                light += (p.r() as f32 + p.g() as f32 + p.b() as f32) / 9.;
                blue += (p.b() as f32 - p.r() as f32) / 3.;
            }
            (light, blue)
        };
        let mut best = 9.;
        for y in 2..h-2 {
            let (above, a) = color(y-1);
            let (below, b) = color(y+1);
            let score = (above - below).min(45.) * ((b - 30.) / 30.).clamp(0., 1.)
                * ((b - a + 5.) / 30.).clamp(0., 1.) * ((above - 105.) / 50.).clamp(0., 1.);
            if score > best {
                best = score;
                rows[x] = Some(y);
            }
        }
    }
    let mut points = Vec::new();
    for (x, &row) in rows.iter().enumerate() {
        let Some(y) = row else { continue };
        let votes = rows[x.saturating_sub(6)..(x+7).min(w)].iter()
            .filter(|r| r.is_some_and(|v| v.abs_diff(y) <= 3)).count();
        if votes >= 6 {
            points.push([(2. * x as f64 + 1. - w as f64) / h as f64, 1. - 2. * y as f64 / h as f64]);
        }
    }
    (points.len() * 2 >= w).then_some(points)
}

pub(super) fn extract(image: &egui::ColorImage) -> Result<(Line, Vec<Line>)> {
    let [w, h] = image.size;
    ensure!(w >= 48 && h >= 24, "写真が小さすぎます");
    let mut sky = vec![0f32; w * h];
    let mut inner = sky.clone();
    // 遠い斜面では大気の影響で暗い部分が明るく青みがかる。
    // 上側に細かな模様が多い市街地・草木や、細い電線を弱める。
    let light: Vec<f32> = image
        .pixels
        .iter()
        .map(|c| 0.30 * c.r() as f32 + 0.46 * c.g() as f32 + 0.24 * c.b() as f32)
        .collect();
    let mut mean = light.clone();
    for (src, dst) in light.chunks_exact(w).zip(mean.chunks_exact_mut(w)) {
        for x in 1..w - 1 {
            dst[x] = (src[x - 1] + 2. * src[x] + src[x + 1]) * 0.25;
        }
    }
    for x in 0..w {
        let reference = (0..8)
            .map(|k| mean[(h / 16 + k * h / 50) * w + x])
            .sum::<f32>()
            / 8.;
        let tint = (0..8)
            .map(|k| {
                let c = image[(x, h / 16 + k * h / 50)];
                c.b() as f32 - c.r() as f32
            })
            .sum::<f32>()
            / 8.;
        for y in 5..h - 5 {
            let j = y * w + x;
            let a = mean[j - w];
            let b = mean[j];
            let top = (mean[j - 2 * w] + mean[j - 3 * w] + mean[j - 4 * w]) * 0.333333;
            let bottom = (mean[j + w] + mean[j + 2 * w] + mean[j + 3 * w]) * 0.333333;
            let texture = (mean[j - 2 * w] - mean[j - 3 * w]).abs()
                + (mean[j - 3 * w] - mean[j - 4 * w]).abs()
                + (mean[j - 4 * w] - mean[j - 5 * w]).abs();
            let sharp = (a - b) * 0.6 + (mean[j - 2 * w] - mean[j + w]) * 0.4;
            let strength = (sharp * 0.7 + (top - bottom) * 0.3)
                .min((top - bottom) * 1.4)
                .max(0.);
            let above = image[(x, y - 3)];
            let blue = above.b() as f32 - above.r() as f32;
            let quiet = 1. / (1. + texture * 0.22);
            sky[x * h + y] = strength.min(60.)
                * quiet
                * (1. - (blue - tint - 4.) / 18.).clamp(0.08, 1.)
                * ((top / reference.max(1.) - 0.68) * 4.5).clamp(0.06, 1.);
            // 細い枝や電線を除くため、境界から離れても明るさや色の差が残るか調べる。
            let radius = 10.min(y).min(h - 1 - y);
            let far = (mean[j - radius * w] + mean[j - (radius - 2) * w]) * 0.5;
            let near = (mean[j + radius * w] + mean[j + (radius - 2) * w]) * 0.5;
            if far - near < 2. {
                sky[x * h + y] *= 0.05;
            }
            // 1 画素だけ暗い電線には、上下 2 点の両方で色の差が続かない。
            let tint_at = |v| {
                let c = image[(x, v)];
                c.b() as f32 - c.r() as f32
            };
            let color_drop =
                (blue.min(tint_at(y - 2)) - tint_at(y + 3).max(tint_at(y + 2))).clamp(0., 20.);
            let contrast =
                (strength + 0.42 * color_drop).min((far - near + 0.5 * color_drop).max(0.) * 1.6);
            let haze = ((blue + 12.) / 26.).clamp(0.36, 1.) * ((top - 30.) / 58.).clamp(0.25, 1.);
            let mut score = contrast.min(40.) * quiet * haze;
            // 日の当たる手前の斜面は奥より明るいこともある。横方向にも
            // 霞の色の差が続いていれば、明暗が逆転していても候補に含める。
            if color_drop > 3. && blue > 6. && far - near > -60. {
                let mut sustained = 0.;
                let mut upper = 0.;
                for u in [x.saturating_sub(3), x, (x + 3).min(w - 1)] {
                    let tint_at = |v| {
                        let c = image[(u, v)];
                        c.b() as f32 - c.r() as f32
                    };
                    upper += tint_at(y - 4) + tint_at(y - 2);
                    let change = tint_at(y - 4) + tint_at(y - 2) - tint_at(y + 2) - tint_at(y + 4);
                    sustained += change.clamp(-10., 32.);
                }
                if upper > 50. {
                    score =
                        score.max((sustained / 6. - 3.).max(0.) * 1.15 / (1. + 0.055 * texture));
                }
            }
            inner[x * h + y] = score;
        }
    }
    let point = |x: usize, y: usize| {
        [
            (2. * x as f64 + 1. - w as f64) / h as f64,
            1. - 2. * y as f64 / h as f64,
        ]
    };
    let path = track(&sky, w, h);
    let mut horizon = Vec::new();
    for (x, y) in path {
        if sky[x * h + y] >= 1.5 {
            horizon.push(point(x, y));
        }
        // 空の境界の再検出を避け、手前の尾根を探す。
        let end = (y + h / 4).min(h);
        inner[x * h..x * h + (y + 5).min(h)].fill(0.);
        inner[x * h + end..(x + 1) * h].fill(0.);
    }
    let ridges: Vec<Line> = contours(&inner, w, h)
        .into_iter()
        .map(|path| path.into_iter().map(|(x, y)| point(x, y)).collect())
        .collect();
    ensure!(
        !horizon.is_empty() || !ridges.is_empty(),
        "写真から稜線を抽出できません"
    );
    Ok((horizon, ridges))
}

// 各列で縦方向の極大点だけを残し、直前の数列から滑らかにつながる点を探す。
// 分岐があるときは長く続く線から採用し、重なる部分を二重に数えない。
fn contours(scores: &[f32], w: usize, h: usize) -> Vec<Vec<(usize, usize)>> {
    struct Node {
        x: usize,
        y: usize,
        parent: Option<usize>,
        value: f32,
        slope: f32,
    }
    let mut nodes = Vec::<Node>::new();
    let mut columns = vec![0; w + 1];
    for x in 0..w {
        let col = &scores[x * h..(x + 1) * h];
        for y in 5..h - 5 {
            let s = col[y];
            if s < 2.5 || s < col[y - 1] || s <= col[y + 1] {
                continue;
            }
            let mut best = 0.;
            let mut parent = None;
            let mut slope = 0.;
            for u in x.saturating_sub(4)..x {
                let dx = (x - u) as f32;
                for j in columns[u]..columns[u + 1] {
                    let p = &nodes[j];
                    let dy = (y as f32 - p.y as f32) / dx;
                    if dy.abs() > 2.5 {
                        continue;
                    }
                    let value =
                        p.value - 2.8 * (dx - 1.) - 0.9 * dy.abs() - 1.6 * (dy - p.slope).abs();
                    if value > best {
                        best = value;
                        parent = Some(j);
                        slope = 0.55 * dy + 0.45 * p.slope;
                    }
                }
            }
            let value = best + s.min(16.) - 3.;
            if value > 0. {
                nodes.push(Node {
                    x,
                    y,
                    parent,
                    value,
                    slope,
                });
            }
        }
        columns[x + 1] = nodes.len();
    }
    let mut order: Vec<_> = (0..nodes.len())
        .filter(|&i| nodes[i].value >= 40.)
        .collect();
    order.sort_unstable_by(|&a, &b| nodes[b].value.total_cmp(&nodes[a].value));
    let mut used = vec![false; w * h];
    let mut lines = Vec::new();
    for end in order {
        let mut line = Vec::new();
        let mut next = Some(end);
        while let Some(i) = next {
            let p = &nodes[i];
            if used[p.x * h + p.y] {
                break;
            }
            line.push((p.x, p.y));
            next = p.parent;
        }
        if line.len() < (w / 28).max(14) {
            continue;
        }
        let span = line[0].0 - line.last().unwrap().0 + 1;
        let relief =
            line.iter().map(|p| p.1).max().unwrap() - line.iter().map(|p| p.1).min().unwrap();
        if line.len() * 5 < span * 4 || (relief < 3 && span < w / 8) {
            continue;
        }
        for &(x, y) in &line {
            used[x * h + y - 4..=x * h + y + 4].fill(true);
        }
        lines.push(line);
    }
    lines
}

// 空との境界は画像全体を横断させる。
fn track(scores: &[f32], w: usize, h: usize) -> Vec<(usize, usize)> {
    let mut prev = vec![0.; h];
    let mut next = vec![0.; h];
    let mut back = vec![0i8; w * h];
    let mut best = (f32::NEG_INFINITY, 0, 0);
    for x in 0..w {
        for y in 5..h - 5 {
            let mut value = f32::NEG_INFINITY;
            for k in (y - 4).max(5)..=(y + 4).min(h - 6) {
                let d = y.abs_diff(k) as f32;
                let s = prev[k] - 1.4 * d - 0.65 * d * d;
                if s > value {
                    value = s;
                    back[x * h + y] = (k as isize - y as isize) as i8;
                }
            }
            let score = value + scores[x * h + y];
            next[y] = score;
            if x == w - 1 && score > best.0 {
                best = (score, x, y);
            }
        }
        std::mem::swap(&mut prev, &mut next);
    }
    let (score, end, mut y) = best;
    if score <= 0. {
        return vec![];
    }
    let mut out = Vec::new();
    for x in (0..=end).rev() {
        let dy = back[x * h + y];
        out.push((x, y));
        y = (y as isize + dy as isize) as usize;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn panorama_skips_clouds_and_occluded_columns() {
        let mut image = egui::ColorImage::new([480, 100], egui::Color32::WHITE);
        for x in 0usize..480 {
            let ridge = 44 + x.abs_diff(240) / 30;
            for y in 12..100 {
                image[(x, y)] = if (210..260).contains(&x) {
                    egui::Color32::DARK_GREEN
                } else if y < ridge {
                    egui::Color32::from_gray(160)
                } else {
                    egui::Color32::from_rgb(70, 115, 150)
                };
            }
        }
        let points = panorama_horizon(&image).unwrap();
        assert!(points.len() > 400);
        for [x, y] in points {
            assert!(x.abs() > 0.35);
            assert!(((1. - y) * 50. - (44. + x.abs() * 50. / 30.)).abs() <= 2.);
        }
    }

    #[test]
    fn follows_sunlit_ridge_across_a_short_gap() -> Result<()> {
        let mut image = egui::ColorImage::new([240, 240], egui::Color32::from_gray(230));
        for x in 0usize..240 {
            let edge = 105 + x.abs_diff(120) / 8;
            for y in 75..240 {
                image[(x, y)] = if y < edge || (119..122).contains(&x) {
                    egui::Color32::from_rgb(85, 100, 120)
                } else {
                    egui::Color32::from_rgb(140, 126, 112)
                };
            }
        }
        let (_, lines) = extract(&image)?;
        assert!(lines.iter().any(|line| line.len() > 220
            && line.iter().all(|&[x, y]| {
                let height = 105. + (x * 120.).abs() / 8.;
                ((1. - y) * 120. - height).abs() < 3.
            })));
        Ok(())
    }

    #[test]
    fn ignores_a_wire_above_a_plain_slope() -> Result<()> {
        let mut image = egui::ColorImage::new([240, 240], egui::Color32::from_gray(220));
        assert!(extract(&image).is_err());
        for x in 0..240 {
            image[(x, 50)] = egui::Color32::BLACK;
            for y in 100..240 {
                image[(x, y)] = egui::Color32::from_rgb(100, 120, 140);
            }
            image[(x, 130)] = egui::Color32::BLACK;
        }
        let (sky, lines) = extract(&image)?;
        assert!(sky.len() > 230 && sky.iter().all(|p| ((1. - p[1]) * 120. - 100.).abs() <= 1.));
        assert!(lines.is_empty());
        Ok(())
    }

    #[test]
    fn separates_two_overlapping_ridges_below_sky() -> Result<()> {
        let mut image = egui::ColorImage::new([360, 300], egui::Color32::from_rgb(214, 222, 232));
        for x in 0usize..360 {
            let sky = 100 + x.abs_diff(180) / 15;
            let middle = 122 + x.abs_diff(120) / 18;
            let near = 145 + x.abs_diff(215) / 12;
            for y in sky..300 {
                image[(x, y)] = if y < middle {
                    egui::Color32::from_rgb(153, 172, 195)
                } else if y < near {
                    egui::Color32::from_rgb(106, 127, 157)
                } else {
                    egui::Color32::from_rgb(48, 60, 67)
                };
            }
        }
        let (sky, lines) = extract(&image)?;
        assert!(sky.len() > 330);
        let has = |height: f64| {
            lines.iter().any(|line| {
                line.iter()
                    .any(|&[x, y]| x.abs() < 0.01 && ((1. - y) * 150. - height).abs() < 2.)
            })
        };
        assert!(has(125.) && has(147.));
        Ok(())
    }
}
