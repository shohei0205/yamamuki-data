//! 保存した手動位置合わせを基準に、一括照合を読み取り専用で再実行する。
use super::{Camera, TAU, preview};
use crate::photo_view::{ALGORITHM, Calibration, History, KEY, REVIEW_KEY, Reference, Review};
use anyhow::{Context, Result, ensure};
use eframe::egui::{Pos2, Rect, vec2};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
use yamamuki_terrain_view::PhotoTerrain;

fn camera(c: Calibration, panorama_aspect: f64) -> Camera {
    Camera {
        panorama_aspect,
        heading: -c.yaw,
        pitch: c.pitch,
        roll: -f64::from(c.roll).to_radians(),
        fov: c.fov,
    }
}

fn degrees(delta: f64) -> f64 {
    delta.sin().atan2(delta.cos()).to_degrees().abs()
}

// 手動設定で写真内に見える地形の稜線上の点を、照合後の視点から再投影する。
// 背後に回った点も集計から落とさず、画像の対角長をずれの上限とする。
fn metrics(
    manual: Calibration,
    result: Calibration,
    rect: Rect,
    sky: &[f64],
    distances: &[f64],
    panorama_aspect: f64,
) -> Value {
    let a = camera(manual, panorama_aspect);
    let b = camera(result, panorama_aspect);
    let dx = result.offset[0] - manual.offset[0];
    let dy = result.offset[1] - manual.offset[1];
    let dz = result.height - manual.height;
    let limit = rect.size().length();
    let mut errors = Vec::new();
    for (i, (&e, &d)) in sky.iter().zip(distances).enumerate() {
        if !d.is_finite() || d <= 0. {
            continue;
        }
        let angle = i as f64 * TAU / sky.len() as f64;
        let Some(p) = preview::project(a, rect, angle, e).filter(|p| rect.contains(*p)) else {
            continue;
        };
        let x = d * angle.sin() - dx;
        let y = d * angle.cos() - dy;
        let q = preview::project(b, rect, x.atan2(y), (d * e.tan() - dz).atan2(x.hypot(y)));
        errors.push(q.map_or(limit, |q| p.distance(q).min(limit)));
    }
    errors.sort_by(f32::total_cmp);
    json!({"heading_deg":degrees(b.heading-a.heading),"pitch_deg":degrees(b.pitch-a.pitch),
        "roll_deg":degrees(b.roll-a.roll),"fov_deg":degrees(b.fov-a.fov),
        "position_m":dx.hypot(dy),"height_m":dz.abs(),"points":errors.len(),
        "median_px":errors.get(errors.len()/2),"p90_px":errors.get(errors.len()*9/10)})
}

// 近くで撮った連写が両群に散らばらないように、撮影地点の区画で固定する。
fn group([lat, lon]: [f64; 2]) -> &'static str {
    let key = format!("{:.0}/{:.0}", lat * 100., lon * 100.);
    let hash = key
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    if hash % 5 == 0 {
        "validation"
    } else {
        "development"
    }
}

// 手動値との距離とは別に、写真から検出した点のうち地形と重なる割合を測る。
// 地形が欠けた方向も分母に残す。木や雲などの誤検出が含まれるため正解率ではない。
fn ridge_support(points: &[[f64; 2]], sky: &[f64], c: Camera, rect: Rect) -> Option<f64> {
    if points.is_empty() || sky.is_empty() {
        return None;
    }
    let close = points.iter().filter(|&&p| {
        let (angle, _) = c.ray(p);
        let pos = rect.center() + vec2(p[0] as f32, -p[1] as f32) * (rect.height() / 2.);
        preview::project(c, rect, angle, super::sample(sky, angle))
            .is_some_and(|q| q.distance(pos) <= 0.015 * rect.height())
    }).count();
    Some(close as f64 / points.len() as f64)
}

