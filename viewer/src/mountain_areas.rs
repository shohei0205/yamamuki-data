//! 山域の輪郭と、山頂を含む山域の階層を扱う。
use crate::points::{PointKind, Points, project};
use anyhow::{Result, ensure};
use eframe::egui::{Color32, Painter, Rect, Stroke};
use serde::Deserialize;

type XY = [f64; 2];
type Polygon = Vec<Vec<XY>>;
pub const COLOR: Color32 = Color32::from_rgb(0, 133, 137);

#[derive(Deserialize)]
#[serde(tag = "type", content = "coordinates")]
enum Boundary {
    Polygon(Polygon),
    MultiPolygon(Vec<Polygon>),
}

pub struct Area {
    pub parent: Option<String>,
    pub priority: u64,
    pub bounds: [XY; 2],
    polygons: Vec<Polygon>,
    rings: Vec<Vec<XY>>,
}

impl Area {
    pub fn read(json: &str) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Source {
            parent_id: Option<String>,
            priority: u64,
            boundary: Boundary,
        }
        let source: Source = serde_json::from_str(json)?;
        let polygons = match source.boundary {
            Boundary::Polygon(p) => vec![p],
            Boundary::MultiPolygon(p) => p,
        };
        ensure!(!polygons.is_empty(), "山域の境界が空です");
        let mut bounds = [[1.0_f64; 2], [0.0_f64; 2]];
        let mut rings = Vec::new();
        for polygon in &polygons {
            ensure!(!polygon.is_empty(), "山域の外周がありません");
            for ring in polygon {
                ensure!(
                    ring.len() >= 4 && ring.first() == ring.last(),
                    "山域の境界が閉じていません"
                );
                let mut path = Vec::with_capacity(ring.len());
                for &[x, y] in ring {
                    ensure!(
                        (-180.0..=180.).contains(&x) && (-90.0..=90.).contains(&y),
                        "山域の座標が不正です"
                    );
                    let world = project(y, x);
                    for axis in 0..2 {
                        bounds[0][axis] = bounds[0][axis].min(world[axis]);
                        bounds[1][axis] = bounds[1][axis].max(world[axis]);
                    }
                    path.push(world);
                }
                rings.push(path);
            }
        }
        Ok(Self {
            parent: source.parent_id,
            priority: source.priority,
            polygons,
            rings,
            bounds,
        })
    }

    pub(crate) fn contains(&self, x: f64, y: f64) -> bool {
        let world = project(y, x);
        (0..2).all(|i| (self.bounds[0][i]..=self.bounds[1][i]).contains(&world[i]))
            && self.polygons.iter().any(|p| {
                crate::boundaries::contains(&p[0], x, y)
                    && !p[1..]
                        .iter()
                        .any(|hole| crate::boundaries::contains(hole, x, y))
            })
    }

    pub fn paint(
        &self,
        painter: &Painter,
        rect: Rect,
        view: &crate::map::View,
        projection: Option<&yamamuki_terrain_view::Projection>,
        stroke: Stroke,
        click: Option<eframe::egui::Pos2>,
    ) -> bool {
        let mut hit = false;
        for edge in self.rings.iter().flat_map(|ring| ring.windows(2)) {
            let mut draw = |line| {
                if let Some(segment) =
                    crate::coverage::clip_segment(rect.expand(stroke.width), line)
                {
                    painter.line_segment(segment, stroke);
                    if let Some(pos) = click {
                        let [a, b] = segment;
                        let delta = b - a;
                        let t = (delta.dot(pos - a) / delta.length_sq().max(f32::EPSILON))
                            .clamp(0., 1.);
                        hit |= pos.distance_sq(a + delta * t) <= 16.;
                    }
                }
            };
            if let Some(projection) = projection {
                for line in projection.boundary_segments(rect, [edge[0], edge[1]]) {
                    draw(line);
                }
            } else {
                draw([view.screen(rect, edge[0]), view.screen(rect, edge[1])]);
            }
        }
        hit
    }
}

