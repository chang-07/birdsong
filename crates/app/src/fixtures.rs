use std::io::Cursor;
use std::path::{Path, PathBuf};

use birdsong_core::{Attachment, Message};
use image::{ImageFormat, Rgba, RgbaImage};

use crate::theme::sender_hue;

fn hsv(h: f32, s: f32, v: f32) -> [u8; 3] {
    let i = (h * 6.).floor();
    let f = h * 6. - i;
    let (p, q, t) = (v * (1. - s), v * (1. - f * s), v * (1. - (1. - f) * s));
    let (r, g, b) = match (i as i32).rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    [(r * 255.) as u8, (g * 255.) as u8, (b * 255.) as u8]
}

fn png(img: &RgbaImage) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    if img.write_to(&mut out, ImageFormat::Png).is_err() {
        return Vec::new();
    }
    out.into_inner()
}

pub fn avatar_png(handle: &str) -> Vec<u8> {
    let hue = sender_hue(handle);
    let size = 192u32;
    let img = RgbaImage::from_fn(size, size, |x, y| {
        let (fx, fy) = (x as f32 / size as f32, y as f32 / size as f32);
        let [r, g, b] = hsv((hue + fx * 0.08).fract(), 0.45, 0.62 + 0.3 * (1. - fy));
        let (dx, dy) = (fx - 0.5, fy - 0.38);
        let head = dx * dx + dy * dy < 0.035;
        let (sx, sy) = (fx - 0.5, (fy - 1.05) * 0.8);
        let shoulders = sx * sx + sy * sy < 0.12;
        if head || shoulders { Rgba([245, 245, 245, 255]) } else { Rgba([r, g, b, 255]) }
    });
    png(&img)
}

pub fn landscape_png() -> Vec<u8> {
    let (w, h) = (960u32, 640u32);
    let img = RgbaImage::from_fn(w, h, |x, y| {
        let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
        let ridge = 0.62 + 0.08 * (fx * 9.).sin() + 0.04 * (fx * 23.).cos();
        let hill = 0.78 + 0.05 * (fx * 5. + 1.).sin();
        let (dx, dy) = (fx - 0.72, (fy - 0.3) * 1.5);
        if dx * dx + dy * dy < 0.006 {
            Rgba([255, 214, 140, 255])
        } else if fy > hill {
            let [r, g, b] = hsv(0.33, 0.45, 0.42 - 0.1 * (fy - hill));
            Rgba([r, g, b, 255])
        } else if fy > ridge {
            let [r, g, b] = hsv(0.6, 0.3, 0.45);
            Rgba([r, g, b, 255])
        } else {
            let [r, g, b] = hsv(0.58 - 0.05 * fy, 0.5 - 0.3 * fy, 0.95);
            Rgba([r, g, b, 255])
        }
    });
    png(&img)
}

pub fn write_landscape(dir: &Path) -> Option<PathBuf> {
    let dir = dir.join("fixtures");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("placeholder-landscape.png");
    std::fs::write(&path, landscape_png()).ok()?;
    Some(path)
}

pub fn photo_message(base: &Message, image: &Path) -> Option<Message> {
    let url = url::Url::from_file_path(image).ok()?.to_string();
    Some(Message {
        id: format!("{}-fixture-photo", base.id),
        external_id: format!("{}-fixture-photo", base.external_id),
        sent_at: base.sent_at + 1_000,
        subject: None,
        body: "Here's the placeholder render from the mock.".into(),
        outbound: false,
        read: true,
        attachments: vec![
            Attachment {
                filename: "placeholder-landscape.png".into(),
                mime_type: "image/png".into(),
                size: 0,
                url: Some(url),
                key: None,
                iv: None,
            },
            Attachment {
                filename: "feed-mock-notes.pdf".into(),
                mime_type: "application/pdf".into(),
                size: 48_200,
                url: None,
                key: None,
                iv: None,
            },
        ],
        html: None,
        reactions: vec![],
        ..base.clone()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_decodable_pngs() {
        for data in [avatar_png("@demo:example"), landscape_png()] {
            assert!(data.starts_with(b"\x89PNG"));
        }
    }
}
