//! SVG save: every visible layer is traced to vector paths (VTracer) and written as a `<g>` in
//! layer order, so the file keeps the layer structure, names, opacity and blend modes.
//!
//! Not a Paint.NET format: Paint.NET has no SVG codec, so there is no spec section to cite. The
//! document model is raster only (a shape or a brush stroke is pixels once committed), so this is a
//! trace, not an export of geometry: curves are fitted to the pixel regions of each layer. It suits
//! flat-colour art such as icons drawn large; photographs and gradients trace into many bands.
//!
//! Each layer is cropped to its content plus a one-pixel transparent border and traced on its own,
//! which gives VTracer a clean silhouette (the border also makes it key the transparency) and
//! keeps the work small. The group carries a `translate` for the crop. Alpha is thresholded at 128
//! before tracing: antialiased edge pixels keep their straight colour and are either in or out.
//! Layer opacity and blend mode go on the group (`opacity`, `mix-blend-mode`); Reflect, Glow,
//! Negation and Xor have no CSS equivalent and save as Normal. Layer-group markers (empty
//! "Layer Group: …" layers) are empty and so write nothing.

use std::fmt::Write as _;

use vtracer::{ColorImage, Config, FitMode, Hierarchical};

use super::codecs::{CodecError, check_size, invalid};
use crate::document::Document;
use crate::document::layer::{BlendMode, Layer};

/// How the layers are traced.
#[derive(Clone, Debug, PartialEq)]
pub struct SvgOptions {
    /// Fit Béziers (`true`) or straight segments (`false`: hard-edged icons, pixel art).
    pub curves: bool,
    /// Regions smaller than this many pixels across are dropped.
    pub speckle: usize,
    /// Corner detection angle in degrees; higher keeps more corners sharp.
    pub corner_threshold: i32,
    /// Seam-free shared boundaries instead of stacked shapes.
    pub cutout: bool,
    /// Curve simplification tolerance in pixels (curves only): smooth runs are refitted with
    /// fewer Béziers, corners stay. `None` is off.
    pub simplify: Option<f64>,
}

impl Default for SvgOptions {
    fn default() -> Self {
        Self {
            // Straight segments and seam-free regions: on hard-edged icon art, spline fitting rounds
            // corners and wobbles thin strokes, and polygons are several times smaller.
            curves: false,
            speckle: 2,
            corner_threshold: 60,
            cutout: true,
            simplify: None,
        }
    }
}

impl SvgOptions {
    fn config(&self) -> Config {
        Config {
            mode: if self.curves {
                FitMode::Spline
            } else {
                FitMode::Polygon
            },
            filter_speckle: self.speckle,
            corner_threshold: self.corner_threshold,
            hierarchical: if self.cutout {
                Hierarchical::Cutout
            } else {
                Hierarchical::Stacked
            },
            simplify: self.simplify,
            // Flat art: keep every colour the layer has, no gradient layering.
            color_precision: 8,
            layer_difference: 8,
            ..Config::default()
        }
    }
}

/// Saves `doc` as SVG (see the module docs): visible layers only, bottom first.
pub fn encode(doc: &Document, options: &SvgOptions) -> Result<Vec<u8>, CodecError> {
    check_size(doc.width, doc.height)?;
    let pipeline = options.config().build().map_err(invalid)?;
    let (w, h) = (doc.width, doc.height);
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let _ = writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">"
    );
    out.push_str("<g style=\"isolation:isolate\">\n");
    let mut ids: Vec<String> = vec![];
    for layer in doc.layers.iter() {
        if !layer.properties.visible {
            continue;
        }
        let Some(body) = trace_layer(layer, &pipeline)? else {
            continue;
        };
        let p = &layer.properties;
        let id = unique_id(&mut ids, &p.name);
        let _ = write!(out, "<g id=\"{id}\" data-name=\"{}\"", escape(&p.name));
        if body.x != 0 || body.y != 0 {
            let _ = write!(out, " transform=\"translate({} {})\"", body.x, body.y);
        }
        if p.opacity != 255 {
            let _ = write!(out, " opacity=\"{}\"", opacity(p.opacity));
        }
        if let Some(mode) = css_blend(p.blend_mode) {
            let _ = write!(out, " style=\"mix-blend-mode:{mode}\"");
        }
        out.push_str(">\n");
        out.push_str(&body.svg);
        out.push_str("</g>\n");
    }
    out.push_str("</g>\n</svg>\n");
    Ok(out.into_bytes())
}

/// A traced layer: the SVG elements, positioned at (`x`, `y`) in the document.
struct Traced {
    svg: String,
    x: i64,
    y: i64,
}