impl Points {
    pub fn area_path(&self, index: usize) -> Vec<usize> {
        let point = self.point(index);
        let mut path = Vec::new();
        if point.area.is_some() {
            // 別のファイルに同じ ID があっても混ぜない。部分書き出しでは親がない場合もある。
            let mut current = index;
            while !path.contains(&current) {
                path.push(current);
                let Some(parent) = &self.point(current).area.as_ref().unwrap().parent else {
                    break;
                };
                let Some(&next) = self.area_indices.iter().find(|&&i| {
                    self.file_index(i) == self.file_index(index) && self.point(i).id == *parent
                }) else {
                    break;
                };
                current = next;
            }
            path.reverse();
        } else if matches!(point.kind(), PointKind::Peak) {
            let mut parent = None;
            while let Some(next) = self
                .area_indices
                .iter()
                .copied()
                .filter(|&i| {
                    let area = self.point(i).area.as_ref().unwrap();
                    self.file(i).enabled
                        && parent.is_none_or(|p| self.file_index(i) == self.file_index(p))
                        && area.parent.as_deref() == parent.map(|p| self.point(p).id.as_str())
                        && area.contains(point.longitude, point.latitude)
                })
                .min_by_key(|&i| {
                    let p = self.point(i);
                    (std::cmp::Reverse(p.area.as_ref().unwrap().priority), &p.id)
                })
            {
                if path.contains(&next) {
                    break;
                }
                path.push(next);
                parent = Some(next);
            }
        }
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn national_areas_follow_their_file_and_associate_peaks() {
        let source = include_bytes!("../../points/mountain-areas/mountain-areas.json");
        let mut points = Points::read(source.as_slice()).unwrap();
        assert_eq!(points.area_indices.len(), 218);
        let index = |points: &Points, name: &str| {
            (0..points.len())
                .find(|&i| points.point(i).name == name)
                .unwrap()
        };
        let names = |points: &Points, i| {
            points
                .area_path(i)
                .iter()
                .map(|&j| points.point(j).name.clone())
                .collect::<Vec<_>>()
        };
        for (name, tag) in [
            ("富岡アルプス", "ご当地アルプス"),
            ("屋久島", "ご当地アルプス（別名）"),
        ] {
            let area = points.point(index(&points, name));
            assert!(area.tags.as_ref().unwrap().iter().any(|t| t == tag));
        }
        for (name, parent) in [("富岡アルプス", "関東山地"), ("房州アルプス", "房総丘陵")] {
            assert_eq!(names(&points, index(&points, name)), [parent, name]);
        }
        let expected = ["北アルプス", "後立山連峰", "白馬連峰"];
        assert_eq!(names(&points, index(&points, "白馬連峰")), expected);
        assert_eq!(
            names(&points, index(&points, "高尾・陣馬")),
            ["関東山地", "高尾・陣馬"]
        );
        assert_eq!(
            names(&points, index(&points, "乗鞍岳")),
            ["北アルプス", "乗鞍岳"]
        );
        for name in ["三原山（伊豆大島）", "八丈富士", "三原山（八丈島）"] {
            assert_eq!(names(&points, index(&points, name)), ["伊豆諸島", name]);
        }
        let islands = points
            .point(index(&points, "小笠原諸島"))
            .area
            .as_ref()
            .unwrap();
        assert!(islands.polygons.len() > 1);
        assert!(points.bounds[1][1] >= islands.bounds[1][1]);
        points.append(
            Points::read(
                r#"[{"id":"s","name":"白馬岳","latitude":36.7586,"longitude":137.7586},
                    {"id":"f","name":"剣ヶ峯","latitude":35.360738,"longitude":138.727373}]"#
                    .as_bytes(),
            )
            .unwrap(),
        );
        assert_eq!(names(&points, index(&points, "剣ヶ峯")), ["富士山"]);
        let peak = index(&points, "白馬岳");
        assert_eq!(names(&points, peak), expected);
        points.files[0].enabled = false;
        assert!(points.area_path(peak).is_empty());
        points.remove_file(0);
        assert!(points.area_indices.is_empty());
        assert!(points.area_path(0).is_empty());
    }

    #[test]
    fn holes_and_invalid_rings() {
        let area = Area::read(
            r#"{"priority":1,"boundary":{"type":"Polygon","coordinates":[
            [[130,30],[134,30],[134,34],[130,34],[130,30]],
            [[131,31],[131,32],[132,32],[132,31],[131,31]]
        ]}}"#,
        )
        .unwrap();
        let ctx = eframe::egui::Context::default();
        let rect = Rect::from_min_size(eframe::egui::Pos2::ZERO, eframe::egui::vec2(800., 600.));
        let mut view = crate::map::View {
            center: [0.; 2],
            zoom: 5.,
            orientation: Default::default(),
        };
        view.fit(rect, area.bounds);
        let result = ctx.run(Default::default(), |ctx| {
            let painter = ctx.layer_painter(eframe::egui::LayerId::background());
            let click = view.screen(rect, project(31., 131.));
            assert!(area.paint(
                &painter,
                rect,
                &view,
                None,
                Stroke::new(2_f32, COLOR),
                Some(click)
            ));
        });
        assert_eq!(result.shapes.len(), 8);
        assert!(area.contains(130., 31.));
        assert!(!area.contains(131.5, 31.5));
        assert!(Area::read(r#"{"priority":1,"boundary":{"type":"Polygon","coordinates":[[[0,0],[1,1],[0,1],[1,2]]]}}"#).is_err());
    }
}
