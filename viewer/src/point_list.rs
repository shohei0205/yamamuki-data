use crate::{
    appearance,
    boundaries::Location,
    points::{PROVENANCE_FIELDS, Point, Points},
};
use eframe::egui;
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Sort {
    #[default]
    Source,
    Name,
    Elevation,
    Location,
    Coordinates,
    Reading,
    Aliases,
    Tags,
    Svg,
    Id,
}

#[derive(Default)]
pub struct PointList {
    tabs: Vec<Tab>,
    active: usize,
    scroll_to_tab: bool,
    prefix: Vec<usize>,
    locations: Option<Vec<Location>>,
    pub filter_revision: u64,
}

#[derive(Default)]
struct Tab {
    path: std::path::PathBuf,
    indices: Vec<usize>,
    query: String,
    tags: BTreeSet<String>,
    tag_counts: Vec<(String, usize)>,
    provenance_filters: [BTreeSet<String>; 3],
    provenance_counts: [BTreeMap<String, usize>; 3],
    sort: Sort,
    descending: bool,
    rows: Vec<usize>,
    reveal: Option<usize>,
    reset_scroll: bool,
}

impl PointList {
    pub fn reset(&mut self, points: &Points) {
        *self = Self::default();
        self.update_files(points);
    }

    pub fn update_files(&mut self, points: &Points) {
        self.locations = None;
        let active = self.tabs.get(self.active).map(|tab| tab.path.clone());
        let mut old = std::mem::take(&mut self.tabs);
        for file in &points.files {
            let mut tab = old.iter().position(|t| t.path == file.path)
                .map(|i| old.swap_remove(i)).unwrap_or_default();
            tab.path = file.path.clone();
            tab.indices.clear();
            tab.reveal = None;
            self.tabs.push(tab);
        }
        self.active = active.and_then(|path| self.tabs.iter().position(|t| t.path == path))
            .unwrap_or_else(|| self.active.min(self.tabs.len() - 1));
        self.scroll_to_tab = true;
        for index in 0..points.len() {
            self.tabs[points.file_index(index)].indices.push(index);
        }
        for tab in &mut self.tabs {
            tab.update_files(points);
        }
        self.update_matches(points);
    }

    // 地図では全ファイルを重ねる。絞り込み結果だけを地点の空間索引順にまとめる。
    fn update_matches(&mut self, points: &Points) {
        self.filter_revision += 1;
        self.prefix.clear();
        if self.visible_count() == points.len() {
            return;
        }
        self.prefix.resize(points.len() + 1, 0);
        for &index in self.tabs.iter().flat_map(|tab| &tab.rows) {
            self.prefix[index + 1] = 1;
        }
        for i in 1..self.prefix.len() {
            self.prefix[i] += self.prefix[i - 1];
        }
    }

    pub fn set_locations(&mut self, points: &Points, locations: Vec<Location>) {
        self.locations = Some(locations);
        for tab in &mut self.tabs {
            if tab.sort == Sort::Location {
                tab.sort_rows(points, self.locations.as_deref());
            }
        }
    }

    pub fn location_label(&self, index: usize) -> &str {
        location_label(self.locations.as_deref(), index)
    }

    pub fn matches(&self, index: usize) -> bool {
        self.prefix.is_empty() || self.prefix[index + 1] > self.prefix[index]
    }

    pub fn visible_count(&self) -> usize {
        self.tabs.iter().map(|tab| tab.rows.len()).sum()
    }

    pub fn prefix(&self) -> &[usize] {
        &self.prefix
    }

    pub fn clear_filter_to_reveal(&mut self, points: &Points, index: usize) -> bool {
        if self.matches(index) {
            return false;
        }
        let tab = &mut self.tabs[points.file_index(index)];
        tab.query.clear();
        tab.tags.clear();
        tab.provenance_filters.iter_mut().for_each(BTreeSet::clear);
        tab.rebuild(points, self.locations.as_deref());
        self.update_matches(points);
        true
    }

    pub fn active_tab(&self) -> usize {
        self.active
    }