fn evaluate(
    path: &Path,
    r: &Reference,
    location: Option<crate::photos::Location>,
    terrain: &mut PhotoTerrain,
) -> Result<Value> {
    let m = r.manual;
    let (input, exif, [w, h]) = crate::photos::evaluation_input(path, m, location)?;
    let rect = Rect::from_min_size(Pos2::ZERO, vec2(w as f32, h as f32));
    let stop = AtomicBool::new(false);
    let candidates = input.align_candidates(terrain, &stop)?;
    let found = candidates[0];
    let headings: Vec<_> = candidates.iter()
        .map(|c| (-c.yaw).to_degrees().rem_euclid(360.))
        .collect();
    let [lat, lon] = m.coordinates;
    let world = crate::photos::adjusted_world(crate::points::project(lat, lon), m.offset);
    let (data, _) = terrain.load(
        world,
        Some(m.height),
        crate::DEFAULT_OBSERVER_EYE_OFFSET,
        &stop,
    )?;
    let (sky, distance, _) = data.layers_at(world, m.height);
    let score = |c| metrics(m, c, rect, &sky, &distance, if exif.panorama { w as f64 / h as f64 } else { 0. });
    let photo = preview::Photo::default();
    let trace = photo.extract(path)?;
    let aspect = if exif.panorama { trace.aspect() } else { 0. };
    let support = |c, line: &[f64]| ridge_support(&trace.points, line, camera(c, aspect), rect);
    let [lat, lon] = found.coordinates;
    let auto_world = crate::photos::adjusted_world(crate::points::project(lat, lon), found.offset);
    let (auto_sky, _, _) = data.layers_at(auto_world, found.height);
    let ridge = json!({"auto":support(found, &auto_sky), "manual":support(m, &sky)});
    let error = score(found);
    let original = r.original.as_ref().map(|o| score(o.value));
    let delta = original
        .as_ref()
        .and_then(|old| Some(error["median_px"].as_f64()? - old["median_px"].as_f64()?));
    Ok(
        json!({"exif":exif,"size":[w,h],"result":found,"candidate_headings_deg":headings,"error":error,
        "original_error":original,"delta_px":delta,"ridge_support":ridge}),
    )
}

type Cases = BTreeMap<PathBuf, (Reference, Option<crate::photos::Location>)>;

fn collect(stored: &BTreeMap<String, String>, explicit: &[PathBuf]) -> Result<Cases> {
    let mut cases = BTreeMap::new();
    if explicit.is_empty() {
        if let Some(raw) = stored.get(REVIEW_KEY) {
            let reviews: BTreeMap<PathBuf, Review> = ron::from_str(raw)?;
            for (path, review) in reviews {
                if let Some(reference) = review.reference {
                    cases.insert(path, (reference, Some(review.location)));
                }
            }
        }
    } else {
        let history: History = ron::from_str(stored.get(KEY).context("保存値がありません")?)?;
        for path in explicit {
            let manual = *history
                .get(path)
                .filter(|v| v.aligned)
                .with_context(|| format!("調整済みの記録がありません {}", path.display()))?;
            cases.insert(
                path.clone(),
                (
                    Reference {
                        manual,
                        original: None,
                    },
                    None,
                ),
            );
        }
    }
    Ok(cases)
}

