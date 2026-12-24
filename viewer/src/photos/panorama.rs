//! Pixel のパノラマ識別子は Exif ではなく、複数の APP1 に分割された XMP に入る。
use std::{
    io::{BufReader, Read},
    path::Path,
};

const MAIN: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXT: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
const LIMIT: usize = 8 * 1024 * 1024;

pub(super) fn detected(path: &Path) -> bool {
    std::fs::File::open(path)
        .ok()
        .and_then(|file| jpeg(BufReader::new(file).take(LIMIT as u64)))
        .unwrap_or(false)
}

fn matches(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    if !text.contains("SpecialType-PANORAMA") {
        return false;
    }
    let Ok(doc) = roxmltree::Document::parse(text) else {
        return false;
    };
    doc.descendants().any(|node| {
        node.has_tag_name(("http://ns.google.com/photos/1.0/camera/", "SpecialTypeID"))
            && node.descendants().any(|v| {
                v.is_text() && v.text().is_some_and(|s| {
                    s.trim()
                        == "com.google.android.apps.camera.gallery.specialtype.SpecialType-PANORAMA"
                })
            })
    })
}

fn jpeg(mut input: impl Read) -> Option<bool> {
    let mut pair = [0; 2];
    input.read_exact(&mut pair).ok()?;
    if pair != [255, 216] {
        return None;
    }
    let mut chunks = Vec::new();
    let mut guid = None;
    let mut total = 0;
    loop {
        input.read_exact(&mut pair).ok()?;
        if pair[0] != 255 {
            return None;
        }
        while pair[1] == 255 {
            input.read_exact(&mut pair[1..]).ok()?;
        }
        let marker = pair[1];
        if matches!(marker, 0xda | 0xd9) {
            break;
        }
        input.read_exact(&mut pair).ok()?;
        let mut data = vec![0; usize::from(u16::from_be_bytes(pair)).checked_sub(2)?];
        input.read_exact(&mut data).ok()?;
        if marker != 0xe1 {
            continue;
        }
        if data.strip_prefix(MAIN).is_some_and(matches) {
            return Some(true);
        }
        if let Some(part) = data.strip_prefix(EXT) {
            let id = part.get(..32)?;
            let size = u32::from_be_bytes(part.get(32..36)?.try_into().ok()?) as usize;
            let offset = u32::from_be_bytes(part.get(36..40)?.try_into().ok()?) as usize;
            if size > LIMIT || offset.checked_add(part.len() - 40)? > size {
                return None;
            }
            if guid.is_none() {
                guid = Some(id.to_vec());
                total = size;
            }
            if guid.as_deref() != Some(id) || size != total {
                return None;
            }
            chunks.push((offset, part[40..].to_vec()));
        }
    }
    chunks.sort_unstable_by_key(|p| p.0);
    let mut packet = Vec::new();
    for (offset, bytes) in chunks {
        if offset != packet.len() {
            return None;
        }
        packet.extend(bytes);
    }
    Some(packet.len() == total && matches(&packet))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_split_marker_without_trusting_image_data_or_incomplete_packets() {
        let xml = br#"<g:SpecialTypeID xmlns:g="http://ns.google.com/photos/1.0/camera/"><item>com.google.android.apps.camera.gallery.specialtype.SpecialType-PANORAMA</item></g:SpecialTypeID>"#;
        let mut image = vec![255, 216];
        for (offset, part) in [(122u32, &xml[122..]), (0, &xml[..122])] {
            let size = (xml.len() as u32).to_be_bytes();
            let data = [EXT, &[65; 32], &size, &offset.to_be_bytes(), part].concat();
            image.extend([255, 225]);
            image.extend(((data.len() + 2) as u16).to_be_bytes());
            image.extend(data);
            if offset != 0 {
                assert_ne!(
                    jpeg([image.as_slice(), &[255, 217]].concat().as_slice()),
                    Some(true)
                );
            }
        }
        image.extend([255, 218]);
        assert_eq!(jpeg(&image[..]), Some(true));
        for i in 0..image.len() {
            assert_ne!(jpeg(&image[..i]), Some(true));
        }
        assert_eq!(
            jpeg([&[255, 216, 255, 218][..], xml].concat().as_slice()),
            Some(false)
        );
    }
}