    pub fn select_tab(&mut self, index: usize) {
        self.active = index.min(self.tabs.len().saturating_sub(1));
        self.scroll_to_tab = true;
    }

    pub fn reveal(&mut self, points: &Points, index: usize) {
        self.select_tab(points.file_index(index));
        self.tabs[self.active].reveal = Some(index);
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        points: &Points,
        selected: Option<usize>,
    ) -> (Option<usize>, bool) {
        ui.heading(egui::RichText::new("地点一覧").strong());
        if self.tabs.len() > 1 {
            let scroll = std::mem::take(&mut self.scroll_to_tab);
            egui::ScrollArea::horizontal().id_salt("地点ファイルのタブ").show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (i, tab) in self.tabs.iter().enumerate() {
                        let name = tab.path.file_name().unwrap_or_default().to_string_lossy();
                        let label = if name.is_empty() {
                            format!("地点 {}", i + 1)
                        } else {
                            name.into_owned()
                        };
                        let response = ui.selectable_label(i == self.active, label)
                            .on_hover_text(tab.path.display().to_string());
                        if response.clicked() {
                            self.active = i;
                        }
                        if scroll && i == self.active {
                            response.scroll_to_me(None);
                        }
                    }
                });
            });
        }
        let tab = &mut self.tabs[self.active];
        let locations = self.locations.as_deref();
        let result = if points.files.len() == 1 {
            tab.show(ui, points, selected, locations)
        } else {
            let id = egui::Id::new(&tab.path);
            ui.push_id(id, |ui| tab.show(ui, points, selected, locations)).inner
        };
        if result.1 {
            self.update_matches(points);
        }
        result
    }
}

fn location_label(locations: Option<&[Location]>, index: usize) -> &str {
    let Some(locations) = locations else { return "未判定" };
    locations.get(index).filter(|location| !location.label.is_empty())
        .map_or("不明", |location| &location.label)
}

impl Tab {
    fn update_files(&mut self, points: &Points) {
        self.provenance_counts = Default::default();
        let mut counts = BTreeMap::new();
        for &index in &self.indices {
            let point = points.point(index);
            for ((key, _), counts) in PROVENANCE_FIELDS
                .into_iter()
                .zip(&mut self.provenance_counts)
            {
                for code in point.provenance_codes(key) {
                    *counts.entry(code.into()).or_insert(0) += 1;
                }
            }
            for tag in point.tags.as_deref().unwrap_or_default() {
                *counts.entry(tag.clone()).or_insert(0) += 1;
            }
        }
        self.tags.retain(|tag| counts.contains_key(tag));
        for (filter, counts) in self.provenance_filters.iter_mut().zip(&self.provenance_counts) {
            filter.retain(|code| counts.contains_key(code));
        }
        self.tag_counts = counts.into_iter().collect();
        self.rebuild(points, None);
    }

    fn rebuild(&mut self, points: &Points, locations: Option<&[Location]>) {
        let query = self.query.to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        self.rows.clear();
        for &index in &self.indices {
            let point = points.point(index);
            let tags = point.tags.as_deref().unwrap_or_default();
            if (self.tags.is_empty() || tags.iter().any(|tag| self.tags.contains(tag)))
                && PROVENANCE_FIELDS
                    .into_iter()
                    .zip(&self.provenance_filters)
                    .all(|((key, _), selected)| {
                        selected.is_empty()
                            || point
                                .provenance_codes(key)
                                .any(|code| selected.contains(code))
                    })
                && matches_terms(point, &terms)
            {
                self.rows.push(index);
            }
        }
        self.sort_rows(points, locations);
        self.reset_scroll = true;
    }

