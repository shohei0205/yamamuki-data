use crate::photos::Overlay;
use anyhow::{Context, Result, ensure};
use eframe::egui::{self, Pos2, Rect};
use image::{ImageDecoder, ImageReader};
use resvg::tiny_skia as sk;
use std::{path::PathBuf, sync::mpsc};

struct Request {
    source: PathBuf,
    destination: PathBuf,
    labels: Vec<(Pos2, String)>,
}

#[derive(Default)]
pub struct Export {
    request: Option<Request>,
    job: Option<mpsc::Receiver<Result<PathBuf>>>,
    message: Option<String>,
}

impl Export {
    pub fn requested(&self) -> bool {
        self.request.is_some()
    }

    pub fn controls(&mut self, ui: &mut egui::Ui, overlay: &Overlay) {
        ui.horizontal_wrapped(|ui| {
            let save = ui.add_enabled(
                overlay.names && self.job.is_none(),
                egui::Button::new("山名付き写真を保存"),
            );
            if !overlay.names {
                ui.label("保存するには「山名を表示」をオンにしてください。");
            }
            if !save.clicked() {
                return;
            }
            let stem = overlay
                .source
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy();
            let Some(mut destination) = rfd::FileDialog::new()
                .set_title("山名付き写真を別名で保存")
                .set_file_name(format!("{stem}-山名.png"))
                .add_filter("PNG", &["png"])
                .save_file()
            else {
                return;
            };
            destination.set_extension("png");
            self.message = None;
            self.request = Some(Request {
                source: overlay.source.clone(),
                destination,
                labels: Vec::new(),
            });
        });
    }

    // 画面の重なり判定を通った山名と、その山頂の位置だけを使う。
    pub fn label(&mut self, point: Pos2, name: &str) {
        if let Some(request) = &mut self.request {
            request.labels.push((point, name.to_owned()));
        }
    }

    pub fn finish_frame(&mut self, ctx: &egui::Context, rect: Rect) {
        let Some(request) = self.request.take() else {
            return;
        };
        if request.labels.is_empty() {
            self.message = Some("山名が表示されていないため保存できません。地点データと表示範囲を確認してください。".into());
            ctx.request_repaint();
            return;
        }
        let (send, receive) = mpsc::channel();
        self.job = Some(receive);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(request.save(rect));
            ctx.request_repaint();
        });
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        if let Some(job) = &self.job {
            let result = match job.try_recv() {
                Ok(Ok(path)) => Some(format!("山名付き写真を保存しました　{}", path.display())),
                Ok(Err(e)) => Some(format!("写真を保存できませんでした　{e:#}")),
                Err(mpsc::TryRecvError::Disconnected) => Some("写真の保存が中断されました".into()),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if result.is_some() {
                self.job = None;
                self.message = result;
            }
        }
        if self.job.is_some() || self.message.is_some() {
            egui::TopBottomPanel::top("photo-export").show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if let Some(message) = &self.message {
                        ui.label(message);
                        if ui.button("閉じる").clicked() {
                            self.message = None;
                        }
                    } else {
                        ui.spinner();
                        ui.label("山名付き写真を保存中…");
                    }
                });
            });
        }
    }
}

impl Request {
    fn save(self, rect: Rect) -> Result<PathBuf> {
        ensure!(
            !self.destination.exists(),
            "同じ名前のファイルがあります。別の名前を指定してください。"
        );
        let mut decoder = ImageReader::open(&self.source)?
            .with_guessed_format()?
            .into_decoder()?;
        let orientation = decoder.orientation()?;
        let mut image = image::DynamicImage::from_decoder(decoder)?;
        image.apply_orientation(orientation);
        let mut rgba = image.into_rgba8();
        let (w, h) = rgba.dimensions();
        for p in rgba.pixels_mut() {
            let [r, g, b, a] = p.0;
            if a != 255 {
                let premultiply = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
                p.0 = [premultiply(r), premultiply(g), premultiply(b), a];
            }
        }
        let size = sk::IntSize::from_wh(w, h).context("写真のサイズが不正です")?;
        let mut out =
            sk::Pixmap::from_vec(rgba.into_raw(), size).context("写真を展開できません")?;
        let scale = egui::vec2(w as f32, h as f32) / rect.size();
        let density = scale.y.clamp(0.5, 12.);
        let fonts = egui::epaint::text::Fonts::new(density, 4096, crate::viewer_fonts());
        for (point, name) in self.labels {
            let p = ((point - rect.min) * scale).to_pos2();
            paint_label(&mut out, p, name, &fonts, density)?;
        }
        let dir = self.destination.parent().context("保存先が不明です")?;
        let temp = tempfile::NamedTempFile::new_in(dir)?;
        out.save_png(temp.path())?;
        temp.persist_noclobber(&self.destination)?;
        Ok(self.destination)
    }
}

