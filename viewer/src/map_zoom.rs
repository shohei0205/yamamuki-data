//! 俯瞰地図のズームと、中央の水平距離を示す縮尺。
use crate::{appearance, map::View, points};
use eframe::egui::{self, Align2, FontId, Rect, Stroke, pos2, vec2};

const WIDTHS_KM: [u16; 5] = [1000, 200, 50, 10, 1];

// 地形カメラと同じ Web メルカトルの基準。画面上の長さは egui の論理単位で扱う。
fn circumference(view: &View) -> f64 {
    let latitude = points::unproject(view.center)[0].to_radians();
    40_075_016.685_578_49 * latitude.cos()
}

fn zoom_for_width(view: &View, width: f32, km: u16) -> f64 {
    (circumference(view) * f64::from(width)
        / (crate::map::TILE_SIZE as f64 * f64::from(km) * 1000.))
        .log2()
        .max(crate::map::MIN_ZOOM)
}

fn scale(view: &View, width: f32) -> Option<(f32, String)> {
    let meters = circumference(view) / view.scale();
    let limit = meters * f64::from(width);
    if !limit.is_finite() || limit <= 0. {
        return None;
    }
    let base = 10f64.powf(limit.log10().floor());
    let distance = [5., 2., 1.]
        .into_iter()
        .map(|n| n * base)
        .find(|&d| d <= limit)?;
    let label = if distance >= 1000. {
        format!("{:.0} km", distance / 1000.)
    } else if distance >= 1. {
        format!("{distance:.0} m")
    } else {
        format!("{} cm", distance * 100.)
    };
    Some(((distance / meters) as f32, label))
}