    fn sort_rows(&mut self, points: &Points, locations: Option<&[Location]>) {
        let location = |i| {
            locations
                .and_then(|locations| locations.get(i))
                .filter(|location: &&Location| !location.label.is_empty())
        };
        self.rows.sort_unstable_by(|&i, &j| {
            let (a, b) = (points.point(i), points.point(j));
            let text = |a: String, b: String| {
                compare_optional(
                    (!a.is_empty()).then_some(a),
                    (!b.is_empty()).then_some(b),
                    self.descending,
                )
            };
            let order = match self.sort {
                Sort::Source => return points.source_index(i).cmp(&points.source_index(j)),
                Sort::Location => {
                    return compare_optional(location(i), location(j), self.descending)
                        .then_with(|| i.cmp(&j));
                }
                Sort::Coordinates => a
                    .latitude
                    .total_cmp(&b.latitude)
                    .then_with(|| a.longitude.total_cmp(&b.longitude)),
                Sort::Reading => return text(reading(a), reading(b)).then_with(|| i.cmp(&j)),
                Sort::Aliases => return text(aliases(a), aliases(b)).then_with(|| i.cmp(&j)),
                Sort::Tags => return text(tags(a), tags(b)).then_with(|| i.cmp(&j)),
                Sort::Svg => a.graphic.is_some().cmp(&b.graphic.is_some()),
                Sort::Id => a.id.cmp(&b.id),
                Sort::Name => a.name.cmp(&b.name),
                Sort::Elevation => match (list_elevation(a), list_elevation(b)) {
                    (Some(a), Some(b)) => a.total_cmp(&b),
                    (Some(_), None) => return Ordering::Less,
                    (None, Some(_)) => return Ordering::Greater,
                    _ => Ordering::Equal,
                },
            };
            let order = if self.descending {
                order.reverse()
            } else {
                order
            };
            order.then_with(|| a.id.cmp(&b.id)).then_with(|| i.cmp(&j))
        });
    }