/// Traces one layer, `None` when it has no pixels with alpha.
fn trace_layer(layer: &Layer, pipeline: &vtracer::Pipeline) -> Result<Option<Traced>, CodecError> {
    let s = &layer.surface;
    let Some([x0, y0, x1, y1]) =
        crate::tool::snap::content_bounds(s).map(|b| b.map(|v| v as usize))
    else {
        return Ok(None);
    };
    // One transparent pixel around the content (see the module docs).
    let (w, h) = (x1 - x0 + 2, y1 - y0 + 2);
    let mut pixels = vec![0u8; w * h * 4];
    let row = s.width() as usize * 4;
    for y in y0..y1 {
        for x in x0..x1 {
            let src = &s.data()[y * row + x * 4..][..4];
            if src[3] >= 128 {
                let dst = ((y - y0 + 1) * w + (x - x0 + 1)) * 4;
                pixels[dst..dst + 3].copy_from_slice(&src[..3]);
                pixels[dst + 3] = 255;
            }
        }
    }
    let image = ColorImage {
        pixels,
        width: w,
        height: h,
    };
    let svg = pipeline.to_svg(&image).map_err(invalid)?;
    let (Some(open), Some(close)) = (svg.find("<svg"), svg.rfind("</svg>")) else {
        return Err(invalid("the tracer wrote no SVG"));
    };
    let Some(end) = svg[open..close].find('>') else {
        return Err(invalid("the tracer wrote no SVG"));
    };
    Ok(Some(Traced {
        svg: svg[open + end + 1..close].trim_start().to_string(),
        x: x0 as i64 - 1,
        y: y0 as i64 - 1,
    }))
}

fn opacity(a: u8) -> String {
    let v = format!("{:.3}", a as f64 / 255.0);
    v.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The CSS `mix-blend-mode` of a layer blend mode; `None` for Normal and for the modes CSS lacks.
fn css_blend(mode: BlendMode) -> Option<&'static str> {
    use BlendMode::*;
    Some(match mode {
        Multiply => "multiply",
        ColorBurn => "color-burn",
        ColorDodge => "color-dodge",
        Overlay => "overlay",
        Difference => "difference",
        Lighten => "lighten",
        Darken => "darken",
        Screen => "screen",
        Additive => "plus-lighter",
        Normal | Reflect | Glow | Negation | Xor => return None,
    })
}