pub fn show(ui: &egui::Ui, rect: Rect, view: &mut View, zoom: &str) -> Option<Rect> {
    let width = (rect.width() - 20.).min(346.);
    if width < 144. || rect.height() < 170. {
        return None;
    }
    let columns = if width >= 344. {
        5
    } else if width >= 212. {
        3
    } else {
        2
    };
    let rows = WIDTHS_KM.len().div_ceil(columns);
    let size = vec2(width, 63. + 28. * rows as f32);
    let anchor = rect.right_bottom() - vec2(10., 10.);
    let area = egui::Area::new(ui.id().with("map-zoom"))
        .order(egui::Order::Foreground)
        .movable(false)
        .pivot(Align2::RIGHT_BOTTOM)
        .fixed_pos(anchor)
        .default_size(size)
        .show(ui.ctx(), |ui| {
            let (panel, _) = ui.allocate_exact_size(size, egui::Sense::hover());
            let painter = ui.painter().with_clip_rect(panel);
            painter.rect_filled(panel, 7., appearance::PAPER);
            painter.rect_stroke(
                panel,
                7.,
                Stroke::new(1_f32, appearance::LINE),
                egui::StrokeKind::Inside,
            );
            let span = circumference(view) * f64::from(rect.width()) / view.scale();
            let distance = if span >= 10_000. {
                format!("{:.0} km", span / 1000.)
            } else if span >= 1000. {
                format!("{:.1} km", span / 1000.)
            } else {
                format!("{span:.0} m")
            };
            painter.text(
                panel.center_top() + vec2(0., 5.),
                Align2::CENTER_TOP,
                format!("地図の横幅  約 {distance}"),
                FontId::proportional(12.),
                appearance::MUTED,
            );
            for (i, km) in WIDTHS_KM.into_iter().enumerate() {
                let target = zoom_for_width(view, rect.width(), km);
                let row_len = columns.min(WIDTHS_KM.len() - (i / columns) * columns);
                let step = (width - 8.) / row_len as f32;
                let pos = panel.left_top()
                    + vec2(
                        6. + step * (i % columns) as f32,
                        26. + 28. * (i / columns) as f32,
                    );
                let button = egui::Button::new(format!("{km} km"))
                    .wrap_mode(egui::TextWrapMode::Extend)
                    .selected((view.zoom - target).abs() < 0.001);
                if ui
                    .put(Rect::from_min_size(pos, vec2(step - 4., 24.)), button)
                    .on_hover_text(format!("中心と向きを保って地図の横幅を約 {km} km にします"))
                    .clicked()
                {
                    view.zoom = target;
                    ui.ctx().request_repaint();
                }
            }
            let bottom = panel.bottom() - 7.;
            if let Some((length, label)) = scale(view, width - 24.) {
                let left = panel.center().x - length / 2.;
                let stroke = Stroke::new(1.6_f32, appearance::INK);
                painter.text(
                    pos2(panel.center().x, bottom - 8.),
                    Align2::CENTER_BOTTOM,
                    label,
                    FontId::proportional(12.),
                    appearance::INK,
                );
                painter.line_segment([pos2(left, bottom), pos2(left + length, bottom)], stroke);
                for (fraction, tick) in [(0., 6.), (0.5, 3.), (1., 6.)] {
                    let x = left + length * fraction;
                    painter.line_segment([pos2(x, bottom), pos2(x, bottom - tick)], stroke);
                }
            }
            ui.interact(
                Rect::from_min_max(pos2(panel.left(), bottom - 27.), panel.right_bottom()),
                ui.id().with("scale"),
                egui::Sense::hover(),
            )
            .on_hover_text(format!(
                "地図中央の水平方向の縮尺です。地形の起伏による距離の変化は含みません。\n{zoom}"
            ));
        });
    Some(area.response.rect)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_and_scale_fit_a_narrow_map() {
        let ctx = egui::Context::default();
        let mut view = View {
            center: [0.5; 2],
            zoom: 17.,
            orientation: Default::default(),
        };
        let rect = Rect::from_min_size(pos2(20., 20.), vec2(178., 360.));
        for pass in 0..3 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let panel = show(ui, rect, &mut view, "ズーム 17.0 / タイル 16").unwrap();
                    if pass > 0 {
                        assert!(rect.contains_rect(panel));
                    }
                });
            });
            if pass == 2 {
                let labels: Vec<_> = output
                    .shapes
                    .iter()
                    .filter_map(|shape| {
                        if let egui::Shape::Text(t) = &shape.shape {
                            assert!(rect.contains_rect(t.visual_bounding_rect()));
                            Some(t.galley.text())
                        } else {
                            None
                        }
                    })
                    .collect();
                for name in ["1000 km", "200 km", "50 km", "10 km", "1 km"] {
                    assert!(labels.contains(&name), "{labels:?}");
                }
                assert!(!labels.iter().any(|s| s.starts_with('Z') || *s == "詳細"));
                assert!(labels.iter().any(|s| s.ends_with(" m")));
            }
        }
    }

    #[test]
    fn preset_matches_horizontal_distance_at_different_latitudes_and_sizes() {
        for latitude in [0., 35., 60.] {
            for width in [280., 960., 1600.] {
                let mut view = View {
                    center: points::project(latitude, 135.),
                    zoom: 5.,
                    orientation: Default::default(),
                };
                for km in WIDTHS_KM {
                    view.zoom = zoom_for_width(&view, width, km);
                    let span = circumference(&view) * f64::from(width) / view.scale();
                    assert!((span - f64::from(km) * 1000.).abs() < 0.001);
                }
            }
        }
    }

    #[test]
    fn scale_tracks_latitude_and_zoom_in_logical_units() {
        let mut view = View {
            center: points::project(0., 0.),
            zoom: 10.,
            orientation: Default::default(),
        };
        let (width, label) = scale(&view, 140.).unwrap();
        assert_eq!(label, "20 km");
        assert!((width - 130.83).abs() < 0.1);
        view.center = points::project(60., 0.);
        let (half, label) = scale(&view, 140.).unwrap();
        assert_eq!(label, "10 km");
        assert!((half - width).abs() < 0.01);
        view.zoom = 17.;
        let (width, label) = scale(&view, 140.).unwrap();
        assert_eq!(label, "50 m");
        assert!((width - 83.73).abs() < 0.1);
        assert!(scale(&view, 0.).is_none());
    }
}
