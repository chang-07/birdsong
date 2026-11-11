use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use gpui_kit::prelude::*;
use gpui_kit::*;

#[allow(unused_imports)]
use crate::zoom::px;
use parking_lot::Mutex;

type Marks = HashMap<(u32, u32), Arc<Image>>;
type Point = (f32, f32);

static CACHE: LazyLock<Mutex<Marks>> = LazyLock::new(|| Mutex::new(HashMap::new()));

const CUTS: [(Point, Point, f32); 3] =
    [((262., 800.), (676., 360.), 20.), ((500., 556.), (760., 640.), 22.), ((590., 460.), (380., 380.), 22.)];

fn hex(color: Hsla) -> (String, f32) {
    let c = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    (format!("#{:02X}{:02X}{:02X}", byte(c.r), byte(c.g), byte(c.b)), c.a)
}

pub fn svg(size: f32, color: Hsla) -> String {
    let (fill, alpha) = hex(color);
    let cut = if size < 32. { 1.35 } else { 1.0 };
    let px = (size * 4.).round().max(16.);
    let lines: String = CUTS
        .iter()
        .map(|((x1, y1), (x2, y2), w)| {
            format!(
                r#"<line x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}" stroke="black" stroke-width="{:.2}" stroke-linecap="round"/>"#,
                w * cut
            )
        })
        .collect();
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{px}" height="{px}" viewBox="186 220 640 640"><defs><mask id="cuts" maskUnits="userSpaceOnUse" x="186" y="220" width="640" height="640"><rect x="186" y="220" width="640" height="640" fill="white"/>{lines}</mask></defs><g opacity="{alpha}"><path d="M318 736 C284 520 470 300 752 272 C774 530 566 720 318 736 Z" fill="{fill}" mask="url(#cuts)"/><line x1="250" y1="812" x2="330" y2="726" stroke="{fill}" stroke-width="26" stroke-linecap="round"/></g></svg>"##
    )
}

fn image(size: f32, color: Hsla) -> Arc<Image> {
    let c = Rgba::from(color);
    let packed = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    let key = ((packed(c.r) << 24) | (packed(c.g) << 16) | (packed(c.b) << 8) | packed(c.a), size.round() as u32);
    CACHE
        .lock()
        .entry(key)
        .or_insert_with(|| Arc::new(Image::from_bytes(ImageFormat::Svg, svg(size, color).into_bytes())))
        .clone()
}

pub fn mark(size: f32, color: Hsla) -> impl IntoElement {
    img(image(size, color)).size(px(size)).flex_none()
}

#[cfg(test)]
mod tests {
    use super::svg;

    #[test]
    fn small_marks_use_thicker_cuts() {
        let small = svg(15., gpui_kit::black());
        let big = svg(64., gpui_kit::black());
        assert!(small.contains("stroke-width=\"27.00\""));
        assert!(big.contains("stroke-width=\"20.00\""));
        assert!(small.contains("fill=\"#000000\""));
        assert!(small.contains("width=\"60\""));
    }
}