/// A valid, unique XML id from a layer name: letters, digits, `-` and `_`, the rest `_`, never
/// starting with a digit, repeats numbered.
fn unique_id(taken: &mut Vec<String>, name: &str) -> String {
    let mut base: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if base.is_empty() || base.starts_with(|c: char| c.is_ascii_digit() || c == '-') {
        base.insert_str(0, "layer_");
    }
    let mut id = base.clone();
    let mut n = 2;
    while taken.contains(&id) {
        id = format!("{base}_{n}");
        n += 1;
    }
    taken.push(id.clone());
    id
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::color::Color;

    fn layer(w: u32, h: u32, name: &str) -> Layer {
        Layer::create_layer(w, h, name)
    }

    /// A 64 × 64 document: a white background, a red disc, and a blue square with a dark outline
    /// drawn off-centre so the layers' crop boxes differ.
    fn icon() -> Document {
        let mut doc = Document::new(64, 64, 96.0);
        let mut bg = layer(64, 64, "Background");
        bg.surface.clear(Some(Color::WHITE));
        bg.properties.is_background = true;
        doc.add_layer(bg);
        let mut disc = layer(64, 64, "Disc");
        for y in 0..64u32 {
            for x in 0..64u32 {
                let (dx, dy) = (x as f64 - 24.0, y as f64 - 24.0);
                if dx * dx + dy * dy <= 14.0 * 14.0 {
                    disc.surface.set_pixel(x, y, [200, 30, 30, 255]);
                }
            }
        }
        doc.add_layer(disc);
        let mut square = layer(64, 64, "Square");
        for y in 30..58u32 {
            for x in 28..60u32 {
                let edge = x < 31 || x >= 57 || y < 33 || y >= 55;
                square.surface.set_pixel(
                    x,
                    y,
                    if edge {
                        [10, 20, 30, 255]
                    } else {
                        [40, 90, 200, 255]
                    },
                );
            }
        }
        doc.add_layer(square);
        doc
    }

    fn text(doc: &Document, options: &SvgOptions) -> String {
        String::from_utf8(encode(doc, options).unwrap()).unwrap()
    }

    /// The SVG rasterized at the document's size as straight RGBA.
    fn render(svg: &str, w: u32, h: u32) -> Vec<u8> {
        let tree =
            resvg::usvg::Tree::from_str(svg, &resvg::usvg::Options::default()).expect("valid SVG");
        let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::identity(),
            &mut pixmap.as_mut(),
        );
        pixmap
            .pixels()
            .iter()
            .flat_map(|p| {
                let c = p.demultiply();
                [c.red(), c.green(), c.blue(), c.alpha()]
            })
            .collect()
    }

    /// The share of pixels whose colour is further than `tolerance` from the composite.
    fn mismatch(doc: &Document, svg: &str, tolerance: i32) -> f64 {
        let want = doc
            .composite()
            .get_image_data(0, 0, doc.width, doc.height)
            .data;
        let got = render(svg, doc.width, doc.height);
        let bad = want
            .chunks_exact(4)
            .zip(got.chunks_exact(4))
            .filter(|(a, b)| {
                a.iter()
                    .zip(*b)
                    .any(|(&x, &y)| (x as i32 - y as i32).abs() > tolerance)
            })
            .count();
        bad as f64 / (want.len() / 4) as f64
    }

    #[test]
    fn the_saved_svg_renders_like_the_document() {
        let doc = icon();
        for curves in [true, false] {
            let svg = text(
                &doc,
                &SvgOptions {
                    curves,
                    ..Default::default()
                },
            );
            // Edge pixels are antialiased differently; the interiors must match.
            let share = mismatch(&doc, &svg, 24);
            assert!(
                share < 0.04,
                "curves={curves}: {share:.3} of the pixels differ"
            );
        }
    }

    #[test]
    fn layers_become_named_groups_in_order() {
        let svg = text(&icon(), &SvgOptions::default());
        let at = |id: &str| {
            svg.find(&format!("id=\"{id}\""))
                .unwrap_or_else(|| panic!("{id}"))
        };
        assert!(at("Background") < at("Disc") && at("Disc") < at("Square"));
        assert!(svg.starts_with("<?xml"));
        assert!(svg.contains("viewBox=\"0 0 64 64\""));
        // The disc layer's content starts at (10, 10): its crop is positioned by a translate.
        assert!(
            svg.contains("data-name=\"Disc\" transform=\"translate(9 9)\""),
            "{svg}"
        );
    }

    #[test]
    fn hidden_and_empty_layers_write_nothing() {
        let mut doc = icon();
        doc.layers.get_at_mut(1).unwrap().properties.visible = false;
        doc.add_layer(layer(64, 64, "Empty"));
        let svg = text(&doc, &SvgOptions::default());
        assert!(!svg.contains("Disc") && !svg.contains("Empty"));
        assert!(svg.contains("Square"));
    }

    #[test]
    fn opacity_and_blend_mode_go_on_the_group() {
        let mut doc = icon();
        {
            let l = doc.layers.get_at_mut(2).unwrap();
            l.properties.opacity = 128;
            l.properties.blend_mode = BlendMode::Multiply;
        }
        doc.layers.get_at_mut(1).unwrap().properties.blend_mode = BlendMode::Glow;
        let svg = text(&doc, &SvgOptions::default());
        assert!(
            svg.contains("opacity=\"0.502\" style=\"mix-blend-mode:multiply\""),
            "{svg}"
        );
        // Glow has no CSS equivalent: no blend style on the disc.
        let disc = &svg[svg.find("data-name=\"Disc\"").unwrap()..];
        assert!(!disc[..disc.find('>').unwrap()].contains("mix-blend-mode"));
    }

    #[test]
    fn layer_names_become_unique_escaped_ids() {
        let mut doc = Document::new(8, 8, 96.0);
        for name in ["a b", "a b", "1<&>\"", ""] {
            let mut l = layer(8, 8, name);
            l.surface
                .fill_rect(crate::pixel::IntRect::new(2, 2, 4, 4), [9, 9, 9, 255]);
            doc.add_layer(l);
        }
        let svg = text(&doc, &SvgOptions::default());
        for id in ["a_b", "a_b_2", "layer_1____", "layer_"] {
            assert!(svg.contains(&format!("id=\"{id}\"")), "{id}\n{svg}");
        }
        assert!(svg.contains("data-name=\"1&lt;&amp;&gt;&quot;\""));
        // Well-formed: the XML parser accepts it.
        roxmltree::Document::parse(&svg).unwrap();
    }

    #[test]
    fn a_transparent_document_is_an_empty_svg() {
        let mut doc = Document::new(8, 8, 96.0);
        doc.add_layer(layer(8, 8, "Layer"));
        let svg = text(&doc, &SvgOptions::default());
        roxmltree::Document::parse(&svg).unwrap();
        assert!(!svg.contains("<path"));
    }

    #[test]
    fn oversized_documents_are_refused() {
        let doc = Document::new(40000, 10, 96.0);
        assert!(matches!(
            encode(&doc, &SvgOptions::default()),
            Err(CodecError::Invalid(_))
        ));
    }

    #[test]
    fn svg_is_a_known_format_by_extension_and_mime() {
        use super::super::codecs::detect_format;
        assert_eq!(detect_format("icon.SVG", None, b""), Some("svg"));
        assert_eq!(
            detect_format("icon", Some("image/svg+xml"), b""),
            Some("svg")
        );
    }
}