fn paint_label(
    out: &mut sk::Pixmap,
    p: Pos2,
    name: String,
    fonts: &egui::epaint::text::Fonts,
    density: f32,
) -> Result<()> {
    let ink = crate::appearance::INK;
    let galley = fonts.layout_no_wrap(name, egui::FontId::proportional(13.), ink);
    let size = (galley.size() + egui::vec2(4., 4.)) * density;
    let mut label = sk::Pixmap::new(size.x.ceil() as u32, size.y.ceil() as u32)
        .context("山名の画像を作成できません")?;
    label.fill(sk::Color::from_rgba8(255, 255, 255, 210));
    let atlas = fonts.texture_atlas();
    let atlas = atlas.lock();
    let width = label.width() as usize;
    let height = label.height() as usize;
    for glyph in galley.rows.iter().flat_map(|row| &row.glyphs) {
        let uv = glyph.uv_rect;
        let pos = (glyph.pos + uv.offset + egui::vec2(2., 2.)) * density;
        for y in uv.min[1]..uv.max[1] {
            for x in uv.min[0]..uv.max[0] {
                let dx = (pos.x.round() as i32 + i32::from(x - uv.min[0])) as usize;
                let dy = (pos.y.round() as i32 + i32::from(y - uv.min[1])) as usize;
                if dx >= width || dy >= height {
                    continue;
                }
                let coverage = atlas.image()[(x as usize, y as usize)];
                if coverage > 0. {
                    let [r, g, b, _] = ink
                        .to_array()
                        .map(|c| (255. - (255 - c) as f32 * coverage) as u8);
                    label.pixels_mut()[dy * width + dx] =
                        sk::ColorU8::from_rgba(r, g, b, 255).premultiply();
                }
            }
        }
    }
    let mut paint = sk::Paint::default();
    paint.set_color(sk::Color::WHITE);
    let line = sk::Rect::from_xywh(
        p.x - density * 0.75,
        p.y - 13. * density,
        1.5 * density,
        13. * density,
    )
    .context("引き出し線を作成できません")?;
    out.fill_rect(line, &paint, sk::Transform::identity(), None);
    for (radius, color) in [
        (4., sk::Color::WHITE),
        (3., sk::Color::from_rgba8(18, 100, 86, 255)),
    ] {
        paint.set_color(color);
        if let Some(path) = sk::PathBuilder::from_circle(p.x, p.y, radius * density) {
            out.fill_path(
                &path,
                &paint,
                sk::FillRule::Winding,
                sk::Transform::identity(),
                None,
            );
        }
    }
    out.draw_pixmap(
        (p.x - size.x / 2.).round() as i32,
        (p.y - 12. * density - size.y).round() as i32,
        label.as_ref(),
        &Default::default(),
        sk::Transform::identity(),
        None,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_contains_text_leader_and_peak_at_original_resolution() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("写真.png");
        let destination = dir.path().join("山名.png");
        let bg = image::Rgb([100u8, 150, 200]);
        image::RgbImage::from_pixel(640, 360, bg).save(&source)?;
        let request = || Request {
            source: source.clone(),
            destination: destination.clone(),
            labels: vec![(egui::pos2(170., 110.), "富士山".into())],
        };
        let frame = Rect::from_min_size(egui::pos2(10., 20.), egui::vec2(320., 180.));
        request().save(frame)?;
        let saved = image::open(&destination)?.to_rgb8();
        assert_eq!(saved.dimensions(), (640, 360));
        assert_eq!(saved[(20, 10)], bg);
        assert_eq!(saved[(320, 180)], image::Rgb([18, 100, 86]));
        assert_eq!(saved[(320, 164)], image::Rgb([255, 255, 255]));
        let text = image::imageops::crop_imm(&saved, 270, 120, 100, 35).to_image();
        assert!(text.pixels().any(|p| p[0] < 60));
        assert!(text.pixels().any(|p| p[0] > 210));
        assert!(request().save(frame).is_err());
        assert_eq!(image::open(&source)?.to_rgb8()[(320, 180)], bg);
        Ok(())
    }

    #[test]
    fn keeps_original_background_and_peak_in_screen_coordinates() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("回転前.png");
        let destination = dir.path().join("回転後.png");
        let image = image::RgbImage::from_fn(240, 240, |x, _| {
            if x < 120 {
                image::Rgb([200, 0, 0])
            } else {
                image::Rgb([0, 0, 200])
            }
        });
        image.save(&source)?;
        Request {
            source,
            destination: destination.clone(),
            labels: vec![(egui::pos2(100., 150.), "山".into())],
        }
        .save(Rect::from_min_size(Pos2::ZERO, egui::vec2(240., 240.)))?;
        let saved = image::open(destination)?.to_rgb8();
        assert_eq!(saved[(50, 20)], image::Rgb([200, 0, 0]));
        assert_eq!(saved[(50, 220)], image::Rgb([200, 0, 0]));
        assert_eq!(saved[(220, 220)], image::Rgb([0, 0, 200]));
        assert_eq!(saved[(100, 150)], image::Rgb([18, 100, 86]));
        Ok(())
    }

    #[test]
    fn no_labels_cancel_export() {
        let mut export = Export::default();
        export.request = Some(Request {
            source: PathBuf::new(),
            destination: PathBuf::new(),
            labels: Vec::new(),
        });
        export.finish_frame(&egui::Context::default(), Rect::NOTHING);
        assert!(export.message.is_some() && export.job.is_none());
    }
}
