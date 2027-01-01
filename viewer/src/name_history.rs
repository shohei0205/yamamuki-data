//! 地形の遮蔽や名前の重なりが一瞬変わっても、読んでいた名前を残す。
use eframe::egui::{self, Pos2, Rect};
use std::collections::HashSet;
use std::sync::Arc;

const GRACE: f64 = 0.5;
pub const LIMIT: usize = 400;

#[derive(Clone, Copy)]
pub struct Anchor {
    pub index: usize,
    pub world: [f64; 2],
    pub height: f64,
}

pub struct Label {
    pub anchor: Anchor,
    pub position: Pos2,
    pub rect: Rect,
    pub galley: Arc<egui::Galley>,
    expires: Option<f64>,
}

impl Label {
    pub fn new(anchor: Anchor, position: Pos2, galley: Arc<egui::Galley>, photo: bool) -> Self {
        let size = galley.size();
        let origin = if photo {
            position - egui::vec2(size.x / 2., size.y + 14.)
        } else {
            position + egui::vec2(7., -size.y / 2.)
        };
        Self {
            anchor,
            position,
            rect: Rect::from_min_size(origin, size).expand(2.),
            galley,
            expires: None,
        }
    }
}

#[derive(Default)]
pub struct History {
    pub labels: Vec<Label>,
    // 山域名は山名の猶予判定に混ぜず、次のフレームで位置だけを引き継ぐ。
    pub areas: Vec<Label>,
}

impl History {
    pub fn clear(&mut self) {
        self.labels.clear();
        self.areas.clear();
    }

    // 通常の配置判定と猶予中の表示を分け、残した名前で自身の期限を延ばさない。
    pub fn update(
        &mut self,
        now: f64,
        mut current: Vec<Label>,
        selected: Option<usize>,
        hidden: Option<Rect>,
        mut reproject: impl FnMut(Anchor) -> Option<Label>,
    ) -> Option<f64> {
        if self.labels.is_empty()
            || self
                .labels
                .iter()
                .map(|l| l.anchor.index)
                .eq(current.iter().map(|l| l.anchor.index))
        {
            self.labels = current;
            return None;
        }
        let old: HashSet<_> = self.labels.iter().map(|l| l.anchor.index).collect();
        let shown: HashSet<_> = current.iter().map(|l| l.anchor.index).collect();
        let mut held = Vec::new();
        let mut next = None::<f64>;
        for previous in self.labels.drain(..) {
            if held.len() + usize::from(selected.is_some()) >= LIMIT {
                break;
            }
            let index = previous.anchor.index;
            if shown.contains(&index) || (hidden.is_some() && selected == Some(index)) {
                continue;
            }
            let until = previous.expires.unwrap_or(now + GRACE);
            if now >= until {
                continue;
            }
            let Some(mut label) = reproject(previous.anchor) else {
                continue;
            };
            // 選択地点と、引き続き表示できる既存の名前を優先する。
            if hidden.is_some_and(|r| r.intersects(label.rect))
                || current.iter().any(|l| {
                    l.rect.intersects(label.rect)
                        && (selected == Some(l.anchor.index) || old.contains(&l.anchor.index))
                })
                || held.iter().any(|l: &Label| l.rect.intersects(label.rect))
            {
                continue;
            }
            label.expires = Some(until);
            next = Some(next.map_or(until, |t| t.min(until)));
            held.push(label);
        }
        if !held.is_empty() {
            current.retain(|l| !held.iter().any(|h| h.rect.intersects(l.rect)));
            current.sort_by_key(|l| {
                selected != Some(l.anchor.index) && !old.contains(&l.anchor.index)
            });
            current.truncate((LIMIT - usize::from(hidden.is_some())).saturating_sub(held.len()));
            current.extend(held);
        }
        self.labels = current;
        next.map(|t| t - now)
    }
}
