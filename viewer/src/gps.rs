mod profile;

use crate::{coverage::clip_segment, map::View, points::project};
use anyhow::{Context, Result, ensure};
use eframe::egui::{self, Color32, Rect, Stroke};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use yamamuki_terrain_view::{TrackLayer, TrackPoint};

pub const EXTENSIONS: &[&str] = &["gpx", "kml", "geojson"];
const COLORS: [Color32; 5] = [
    Color32::from_rgb(223, 21, 82),
    Color32::from_rgb(0, 108, 233),
    Color32::from_rgb(0, 147, 103),
    Color32::from_rgb(156, 56, 223),
    Color32::from_rgb(238, 109, 0),
];

#[derive(Clone, Copy)]
struct Point {
    world: [f64; 2],
    height: Option<f64>,
    distance: f64,
}

fn point(lon: f64, lat: f64, height: Option<f64>) -> Result<Point> {
    ensure!(
        (-180.0..=180.).contains(&lon)
            && (-90.0..=90.).contains(&lat)
            && height.is_none_or(f64::is_finite),
        "軌跡の経度・緯度・標高を確認してください"
    );
    Ok(Point {
        world: project(lat, lon),
        distance: 0.,
        height,
    })
}

pub struct Track {
    pub path: PathBuf,
    pub enabled: bool,
    pub profile_open: bool,
    pub follow_terrain: bool,
    ground_lines: OnceLock<Vec<Arc<[TrackPoint]>>>,
    profile: profile::Profile,
    pub bounds: [[f64; 2]; 2],
    pub color: Color32,
    segments: Vec<Vec<Point>>,
    terrain_lines: Vec<Arc<[TrackPoint]>>,
}

fn xml(data: &str, gpx: bool) -> Result<Vec<Vec<Point>>> {
    let doc = roxmltree::Document::parse(data)?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name(if gpx { "gpx" } else { "kml" }),
        "ファイルの内容が拡張子と一致しません"
    );
    let mut lines = Vec::new();
    for node in root.descendants().filter(|n| n.is_element()) {
        let tag = node.tag_name().name();
        if gpx && matches!(tag, "trkseg" | "rte") {
            let key = if tag == "trkseg" { "trkpt" } else { "rtept" };
            let mut line = Vec::new();
            for p in node.children().filter(|n| n.has_tag_name(key)) {
                let lon = p.attribute("lon").context("経度がありません")?.parse()?;
                let lat = p.attribute("lat").context("緯度がありません")?.parse()?;
                let height = p
                    .children()
                    .find(|n| n.has_tag_name("ele"))
                    .and_then(|n| n.text())
                    .map(|text| text.trim().parse())
                    .transpose()?;
                line.push(point(lon, lat, height)?);
            }
            lines.push(line);
        } else if !gpx && matches!(tag, "LineString" | "Track") {
            let mut line = Vec::new();
            for child in node.children().filter(|n| n.is_element()) {
                let text = child.text().unwrap_or_default();
                if tag == "LineString" && child.has_tag_name("coordinates") {
                    for tuple in text.split_whitespace() {
                        line.push(kml_point(tuple.split(','))?);
                    }
                } else if tag == "Track" && child.has_tag_name("coord") {
                    if text.trim().is_empty() {
                        lines.push(std::mem::take(&mut line));
                    } else {
                        line.push(kml_point(text.split_whitespace())?);
                    }
                }
            }
            lines.push(line);
        }
    }
    Ok(lines)
}

fn kml_point<'a>(mut fields: impl Iterator<Item = &'a str>) -> Result<Point> {
    let lon = fields.next().context("経度がありません")?.parse()?;
    let lat = fields.next().context("緯度がありません")?.parse()?;
    let height = fields.next().map(str::parse).transpose()?;
    point(lon, lat, height)
}

fn geo_line(coords: &Value) -> Result<Vec<Point>> {
    coords
        .as_array()
        .context("座標の配列がありません")?
        .iter()
        .map(|p| {
            point(
                p[0].as_f64().context("経度がありません")?,
                p[1].as_f64().context("緯度がありません")?,
                p.get(2)
                    .filter(|v| !v.is_null())
                    .map(|v| v.as_f64().context("標高が数値ではありません"))
                    .transpose()?,
            )
        })
        .collect()
}