    fn show(
        &mut self,
        ui: &mut egui::Ui,
        points: &Points,
        selected: Option<usize>,
        locations: Option<&[Location]>,
    ) -> (Option<usize>, bool) {
        let edit = ui.add(
            egui::TextEdit::singleline(&mut self.query)
                .hint_text("地点名・読み・別名・IDで検索")
                .margin(egui::Margin::symmetric(10, 7))
                .desired_width(f32::INFINITY),
        );
        let mut changed = edit.changed();
        ui.horizontal_wrapped(|ui| {
            ui.menu_button("タグ", |ui| {
                if ui.button("すべて").clicked() && !self.tags.is_empty() {
                    self.tags.clear();
                    changed = true;
                }
                egui::ScrollArea::vertical()
                    .max_height(320.)
                    .show(ui, |ui| {
                        for (tag, count) in &self.tag_counts {
                            let mut checked = self.tags.contains(tag);
                            if ui
                                .checkbox(&mut checked, format!("{tag} ({count})"))
                                .changed()
                            {
                                if checked {
                                    self.tags.insert(tag.clone());
                                } else {
                                    self.tags.remove(tag);
                                }
                                changed = true;
                            }
                        }
                    });
            });
            for (i, (_, label)) in PROVENANCE_FIELDS.into_iter().enumerate() {
                ui.menu_button(label, |ui| {
                    let selected = &mut self.provenance_filters[i];
                    if ui.button("すべて").clicked() && !selected.is_empty() {
                        selected.clear();
                        changed = true;
                    }
                    egui::ScrollArea::vertical()
                        .max_height(320.)
                        .show(ui, |ui| {
                            for (code, count) in &self.provenance_counts[i] {
                                let mut checked = selected.contains(code);
                                let name = if code == "unknown" {
                                    "出典情報なし"
                                } else {
                                    code
                                };
                                if ui
                                    .checkbox(&mut checked, format!("{name} ({count})"))
                                    .changed()
                                {
                                    if checked {
                                        selected.insert(code.clone());
                                    } else {
                                        selected.remove(code);
                                    }
                                    changed = true;
                                }
                            }
                        });
                });
            }
            if ui
                .add_enabled(
                    !self.query.is_empty()
                        || !self.tags.is_empty()
                        || self
                            .provenance_filters
                            .iter()
                            .any(|selected| !selected.is_empty()),
                    egui::Button::new("絞り込みを解除"),
                )
                .clicked()
            {
                self.query.clear();
                self.tags.clear();
                self.provenance_filters.iter_mut().for_each(BTreeSet::clear);
                changed = true;
            }
        });
        if changed {
            self.rebuild(points, locations);
        }
        appearance::badge(ui, format!("{} / {} 地点", self.rows.len(), self.indices.len()));
        ui.separator();
        let id = ui.id().with("地点一覧のキーボード");
        ui.interact(
            ui.available_rect_before_wrap(),
            id,
            egui::Sense::focusable_noninteractive(),
        );
        let mut next = None;
        if ui.memory(|memory| memory.has_focus(id)) {
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    id,
                    egui::EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    },
                );
            });
            let movement = ui.input_mut(|input| {
                if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                    Some(1_isize)
                } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                    Some(-1_isize)
                } else {
                    None
                }
            });
            if let Some(movement) = movement
                && !self.rows.is_empty()
            {
                let row = selected
                    .and_then(|index| self.rows.iter().position(|&i| i == index))
                    .map_or(0, |row| {
                        row.saturating_add_signed(movement).min(self.rows.len() - 1)
                    });
                next = Some(self.rows[row]);
                self.reveal = next;
            }
        }
        let reveal = self
            .reveal
            .take()
            .and_then(|i| self.rows.iter().position(|&row| row == i));
        let mut sort_clicked = None;
        let reset_scroll = std::mem::take(&mut self.reset_scroll);
        egui::ScrollArea::horizontal()
            .id_salt("地点の列")
            .show(ui, |ui| {
                let mut table = egui_extras::TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .sense(egui::Sense::click())
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
                for width in [54., 150., 90., 145., 145., 115., 130., 120., 55., 125.] {
                    table = table.column(egui_extras::Column::initial(width).clip(true));
                }
                if reset_scroll {
                    table = table.vertical_scroll_offset(0.);
                }
                if let Some(row) = reveal {
                    table = table.animate_scrolling(false).scroll_to_row(row, None);
                }
                table
                    .header(28., |mut header| {
                        for (title, sort) in COLUMNS {
                            header.col(|ui| {
                                if let Some(sort) = sort {
                                    let suffix = if self.sort != sort {
                                        ""
                                    } else if self.descending {
                                        " ▼"
                                    } else {
                                        " ▲"
                                    };
                                    let enabled =
                                        sort != Sort::Location || locations.is_some();
                                    if ui
                                        .add_enabled(
                                            enabled,
                                            egui::Button::new(format!("{title}{suffix}"))
                                                .truncate(),
                                        )
                                        .clicked()
                                    {
                                        sort_clicked = Some(sort);
                                    }
                                } else {
                                    ui.label(title);
                                }
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(28., self.rows.len(), |mut row| {
                            let number = row.index();
                            let index = self.rows[number];
                            row.set_selected(next.or(selected) == Some(index));
                            row.col(|ui| {
                                ui.add(egui::Label::new((number + 1).to_string()).selectable(false));
                            });
                            point_cells(&mut row, points.point(index), location_label(locations, index));
                            if row.response().clicked() {
                                next = Some(index);
                                row.response()
                                    .ctx
                                    .memory_mut(|memory| memory.request_focus(id));
                                row.response().ctx.request_repaint();
                            }
                        })
                    });
            });
        if let Some(sort) = sort_clicked {
            self.descending = if self.sort == sort {
                !self.descending
            } else {
                sort == Sort::Elevation
            };
            self.sort = sort;
            self.sort_rows(points, locations);
            ui.ctx().request_repaint();
        }
        (next, changed)
    }
}

const COLUMNS: [(&str, Option<Sort>); 10] = [
    ("番号", None),
    ("地点名", Some(Sort::Name)),
    ("標高 (m)", Some(Sort::Elevation)),
    ("所在地（参考）", Some(Sort::Location)),
    ("緯度・経度", Some(Sort::Coordinates)),
    ("よみがな", Some(Sort::Reading)),
    ("別名", Some(Sort::Aliases)),
    ("タグ", Some(Sort::Tags)),
    ("SVG", Some(Sort::Svg)),
    ("ID", Some(Sort::Id)),
];

fn compare_optional<T: Ord>(a: Option<T>, b: Option<T>, descending: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => {
            if descending {
                b.cmp(&a)
            } else {
                a.cmp(&b)
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

pub fn reading(point: &Point) -> String {
    point
        .name_reading
        .as_ref()
        .map_or_else(String::new, |r| r.display().into_owned())
}
pub fn aliases(point: &Point) -> String {
    point
        .aliases
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|a| {
            a.reading().map_or_else(
                || a.name().to_owned(),
                |r| format!("{}（{}）", a.name(), r.display()),
            )
        })
        .collect::<Vec<_>>()
        .join("、")
}
pub fn tags(point: &Point) -> String {
    point.tags.as_deref().unwrap_or_default().join("、")
}

pub(crate) fn list_elevation(point: &Point) -> Option<f64> {
    point.landmark().map(|building| building.summit()).or(point.elevation_m)
}

pub fn point_cells(row: &mut egui_extras::TableRow<'_, '_>, point: &Point, location: &str) {
    let values = [
        point.name.clone(),
        list_elevation(point).map_or(String::new(), |v| v.to_string()),
        location.into(),
        format!("{:.6}, {:.6}", point.latitude, point.longitude),
        reading(point),
        aliases(point),
        tags(point),
        if point.graphic.is_some() {
            "あり".into()
        } else {
            String::new()
        },
    ];
    // 文字の選択がクリックを受け取ると、地点名の上で行を選べなくなる。
    for text in values {
        row.col(|ui| {
            ui.add(egui::Label::new(text).truncate().selectable(false));
        });
    }
    row.col(|ui| {
        if let Some(osm) = point.osm_id.as_ref().and_then(|v| v.as_u64()) {
            ui.hyperlink_to(
                osm.to_string(),
                format!("https://www.openstreetmap.org/node/{osm}"),
            );
        } else {
            ui.add(egui::Label::new(&point.id).truncate().selectable(false));
        }
    });
}
fn matches_terms(point: &Point, terms: &[&str]) -> bool {
    if terms.is_empty() {
        return true;
    }
    let mut fields = vec![point.name.to_lowercase(), point.id.to_lowercase()];
    if let Some(reading) = &point.name_reading {
        fields.extend(reading.readings().iter().map(|text| text.to_lowercase()));
    }
    for alias in point.aliases.as_deref().unwrap_or_default() {
        fields.push(alias.name().to_lowercase());
        if let Some(reading) = alias.reading() {
            fields.extend(reading.readings().iter().map(|text| text.to_lowercase()));
        }
    }
    terms
        .iter()
        .all(|term| fields.iter().any(|field| field.contains(term)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &str = r#"{"schemaFormat":"yamamuki-points","schemaVersion":6,"points":[
        {"id":"gsi:1","name":"白馬岳","nameReading":["しろうまだけ","はくばだけ"],"latitude":36.75,"longitude":137.75,"elevationM":2932,"tags":["日本百名山","山岳標高"]},
        {"id":"gsi:2","name":"富士山","provenance":{"dataSource":"osm","classification":"natural=peak;natural=volcano"},"aliases":[{"name":"富岳","nameReading":"ふがく"}],"latitude":35.36,"longitude":138.73,"elevationM":3776,"tags":["日本百名山"]},
        {"id":"gsi:3","name":"地点A","latitude":36.0,"longitude":138.0,"elevationM":null,"tags":["注記"]}
    ]}"#;

    #[test]
    fn file_tabs_show_only_their_rows_and_keep_filters_on_the_map() {
        let mut points = Points::read(DATA.as_bytes()).unwrap();
        points.files[0].path = "peaks.json".into();
        let mut towers = Points::read(&include_bytes!("../../points/landmarks/landmarks.json")[..]).unwrap();
        towers.files[0].path = "landmarks.json".into();
        points.append(towers);
        let mut list = PointList::default();
        list.reset(&points);
        list.tabs[0].query = "富士".into();
        list.tabs[0].sort = Sort::Elevation;
        list.tabs[0].rebuild(&points, None);
        list.update_matches(&points);
        assert_eq!(list.visible_count(), 4);
        assert!(points.landmark_indices.iter().all(|&i| list.matches(i)));

        let ctx = egui::Context::default();
        crate::install_japanese_font(&ctx);
        let mut frame = |events| {
            ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(510., 720.))),
                events,
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    assert_eq!(list.show(ui, &points, None), (None, false));
                });
            })
        };
        let position = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().find_map(|shape| {
                let egui::Shape::Text(text) = &shape.shape else { return None };
                (text.galley.text() == label).then(|| text.visual_bounding_rect().center())
            })
        };
        frame(Vec::new());
        let output = frame(Vec::new());
        assert!(position(&output, "富士山").is_some());
        assert!(position(&output, "東京スカイツリー").is_none());
        let pos = position(&output, "landmarks.json").unwrap();
        frame(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(vec![egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            }]);
        }
        let output = frame(Vec::new());
        assert!(position(&output, "東京スカイツリー").is_some());
        assert!(position(&output, "富士山").is_none());
        assert_eq!(list.active_tab(), 1);
        assert_eq!(list.visible_count(), 4);
        list.reveal(&points, points.index_of_source(1).unwrap());
        assert_eq!(list.active_tab(), 0);
        assert_eq!(list.tabs[0].query, "富士");
        assert!(list.tabs[0].sort == Sort::Elevation);
        list.select_tab(1);
        points.remove_file(0);
        list.update_files(&points);
        assert_eq!(list.active_tab(), 0);
        assert_eq!(list.tabs[0].rows.len(), 3);
        assert_eq!(list.visible_count(), 3);
    }

    #[test]
    fn initial_rows_follow_json_order() {
        let points = Points::read(DATA.as_bytes()).unwrap();
        let mut list = PointList::default();
        list.reset(&points);
        let ids: Vec<_> = list.tabs[0]
            .rows
            .iter()
            .map(|&i| points.point(i).id.as_str())
            .collect();
        assert_eq!(ids, ["gsi:1", "gsi:2", "gsi:3"]);
    }

    #[test]
    fn clicking_landmark_names_selects_rows_with_or_without_peaks() {
        let input = include_bytes!("../../points/landmarks/landmarks.json");
        for mixed in [false, true] {
            let mut points = Points::read(&input[..]).unwrap();
            if mixed {
                points.append(Points::read(DATA.as_bytes()).unwrap());
            }
            let ctx = egui::Context::default();
            crate::install_japanese_font(&ctx);
            let mut list = PointList::default();
            list.reset(&points);
            let mut selected = None;
            let mut frame = |events| {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO, egui::vec2(510., 720.),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            let (next, _) = list.show(ui, &points, selected);
                            selected = next.or(selected);
                        });
                    },
                );
                (output, selected)
            };
            frame(Vec::new());
            for name in ["東京スカイツリー", "あべのハルカス", "横浜ランドマークタワー"] {
                let (output, _) = frame(Vec::new());
                let pos = output.shapes.iter().find_map(|shape| {
                    let egui::Shape::Text(text) = &shape.shape else { return None };
                    (text.galley.text() == name)
                        .then(|| text.visual_bounding_rect().intersect(shape.clip_rect).center())
                }).expect("地点名の表示位置");
                frame(vec![egui::Event::PointerMoved(pos)]);
                let button = |pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                frame(vec![button(true)]);
                let (_, index) = frame(vec![button(false)]);
                assert_eq!(index.map(|i| points.point(i).name.as_str()), Some(name), "混在={mixed}");
            }
        }
    }

    #[test]
    fn arrow_keys_move_selection_repeatedly() {
        let points = Points::read(DATA.as_bytes()).unwrap();
        let mut list = PointList::default();
        list.reset(&points);
        let expected = list.tabs[0].rows.clone();
        let mut selected = Some(expected[2]);
        let ctx = egui::Context::default();
        let mut frame = |key: Option<(egui::Key, bool)>, give_focus| {
            let events = key
                .into_iter()
                .map(|(key, pressed)| egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                })
                .collect();
            let _ = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let (next, _) = list.show(ui, &points, selected);
                        selected = next.or(selected);
                        if give_focus {
                            let id = ui.id().with("地点一覧のキーボード");
                            ui.memory_mut(|memory| memory.request_focus(id));
                        }
                    });
                },
            );
            selected
        };
        frame(None, true);
        frame(None, false);
        for (key, row) in [
            (egui::Key::ArrowUp, 1),
            (egui::Key::ArrowUp, 0),
            (egui::Key::ArrowDown, 1),
            (egui::Key::ArrowDown, 2),
        ] {
            assert_eq!(frame(Some((key, true)), false), Some(expected[row]));
            frame(Some((key, false)), false);
        }
    }

    #[test]
    fn search_uses_readings_and_aliases_and_combines_with_tags() {
        let points = Points::read(DATA.as_bytes()).unwrap();
        let mut list = PointList::default();
        list.reset(&points);
        list.tabs[0].query = "ふがく GSI".into();
        list.tabs[0].tags.insert("日本百名山".into());
        list.tabs[0].tags.insert("注記".into());
        list.tabs[0].rebuild(&points, None);
        list.update_matches(&points);
        assert_eq!(list.tabs[0].rows.len(), 1);
        let selected = list.tabs[0].rows[0];
        assert_eq!(points.point(selected).name, "富士山");
        let marks = points.filtered_marks([[0.; 2], [1.; 2]], 2_f64.powi(26), list.prefix());
        assert_eq!(marks.iter().filter(|mark| mark.matched).count(), 1);
        assert_eq!(
            marks.iter().find(|mark| mark.matched).unwrap().index,
            selected
        );
        list.tabs[0].query = "はくばだけ".into();
        list.tabs[0].rebuild(&points, None);
        list.update_matches(&points);
        assert_eq!(points.point(list.tabs[0].rows[0]).name, "白馬岳");
    }

    #[test]
    fn filters_source_and_classification_without_removing_map_markers() {
        let points = Points::read(DATA.as_bytes()).unwrap();
        let mut list = PointList::default();
        list.reset(&points);
        list.tabs[0].provenance_filters[0].insert("osm".into());
        list.tabs[0].provenance_filters[1].insert("natural=volcano".into());
        list.tabs[0].rebuild(&points, None);
        list.update_matches(&points);
        assert_eq!(list.visible_count(), 1);
        let marks = points.filtered_marks([[0.; 2], [1.; 2]], 2_f64.powi(26), list.prefix());
        assert_eq!(marks.len(), 3);
        assert_eq!(marks.iter().filter(|mark| !mark.matched).count(), 2);
        assert_eq!(points.point(list.tabs[0].rows[0]).name, "富士山");
        let other = marks.iter().find(|mark| !mark.matched).unwrap().index;
        assert!(list.clear_filter_to_reveal(&points, other));
        assert_eq!(list.visible_count(), 3);
    }

    #[test]
    fn landmark_rows_sort_by_summit_elevation() {
        let input = include_bytes!("../../points/landmarks/landmarks.json");
        let points = Points::read(&input[..]).unwrap();
        let mut list = PointList::default();
        list.reset(&points);
        let tab = &mut list.tabs[0];
        tab.sort = Sort::Elevation;
        tab.descending = true;
        tab.sort_rows(&points, None);
        let rows: Vec<_> = tab.rows.iter().map(|&i| {
            let point = points.point(i);
            (point.name.as_str(), list_elevation(point))
        }).collect();
        assert_eq!(rows, [
            ("東京スカイツリー", Some(635.9)),
            ("あべのハルカス", Some(316.2)),
            ("横浜ランドマークタワー", Some(300.4)),
        ]);
    }

    #[test]
    fn elevation_sort_keeps_missing_values_last_in_both_directions() {
        let points = Points::read(DATA.as_bytes()).unwrap();
        let mut list = PointList::default();
        list.reset(&points);
        list.tabs[0].sort = Sort::Elevation;
        for descending in [false, true] {
            list.tabs[0].descending = descending;
            list.tabs[0].sort_rows(&points, None);
            let values: Vec<_> = list.tabs[0]
                .rows
                .iter()
                .map(|&i| list_elevation(points.point(i)))
                .collect();
            let expected = if descending {
                [Some(3776.), Some(2932.), None]
            } else {
                [Some(2932.), Some(3776.), None]
            };
            assert_eq!(values, expected);
        }
    }
}
