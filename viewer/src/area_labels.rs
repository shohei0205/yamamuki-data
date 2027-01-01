//! 俯瞰地図の山域名だけを、山名と丸印が隠れない空きに置く。
use crate::{
    mountain_areas::Area,
    name_history::{Anchor, Label},
};
use eframe::egui::{Color32, Pos2, Rect, Vec2, vec2};
use std::collections::HashMap;

pub const INK: Color32 = Color32::from_rgb(0, 94, 98);

// 候補ごとに数千個の丸印を走査せず、同じ高さにあるものだけ調べる。
struct Space {
    clip: Rect,
    rows: Vec<Vec<Rect>>,
}

impl Space {
    const STEP: f32 = 32.;

    fn new(clip: Rect) -> Self {
        Self {
            clip,
            rows: vec![Vec::new(); (clip.height() / Self::STEP) as usize + 1],
        }
    }

    fn rows_for(&self, rect: Rect) -> std::ops::RangeInclusive<usize> {
        let row = |y: f32| ((y - self.clip.top()) / Self::STEP) as usize;
        row(rect.top())..=row(rect.bottom().min(self.clip.bottom())).min(self.rows.len() - 1)
    }

    fn reserve(&mut self, rect: Rect) {
        let padded = rect.expand(2.);
        if self.clip.intersects(padded) {
            for i in self.rows_for(padded) {
                self.rows[i].push(padded);
            }
        }
    }

    fn find(
        &self,
        position: Pos2,
        size: Vec2,
        previous: Option<Vec2>,
        mut inside: impl FnMut(Pos2) -> bool,
    ) -> Option<Rect> {
        // 前回の画面座標ではなく、基準点からのずれを保ってパンに追従する。
        let mut fits = |offset: Vec2| {
            let rect = Rect::from_center_size(position + offset, size);
            (self.clip.contains_rect(rect)
                && self
                    .rows_for(rect)
                    .all(|i| !self.rows[i].iter().any(|r| r.intersects(rect)))
                && inside(rect.center()))
            .then_some(rect)
        };
        if let Some(rect) = previous.and_then(&mut fits) {
            return Some(rect);
        }
        // 基準点に近い上下から試す。離れすぎると別の山域名に見えるので探索範囲を限る。
        for step in 0..4 {
            let x = size.x / 2. + 12. + 16. * step as f32;
            let y = size.y / 2. + 12. + 16. * step as f32;
            for dx in [0., x / 2., -x / 2., x, -x] {
                for dy in [-y, y] {
                    if let Some(rect) = fits(vec2(dx, dy)) {
                        return Some(rect);
                    }
                }
            }
            for dx in [x, -x] {
                if let Some(rect) = fits(vec2(dx, 0.)) {
                    return Some(rect);
                }
            }
        }
        None
    }
}

