use super::{Point, Track};
use crate::{map::View, points::unproject};
use eframe::egui::{self, Align2, Color32, FontId, Rect, Stroke, pos2, vec2};

pub(super) struct Profile {
    pub(super) distance: f64,
    range: Option<[f64; 2]>,
}

fn distance(a: Point, b: Point) -> f64 {
    let [lat1, lon1] = unproject(a.world).map(f64::to_radians);
    let [lat2, lon2] = unproject(b.world).map(f64::to_radians);
    let h = ((lat2 - lat1) / 2.).sin().powi(2)
        + lat1.cos() * lat2.cos() * ((lon2 - lon1) / 2.).sin().powi(2);
    2. * 6_371_000. * h.sqrt().min(1.).asin()
}

impl Profile {
    pub(super) fn measure(lines: &mut [Vec<Point>]) -> Self {
        let mut total = 0.;
        let mut range = None;
        for line in lines {
            // 区間の切れ目では直前の終点から次の始点までの距離を加えない。
            let mut previous = None;
            for point in line {
                if let Some(last) = previous {
                    total += distance(last, *point);
                }
                point.distance = total;
                previous = Some(*point);
                if let Some(z) = point.height {
                    let [lo, hi] = range.unwrap_or([z, z]);
                    range = Some([lo.min(z), hi.max(z)]);
                }
            }
        }
        Self {
            distance: total,
            range,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Cursor(Point, Color32);

impl Point {
    pub(super) fn screen(
        self,
        rect: Rect,
        view: &View,
        projection: Option<&yamamuki_terrain_view::Projection>,
    ) -> Option<egui::Pos2> {
        match projection {
            Some(projection) => projection.screen(rect, self.world, 0.),
            None => Some(view.screen(rect, self.world)),
        }
    }
}

impl Cursor {
    pub(crate) fn terrain_layer(self) -> yamamuki_terrain_view::TrackLayer {
        yamamuki_terrain_view::TrackLayer {
            points: std::sync::Arc::from([self.0.terrain_point()]),
            color: self.1,
        }
    }

    pub(crate) fn paint(
        self,
        painter: &egui::Painter,
        rect: Rect,
        view: &View,
        projection: Option<&yamamuki_terrain_view::Projection>,
    ) {
        if let Some(pos) = self.0.screen(rect, view, projection) {
            painter.circle(pos, 6., self.1, Stroke::new(2_f32, Color32::WHITE));
        }
    }
}

impl Track {
    pub(crate) fn show_profile(&mut self, ctx: &egui::Context) -> Option<Cursor> {
        egui::TopBottomPanel::bottom("gps-profile")
            .resizable(true)
            .default_height(190.)
            .min_height(112.)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui.small_button("閉じる").clicked() {
                        self.profile_open = false;
                    }
                    ui.strong("標高グラフ");
                    ui.label(format!("{:.2} km", self.profile.distance / 1000.));
                    ui.add(
                        egui::Label::new(
                            self.path.file_name().unwrap_or_default().to_string_lossy(),
                        )
                        .truncate(),
                    );
                });
                let Some([lo, hi]) = self.profile.range else {
                    ui.label("この軌跡には標高の記録がありません。");
                    return None;
                };
                let (response, painter) =
                    ui.allocate_painter(ui.available_size(), egui::Sense::hover());
                let rect = Rect::from_min_max(
                    response.rect.min + vec2(65., 10.),
                    response.rect.max - vec2(38., 24.),
                );
                if rect.width() < 50. || rect.height() < 24. {
                    return None;
                }
                let x = |d: f64| {
                    rect.left() + rect.width() * (d / self.profile.distance.max(0.001)) as f32
                };
                let y = |h: f64| {
                    rect.center().y
                        - rect.height() * ((h - (lo + hi) * 0.5) / (hi - lo).max(1.)) as f32
                };
                let label = |p, align, text: String| {
                    painter.text(
                        p,
                        align,
                        text,
                        FontId::proportional(12.),
                        ui.visuals().text_color(),
                    );
                };
                let grid = ui.visuals().widgets.noninteractive.bg_stroke;
                let ticks = if hi - lo < 1. {
                    1
                } else if rect.height() < 65. {
                    2
                } else {
                    3
                };
                for i in 0..ticks {
                    let z = lo + (hi - lo) * f64::from(i) / f64::from((ticks - 1).max(1));
                    painter.hline(rect.x_range(), y(z), grid);
                    label(
                        pos2(rect.left() - 6., y(z)),
                        Align2::RIGHT_CENTER,
                        format!("{z:.1} m"),
                    );
                }
                let steps = (rect.width() / 100.).clamp(1., 6.) as usize;
                for i in 0..=steps {
                    let d = self.profile.distance * i as f64 / steps as f64;
                    let text = if self.profile.distance < 1000. {
                        format!("{d:.0} m")
                    } else {
                        format!("{:.2} km", d / 1000.)
                    };
                    painter.vline(x(d), rect.y_range(), grid);
                    label(pos2(x(d), rect.bottom() + 5.), Align2::CENTER_TOP, text);
                    if self.profile.distance == 0. {
                        break;
                    }
                }
                let mouse = response.hover_pos().filter(|p| rect.contains(*p));
                let mut nearest = None;
                let mut best = f32::INFINITY;
                for line in &self.segments {
                    for run in line
                        .split(|p| p.height.is_none())
                        .filter(|run| !run.is_empty())
                    {
                        let positions: Vec<_> = run
                            .iter()
                            .map(|p| pos2(x(p.distance), y(p.height.unwrap())))
                            .collect();
                        if positions.len() == 1 {
                            painter.circle_filled(positions[0], 2.5, self.color);
                        } else {
                            painter
                                .add(egui::Shape::line(positions, Stroke::new(2_f32, self.color)));
                        }
                    }
                    if let Some(mouse) = mouse {
                        for p in line {
                            let dx = (mouse.x - x(p.distance)).abs();
                            if dx < best {
                                best = dx;
                                nearest = Some(*p);
                            }
                        }
                    }
                }
                let p = nearest?;
                let px = x(p.distance);
                painter.vline(px, rect.y_range(), Stroke::new(1_f32, self.color));
                let height = if let Some(z) = p.height {
                    painter.circle(
                        pos2(px, y(z)),
                        4.,
                        self.color,
                        Stroke::new(1_f32, Color32::WHITE),
                    );
                    format!("{z:.1} m")
                } else {
                    "標高の記録なし".to_owned()
                };
                response.on_hover_text_at_pointer(format!("{:.0} m 地点　{height}", p.distance));
                // グラフとツールチップには記録値を残し、地図の丸印だけを軌跡と同じ高さにする。
                let mut marker = p;
                if self.follow_terrain {
                    marker.height = None;
                }
                Some(Cursor(marker, self.color))
            })
            .inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gps::point;

    #[test]
    fn skips_gaps_and_counts_distance_through_missing_heights() {
        let mut segments = vec![
            vec![
                point(0., 0., Some(0.)).unwrap(),
                point(1., 0., None).unwrap(),
                point(2., 0., Some(30.)).unwrap(),
            ],
            vec![
                point(90., 0., Some(-2.)).unwrap(),
                point(91., 0., Some(2.)).unwrap(),
            ],
        ];
        let profile = Profile::measure(&mut segments);
        assert_eq!(profile.range, Some([-2., 30.]));
        assert_eq!(segments[1][0].distance, segments[0][2].distance);
        assert!((profile.distance - 333_585.).abs() < 1.);
    }

    #[test]
    fn distinguishes_missing_heights_from_sea_level() {
        let mut lines = vec![vec![point(139., 35., None).unwrap(); 2]];
        assert_eq!(Profile::measure(&mut lines).range, None);
        lines[0][1].height = Some(0.);
        let profile = Profile::measure(&mut lines);
        assert_eq!(profile.range, Some([0., 0.]));
        assert_eq!(profile.distance, 0.);
    }
}