fn geojson(v: &Value, lines: &mut Vec<Vec<Point>>) -> Result<()> {
    match v["type"].as_str() {
        Some("FeatureCollection" | "GeometryCollection") => {
            let key = if v["type"] == "FeatureCollection" {
                "features"
            } else {
                "geometries"
            };
            for item in v[key].as_array().context("地物の配列がありません")? {
                geojson(item, lines)?;
            }
        }
        Some("Feature") => geojson(&v["geometry"], lines)?,
        Some("LineString") => lines.push(geo_line(&v["coordinates"])?),
        Some("MultiLineString") => {
            for line in v["coordinates"]
                .as_array()
                .context("線の配列がありません")?
            {
                lines.push(geo_line(line)?);
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn format(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    EXTENSIONS
        .iter()
        .copied()
        .find(|e| e.eq_ignore_ascii_case(ext))
}

impl Point {
    fn terrain_point(self) -> TrackPoint {
        TrackPoint {
            world: self.world,
            height: self.height,
        }
    }
}

// 標高を指定しない点は、描画中の地形から GPU が高さを求める。
fn ground_line(line: &[Point], spacing: f64) -> Arc<[TrackPoint]> {
    let mut points = Vec::with_capacity(line.len());
    points.push(TrackPoint {
        world: line[0].world,
        height: None,
    });
    for edge in line.windows(2) {
        let (a, b) = (edge[0], edge[1]);
        let steps = ((b.distance - a.distance) / spacing).ceil().max(1.) as usize;
        for i in 1..steps {
            let t = i as f64 / steps as f64;
            let world = std::array::from_fn(|j| a.world[j] + (b.world[j] - a.world[j]) * t);
            points.push(TrackPoint {
                world,
                height: None,
            });
        }
        points.push(TrackPoint {
            world: b.world,
            height: None,
        });
    }
    points.into()
}

impl Track {
    pub fn terrain_layers(&self) -> impl Iterator<Item = TrackLayer> + '_ {
        let lines = if self.follow_terrain {
            self.ground_lines.get_or_init(|| {
                // 長い直線も途中の起伏に沿わせる。長距離のログでは追加点を約 10 万点までに抑える。
                let spacing = (self.profile.distance / 100_000.).max(10.);
                self.segments
                    .iter()
                    .map(|line| ground_line(line, spacing))
                    .collect()
            })
        } else {
            &self.terrain_lines
        };
        lines.iter().map(|points| TrackLayer {
            points: Arc::clone(points),
            color: self.color,
        })
    }
    pub fn open(path: PathBuf, format: &str) -> Result<Self> {
        let data = std::fs::read_to_string(&path)?;
        let data = data.trim_start_matches('\u{feff}');
        let mut segments = if format == "geojson" {
            let mut lines = Vec::new();
            geojson(&serde_json::from_str(data)?, &mut lines)?;
            lines
        } else {
            xml(data, format == "gpx")?
        };
        segments.retain(|line| line.len() >= 2);
        ensure!(!segments.is_empty(), "2 点以上の軌跡がありません");
        let mut bounds = [[1.0_f64; 2], [0.0_f64; 2]];
        for p in segments.iter().flatten() {
            for (i, x) in p.world.into_iter().enumerate() {
                bounds[0][i] = bounds[0][i].min(x);
                bounds[1][i] = bounds[1][i].max(x);
            }
        }
        Ok(Self {
            path,
            enabled: true,
            profile_open: false,
            follow_terrain: false,
            ground_lines: OnceLock::new(),
            profile: profile::Profile::measure(&mut segments),
            terrain_lines: segments
                .iter()
                .map(|line| line.iter().map(|p| p.terrain_point()).collect())
                .collect(),
            color: COLORS[0],
            bounds,
            segments,
        })
    }

    pub fn add(mut self, tracks: &mut Vec<Self>) {
        self.color = COLORS
            .into_iter()
            .min_by_key(|c| tracks.iter().filter(|t| t.color == *c).count())
            .unwrap();
        tracks.push(self);
    }

    pub fn paint(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        view: &View,
        projection: Option<&yamamuki_terrain_view::Projection>,
    ) {
        let clip = painter.clip_rect().expand(3.);
        let mut edges = Vec::new();
        for line in &self.segments {
            let mut prev = None;
            for p in line {
                let pos = p.screen(rect, view, projection);
                if let (Some(a), Some(b)) = (prev, pos)
                    && let Some(edge) = clip_segment(clip, [a, b])
                {
                    edges.push(edge);
                }
                prev = pos;
            }
        }
        for stroke in [
            Stroke::new(5_f32, Color32::WHITE),
            Stroke::new(3_f32, self.color),
        ] {
            painter.extend(edges.iter().map(|e| egui::Shape::line_segment(*e, stroke)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(ext: &str, text: &str) -> Result<Track> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(format!("軌跡.{ext}"));
        std::fs::write(&path, text)?;
        let crate::OpenedFile::Track(track) = crate::read_file(path)? else {
            panic!()
        };
        Ok(track)
    }

    #[test]
    fn gpx_keeps_segments_and_routes_separate() -> Result<()> {
        let track = load(
            "GPX",
            r#"<gpx xmlns="http://www.topografix.com/GPX/1/1">
        <trk><trkseg><trkpt lat="36" lon="138"><ele>123</ele></trkpt><trkpt lat="35" lon="139"/></trkseg>
        <trkseg><trkpt lat="35" lon="140"/><trkpt lat="35" lon="141"/></trkseg></trk>
        <rte><rtept lat="34" lon="139"/><rtept lat="35" lon="139"/></rte></gpx>"#,
        )?;
        assert_eq!(track.segments.len(), 3);
        let layers: Vec<_> = track.terrain_layers().collect();
        assert_eq!(layers.len(), 3);
        assert_eq!(layers[0].points[0].height, Some(123.));
        assert_eq!(layers[0].points[1].height, None);
        assert_eq!(track.segments[0][0].height, Some(123.));
        assert_eq!(track.bounds, [project(36., 138.), project(34., 141.)]);
        Ok(())
    }

    #[test]
    fn kml_reads_lines_and_tracks_as_longitude_first() -> Result<()> {
        let track = load(
            "kml",
            r#"<kml xmlns:gx="http://www.google.com/kml/ext/2.2"><LineString>
        <coordinates>138,36,123 139,35</coordinates></LineString>
        <gx:Track><gx:coord>138 36 123</gx:coord><gx:coord>139 35 0</gx:coord></gx:Track></kml>"#,
        )?;
        assert_eq!(track.segments.len(), 2);
        for line in track.segments {
            assert_eq!(line[0].world, project(36., 138.));
            assert_eq!(line[0].height, Some(123.));
        }
        Ok(())
    }

    #[test]
    fn geojson_keeps_lines_and_ignores_points() -> Result<()> {
        let track = load(
            "geojson",
            r#"{"type":"FeatureCollection","features":[
        {"type":"Feature","geometry":{"type":"Point","coordinates":[0,0]}},
        {"type":"Feature","geometry":{"type":"MultiLineString","coordinates":[
            [[138,36],[139,35]],[[139,34],[140,35]]]}}]}"#,
        )?;
        assert_eq!(track.segments.len(), 2);
        assert_eq!(track.bounds, [project(36., 138.), project(34., 140.)]);
        Ok(())
    }

    #[test]
    fn draws_only_the_two_recorded_segments() -> Result<()> {
        let track = load(
            "geojson",
            r#"{"type":"MultiLineString","coordinates":[
            [[138,36],[139,35]],[[139,34],[140,35]]]}"#,
        )?;
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600., 400.));
        let mut view = View {
            center: [0.; 2],
            zoom: 1.,
            orientation: Default::default(),
        };
        view.fit(rect, track.bounds);
        let output = ctx.run(Default::default(), |ctx| {
            track.paint(
                &ctx.layer_painter(egui::LayerId::background()),
                rect,
                &view,
                None,
            );
        });
        let lines = output
            .shapes
            .iter()
            .filter(|s| {
                matches!(
                    s.shape, egui::Shape::LineSegment {stroke, ..} if stroke.color == track.color
                )
            })
            .count();
        assert_eq!(lines, 2);
        Ok(())
    }

    #[test]
    fn profile_breaks_at_missing_heights_and_tracks_hover() -> Result<()> {
        let mut track = load(
            "geojson",
            r#"{"type":"LineString","coordinates":[
            [138,36,0],[139,36,10],[140,36],[141,36,10],[142,36,20]]}"#,
        )?;
        let ctx = egui::Context::default();
        // egui は前のフレームで配置した領域を使ってマウス位置を判定する。
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800., 600.),
                )),
                ..Default::default()
            },
            |ctx| {
                track.show_profile(ctx);
            },
        );
        let mut hovered = false;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800., 600.),
                )),
                events: vec![egui::Event::PointerMoved(egui::pos2(410., 510.))],
                ..Default::default()
            },
            |ctx| {
                hovered = track.show_profile(ctx).is_some();
            },
        );
        let lines=output.shapes.iter().filter(|s| matches!(&s.shape,egui::Shape::Path(path) if path.points.len()==2 && !path.closed)).count();
        assert_eq!(lines, 2);
        assert!(hovered);
        Ok(())
    }

    #[test]
    fn follow_terrain_subdivides_only_the_map_and_preserves_recorded_heights() -> Result<()> {
        let mut track = load(
            "geojson",
            r#"{"type":"MultiLineString","coordinates":[
            [[138,36,1500],[138.001,36,1520]],[[139,36,1200],[139.001,36]]]}"#,
        )?;
        assert!(!track.follow_terrain);
        let recorded = track.terrain_layers().next().unwrap().points;
        let distance = track.profile.distance;
        track.follow_terrain = true;
        let ground: Vec<_> = track.terrain_layers().collect();
        assert_eq!(ground.len(), 2);
        assert!(ground[0].points.len() > recorded.len());
        assert_eq!(ground[0].points[0].world, recorded[0].world);
        assert_eq!(ground[0].points.last().unwrap().world, recorded[1].world);
        assert!(
            ground
                .iter()
                .all(|l| l.points.iter().all(|p| p.height.is_none()))
        );
        assert_eq!(track.profile.distance, distance);
        assert_eq!(track.segments[0][0].height, Some(1500.));
        track.follow_terrain = false;
        let restored = track.terrain_layers().next().unwrap().points;
        assert!(Arc::ptr_eq(&restored, &recorded));
        assert_eq!(restored[1].height, Some(1520.));
        Ok(())
    }

    #[test]
    fn rejects_invalid_or_missing_lines() {
        assert!(load("gpx", "<gpx/>").is_err());
        assert!(
            load(
                "geojson",
                r#"{"type":"LineString","coordinates":[[139,36],[139,91]]}"#
            )
            .is_err()
        );
        assert!(
            load(
                "kml",
                "<kml><LineString><coordinates>1,2</coordinates></LineString></kml>"
            )
            .is_err()
        );
    }
}