pub fn place<'a>(
    clip: Rect,
    obstacles: impl Iterator<Item = Rect>,
    previous: &[Label],
    candidates: impl Iterator<Item = (&'a Area, Label)>,
    limit: usize,
    mut world_at: impl FnMut(Anchor, Pos2) -> Option<[f64; 2]>,
) -> Vec<Label> {
    let offsets: HashMap<_, _> = previous
        .iter()
        .map(|l| (l.anchor.index, l.rect.center() - l.position))
        .collect();
    let mut space = Space::new(clip);
    for rect in obstacles {
        space.reserve(rect);
    }
    candidates
        .filter_map(|(area, mut label)| {
            label.rect = space.find(
                label.position,
                label.rect.size(),
                offsets.get(&label.anchor.index).copied(),
                |p| {
                    world_at(label.anchor, p).is_some_and(|world| {
                        let [lat, lon] = crate::points::unproject(world);
                        area.contains(lon, lat)
                    })
                },
            )?;
            space.reserve(label.rect);
            Some(label)
        })
        .take(limit)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Viewer, map,
        points::{self, Mark, Points},
    };
    use eframe::egui::{self, pos2};

    #[test]
    fn reuse_offset_until_blocked_and_keep_the_whole_label_in_view() {
        let clip = Rect::from_min_max(pos2(0., 0.), pos2(240., 160.));
        let mut space = Space::new(clip);
        let size = vec2(62., 20.);
        let center = clip.center();
        let previous = vec2(0., 38.);
        let kept = space.find(center, size, Some(previous), |_| true).unwrap();
        assert_eq!(kept.center(), center + previous);
        space.reserve(kept);
        let moved = space
            .find(center, size, Some(previous), |p| p.y < center.y)
            .unwrap();
        assert!(!moved.intersects(kept));
        assert!(moved.center().y < center.y);
        let edge = space.find(pos2(2., 4.), size, None, |_| true).unwrap();
        assert!(clip.contains_rect(edge));
        assert!(space.find(center, size, None, |_| false).is_none());
        space.reserve(clip);
        assert!(space.find(center, size, None, |_| true).is_none());
    }

    #[test]
    fn only_the_fuji_label_moves_while_both_markers_stay_at_the_summit() {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        let mut data = Points::read(
            include_bytes!("../../points/mountain-areas/mountain-areas.json").as_slice(),
        )
        .unwrap();
        data.append(
            Points::read(
                r#"[{"id":"summit","name":"剣ヶ峯","latitude":35.360738,"longitude":138.727373}]"#
                    .as_bytes(),
            )
            .unwrap(),
        );
        let index = |name: &str| {
            (0..data.len())
                .find(|&i| data.point(i).name == name)
                .unwrap()
        };
        let peak = index("剣ヶ峯");
        let area = index("富士山");
        viewer.list.reset(&data);
        viewer.points = Some(data);
        viewer.show_point_names = true;
        viewer.show_point_markers = true;
        viewer.view.zoom = 12.;
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(800., 600.));
        let world = points::project(35.360738, 138.727373);
        let frame = |viewer: &mut Viewer, time, dx: f64, indices: &[usize]| {
            viewer.view.center = [world[0] - dx / viewer.view.scale(), world[1]];
            viewer.mark_view = Some((viewer.view, rect, viewer.selected));
            viewer.marks = indices
                .iter()
                .map(|&index| Mark {
                    index,
                    world,
                    matched: true,
                })
                .collect();
            viewer.marker_mesh = None;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(rect),
                    time: Some(time),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        viewer.paint_markers(ui, ui.painter(), rect, None, false);
                    });
                },
            );
            // 山域名の移動や省略にかかわらず、両方の丸の中心は剣ヶ峯の座標に残す。
            let expected = viewer.view.screen(rect, world);
            let vertices = &viewer.marker_mesh.as_ref().unwrap().vertices;
            assert_eq!(vertices.len(), indices.len() * 4);
            for sprite in vertices.chunks_exact(4) {
                let mut bounds = Rect::NOTHING;
                for vertex in sprite {
                    bounds.extend_with(vertex.pos);
                }
                assert_eq!(bounds.center(), expected);
            }
        };
        frame(&mut viewer, 0., 0., &[peak]);
        let fixed = viewer.name_history.labels[0].rect;
        viewer.selected = Some(area);
        frame(&mut viewer, 0.1, 0., &[area, peak]);
        assert_eq!(viewer.name_history.labels[0].rect, fixed);
        let placed = viewer.name_history.areas[0].rect;
        assert!(!placed.intersects(fixed));
        assert!(!placed.contains(rect.center()));
        // 猶予中の山名と山域名が一緒にパンに追従する。
        frame(&mut viewer, 0.2, 24., &[area]);
        assert_eq!(
            viewer.name_history.labels[0].rect,
            fixed.translate(vec2(24., 0.))
        );
        assert_eq!(
            viewer.name_history.areas[0].rect,
            placed.translate(vec2(24., 0.))
        );
        // 山域が小さすぎるときも、山名は元の場所に残す。
        viewer.view.zoom = 3.;
        frame(&mut viewer, 0.3, 0., &[peak, area]);
        assert!(viewer.name_history.areas.is_empty());
        assert_eq!(viewer.name_history.labels[0].rect, fixed);
    }
}