pub fn run(args: Vec<PathBuf>) -> Result<()> {
    let [db, out, explicit @ ..] = args.as_slice() else {
        anyhow::bail!("地形 SQLite と新規レポートのパスを指定してください")
    };
    // 同じ評価データを使い続ける場合は、保存設定のコピーを指定できる。
    let (settings, explicit) = match explicit {
        [flag, path, remaining @ ..] if flag == Path::new("--settings") => {
            (path.clone(), remaining)
        }
        _ => (
            eframe::storage_dir(crate::APP_ID)
                .context("保存先がありません")?
                .join("app.ron"),
            explicit,
        ),
    };
    let stored = ron::from_str(&std::fs::read_to_string(settings)?)?;
    let cases = collect(&stored, explicit)?;
    ensure!(
        !out.exists(),
        "レポートは新しいファイル名で指定してください"
    );
    let mut rows = Vec::new();
    if !cases.is_empty() {
        let mut terrain = PhotoTerrain::from_path(db, &AtomicBool::new(false))?;
        for (path, (reference, location)) in cases {
            let mut row = json!({"path":path,"group":group(reference.manual.coordinates),"reference":reference});
            match evaluate(&path, &reference, location, &mut terrain) {
                Ok(v) => row["evaluation"] = v,
                Err(e) => row["failure"] = json!(format!("{e:#}")),
            }
            rows.push(row);
        }
    }
    let mut summary = json!({});
    for name in ["development", "validation"] {
        let cases: Vec<_> = rows.iter().filter(|r| r["group"] == name).collect();
        let mut px: Vec<_> = cases
            .iter()
            .filter_map(|r| r["evaluation"]["error"]["median_px"].as_f64())
            .collect();
        px.sort_by(f64::total_cmp);
        let delta: Vec<_> = cases
            .iter()
            .filter_map(|r| r["evaluation"]["delta_px"].as_f64())
            .collect();
        summary[name] = json!({"improved":delta.iter().filter(|d|**d<0.).count(),
            "worse":delta.iter().filter(|d|**d>0.).count(),"compared":delta.len(),"count":cases.len(),"failed":cases.iter().filter(|r|r.get("failure").is_some()).count(),
            "measured":px.len(),"median_px":px.get(px.len()/2)});
    }
    let report = json!({"algorithm":ALGORITHM,"summary":summary,"photos":rows});
    serde_json::to_writer_pretty(std::fs::File::create_new(out)?, &report)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ridge_support_measures_detected_points_without_a_manual_reference() {
        let c = Camera { heading: 0., pitch: 0., roll: 0., fov: 1., panorama_aspect: 0. };
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(600., 400.));
        let points = [[0., 0.], [0.2, 0.4]];
        assert_eq!(ridge_support(&points, &[0.; 360], c, rect), Some(0.5));
        assert_eq!(ridge_support(&points, &[f64::NAN; 360], c, rect), Some(0.));
        assert_eq!(ridge_support(&[], &[0.; 360], c, rect), None);
    }

    #[test]
    fn automatically_selects_manual_references_but_not_unverified_legacy_values() -> Result<()> {
        let mut history = History::default();
        let c = Calibration {
            coordinates: [35., 138.],
            exif: None,
            offset: [0.; 2],
            height: 100.,
            yaw: 0.,
            pitch: 0.,
            roll: 0.,
            fov: 1.,
            aligned: true,
        };
        let old = PathBuf::from("旧版.jpg");
        let corrected = PathBuf::from("手直し.jpg");
        history.insert(old.clone(), c);
        history.automatic("自動.jpg".into(), c, Default::default());
        history.automatic(corrected.clone(), c, Default::default());
        let review = history.reviews.get_mut(&corrected).unwrap();
        review.reference = Some(Reference {
            original: review.latest.clone(),
            manual: Calibration { height: 92., ..c },
        });
        let mut stored = BTreeMap::from([(KEY.to_owned(), ron::to_string(&history)?)]);
        assert!(collect(&stored, &[])?.is_empty());
        stored.insert(REVIEW_KEY.to_owned(), ron::to_string(&history.reviews)?);
        let cases = collect(&stored, &[])?;
        assert_eq!(cases.len(), 1);
        assert_eq!(cases[&corrected].0.manual.height, 92.);
        assert_eq!(
            collect(&stored, std::slice::from_ref(&old))?[&old]
                .0
                .manual
                .height,
            100.
        );
        Ok(())
    }

    #[test]
    fn reprojection_handles_north_distance_and_points_behind_camera() {
        let c = Calibration {
            coordinates: [35., 138.],
            exif: None,
            offset: [0.; 2],
            height: 100.,
            yaw: 0.,
            pitch: 0.,
            roll: 0.,
            fov: std::f64::consts::FRAC_PI_2,
            aligned: true,
        };
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(1600., 1000.));
        let compare = |result| metrics(c, result, rect, &[0.], &[1000.], 0.);
        assert_eq!(compare(c)["median_px"], 0.);
        assert_eq!(compare(Calibration { height: 110., ..c })["median_px"], 5.);
        assert_eq!(
            compare(Calibration {
                offset: [10., 0.],
                ..c
            })["median_px"],
            5.
        );
        assert_eq!(
            compare(Calibration { yaw: TAU / 2., ..c })["median_px"],
            rect.size().length() as f64
        );
        assert!((degrees(358_f64.to_radians()) - 2.).abs() < 1e-8);
    }
}
