//! Pure-Rust image preparation, SVG stream repair, viewBox cropping, and
//! glyph outline conversion for `baidu/Unlimited-SVG`.

use std::io::Cursor;

use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{
    DynamicImage, GenericImageView, ImageDecoder, ImageFormat, ImageReader, Rgb, RgbImage,
    RgbaImage,
};

use crate::import::import_svg_glyph;
use crate::model::Contour;
use crate::pathops::{normalize_winding, remove_overlap};

/// Upstream `DeepEncoder` global input canvas size (2048 x 2048, untiled).
pub const CANVAS_SIZE: u32 = 2048;
/// Coordinate canvas written by the model (`width="1024" height="1024" viewBox="0 0 1024 1024"`).
pub const MODEL_VIEW_SIZE: f64 = 1024.0;
/// Neutral gray background padding expected by `Unlimited-SVG`.
pub const PAD_COLOR: [u8; 3] = [127, 127, 127];

/// Prepared 2048x2048 PNG payload plus the placement rectangle needed to un-pad `viewBox`.
#[derive(Clone, Debug)]
pub struct PreparedSvgImage {
    pub png_bytes: Vec<u8>,
    pub orig_size: (u32, u32),
    pub placed: (u32, u32, u32, u32),
    pub had_alpha: bool,
}

/// Composite transparent pixels onto white `(255, 255, 255)` matching Pillow's alpha paste.
fn flatten_onto_white(rgba: &RgbaImage) -> RgbImage {
    let mut out = RgbImage::new(rgba.width(), rgba.height());
    for (dst, px) in out.pixels_mut().zip(rgba.pixels()) {
        let a = u32::from(px[3]);
        for c in 0..3 {
            let blended = 255 * (255 - a) + u32::from(px[c]) * a;
            let rounded = blended + 128;
            dst[c] = (((rounded >> 8) + rounded) >> 8) as u8;
        }
    }
    out
}

/// Decode raster bytes, apply EXIF orientation, flatten alpha onto white, and bicubic-pad
/// onto a 2048x2048 `(127, 127, 127)` canvas.
pub fn prepare_image_bytes(raw: &[u8]) -> Result<PreparedSvgImage, String> {
    if raw.is_empty() {
        return Err("empty image input".to_string());
    }
    let reader = ImageReader::new(Cursor::new(raw))
        .with_guessed_format()
        .map_err(|e| format!("failed to detect image format: {e}"))?;
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("failed to decode image header: {e}"))?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img =
        DynamicImage::from_decoder(decoder).map_err(|e| format!("failed to decode image: {e}"))?;
    img.apply_orientation(orientation);

    let (orig_w, orig_h) = img.dimensions();
    if orig_w == 0 || orig_h == 0 {
        return Err("image has zero width or height".to_string());
    }
    let had_alpha = img.color().has_alpha();
    let rgb = if had_alpha {
        flatten_onto_white(&img.to_rgba8())
    } else {
        img.to_rgb8()
    };

    let scale = (f64::from(CANVAS_SIZE) / f64::from(orig_w))
        .min(f64::from(CANVAS_SIZE) / f64::from(orig_h));
    let placed_w = ((f64::from(orig_w) * scale).round() as u32).clamp(1, CANVAS_SIZE);
    let placed_h = ((f64::from(orig_h) * scale).round() as u32).clamp(1, CANVAS_SIZE);
    let pad_x = ((f64::from(CANVAS_SIZE - placed_w)) * 0.5).round() as u32;
    let pad_y = ((f64::from(CANVAS_SIZE - placed_h)) * 0.5).round() as u32;

    let resized = if placed_w == orig_w && placed_h == orig_h {
        rgb
    } else {
        image::imageops::resize(&rgb, placed_w, placed_h, FilterType::CatmullRom)
    };

    let mut canvas = RgbImage::from_pixel(CANVAS_SIZE, CANVAS_SIZE, Rgb(PAD_COLOR));
    image::imageops::replace(&mut canvas, &resized, i64::from(pad_x), i64::from(pad_y));

    let mut png_bytes = Vec::new();
    DynamicImage::ImageRgb8(canvas)
        .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
        .map_err(|e| format!("failed to encode 2048x2048 PNG: {e}"))?;

    Ok(PreparedSvgImage {
        png_bytes,
        orig_size: (orig_w, orig_h),
        placed: (pad_x, pad_y, placed_w, placed_h),
        had_alpha,
    })
}

/// Detect whether the trailing `window` tokens repeat with a period up to `max_period`.
pub fn stuck_in_loop(tokens: &[i64], window: usize, max_period: usize) -> bool {
    if window == 0 || max_period == 0 || tokens.len() < window + max_period {
        return false;
    }
    let tail = &tokens[tokens.len() - window - max_period..];
    let recent = &tail[tail.len() - window..];
    (1..=max_period).any(|p| recent == &tail[tail.len() - window - p..tail.len() - p])
}

/// Remove duplicate `key="value"` attributes within a single XML open tag while preserving order.
fn deduplicate_tag_attributes(tag: &str) -> String {
    let mut out = String::with_capacity(tag.len());
    let mut seen: Vec<String> = Vec::new();
    let bytes = tag.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // Look for whitespace followed by attr="value"
        if bytes[i].is_ascii_whitespace() {
            let ws_start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let name_start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric()
                    || matches!(bytes[i], b'-' | b'_' | b':' | b'.'))
            {
                i += 1;
            }
            if i > name_start && i + 1 < bytes.len() && bytes[i] == b'=' && bytes[i + 1] == b'"' {
                let name = &tag[name_start..i];
                let mut val_end = i + 2;
                while val_end < bytes.len() && bytes[val_end] != b'"' {
                    val_end += 1;
                }
                if val_end < bytes.len() {
                    val_end += 1; // include closing quote
                    if !seen.iter().any(|k| k == name) {
                        seen.push(name.to_string());
                        out.push_str(&tag[ws_start..val_end]);
                    }
                    i = val_end;
                    continue;
                }
            }
            out.push_str(&tag[ws_start..i]);
        } else {
            let ch = tag[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Apply attribute deduplication across all XML tags in `svg`.
fn sanitize_svg_tags(svg: &str) -> String {
    let mut out = String::with_capacity(svg.len());
    let mut pos = 0;
    while let Some(rel_lt) = svg[pos..].find('<') {
        let lt = pos + rel_lt;
        out.push_str(&svg[pos..lt]);
        if let Some(rel_gt) = svg[lt..].find('>') {
            let gt = lt + rel_gt;
            let tag = &svg[lt..=gt];
            if tag.starts_with("</") || tag.starts_with("<!--") || tag.starts_with("<?") {
                out.push_str(tag);
            } else {
                out.push_str(&deduplicate_tag_attributes(tag));
            }
            pos = gt + 1;
        } else {
            out.push_str(&svg[lt..]);
            return out;
        }
    }
    out.push_str(&svg[pos..]);
    out
}

fn find_svg_start(raw: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(rel) = raw[from..].find("<svg") {
        let at = from + rel;
        let next = raw[at + 4..].chars().next();
        if matches!(next, Some(c) if c.is_whitespace() || c == '>' || c == '/') {
            return Some(at);
        }
        from = at + 4;
    }
    None
}

/// Trim an incomplete `<svg` stream to the last complete tag and close any unclosed XML tags
/// using a full tag stack (matching `ComfyUI-FL-UnlimitedSVG`'s `_close_partial`).
pub fn close_partial_svg(raw: &str) -> String {
    let Some(start) = find_svg_start(raw) else {
        return String::new();
    };
    let slice = &raw[start..];
    let Some(last_gt) = slice.rfind('>') else {
        return String::new();
    };
    let cleaned = sanitize_svg_tags(&slice[..=last_gt]);
    let mut stack: Vec<String> = Vec::new();

    let mut pos = 0;
    while let Some(rel_lt) = cleaned[pos..].find('<') {
        let lt = pos + rel_lt;
        let Some(rel_gt) = cleaned[lt..].find('>') else {
            break;
        };
        let gt = lt + rel_gt;
        let inner = cleaned[lt + 1..gt].trim();
        pos = gt + 1;

        if inner.is_empty() || inner.starts_with('!') || inner.starts_with('?') {
            continue;
        }
        let is_closing = inner.starts_with('/');
        let is_self_closing = !is_closing && inner.ends_with('/');
        if is_self_closing {
            continue;
        }
        let name_part = if is_closing { &inner[1..] } else { inner };
        let name = name_part
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("")
            .trim();
        if name.is_empty() {
            continue;
        }
        if is_closing {
            if let Some(idx) = stack.iter().rposition(|n| n == name) {
                stack.truncate(idx);
            }
        } else {
            stack.push(name.to_string());
        }
    }

    let mut out = cleaned;
    for tag in stack.into_iter().rev() {
        out.push_str("</");
        out.push_str(&tag);
        out.push('>');
    }
    out
}

fn format_coord(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".to_string()
    } else {
        s.to_string()
    }
}

fn parse_root_viewbox(svg: &str) -> Option<[f64; 4]> {
    let tag_end = svg.find('>')?;
    let head = &svg[..tag_end];
    let key = "viewBox=\"";
    let start = head.find(key)? + key.len();
    let end = start + head[start..].find('"')?;
    let nums: Vec<f64> = head[start..end]
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f64>().ok())
        .collect();
    if nums.len() == 4 {
        Some([nums[0], nums[1], nums[2], nums[3]])
    } else {
        None
    }
}

fn set_root_attr(svg: &str, name: &str, value: &str) -> String {
    let Some(tag_end) = svg.find('>') else {
        return svg.to_string();
    };
    let (head, tail) = svg.split_at(tag_end);
    let needle = format!(" {name}=\"");
    if let Some(idx) = head.find(&needle) {
        let vstart = idx + needle.len();
        if let Some(vlen) = head[vstart..].find('"') {
            return format!(
                "{}{}{}{}",
                &head[..vstart],
                value,
                &head[vstart + vlen..],
                tail
            );
        }
    }
    let insert_at = if head.ends_with('/') {
        head.len() - 1
    } else {
        head.len()
    };
    format!(
        "{} {name}=\"{value}\"{}{}",
        &head[..insert_at],
        &head[insert_at..],
        tail
    )
}

/// Crop the model's `1024x1024` canvas `viewBox` to the original placed image area.
pub fn crop_svg_viewbox(svg: &str, placed: (u32, u32, u32, u32), orig_size: (u32, u32)) -> String {
    let [vx, vy, vw, vh] =
        parse_root_viewbox(svg).unwrap_or([0.0, 0.0, MODEL_VIEW_SIZE, MODEL_VIEW_SIZE]);
    let sx = vw / f64::from(CANVAS_SIZE);
    let sy = vh / f64::from(CANVAS_SIZE);
    let (px, py, pw, ph) = placed;
    let vb = format!(
        "{} {} {} {}",
        format_coord(vx + f64::from(px) * sx),
        format_coord(vy + f64::from(py) * sy),
        format_coord(f64::from(pw) * sx),
        format_coord(f64::from(ph) * sy),
    );
    let out = set_root_attr(svg, "viewBox", &vb);
    let out = set_root_attr(&out, "width", &orig_size.0.to_string());
    set_root_attr(&out, "height", &orig_size.1.to_string())
}

/// Extract a valid `<svg>...</svg>` document from raw model output, closing partial tags when
/// truncated, and optionally crop `viewBox` back to the input image bounds.
/// Returns `(svg, is_complete)`.
pub fn extract_and_crop_svg(
    raw: &str,
    placed: (u32, u32, u32, u32),
    orig_size: (u32, u32),
    keep_canvas: bool,
) -> Result<(String, bool), String> {
    let start =
        find_svg_start(raw).ok_or_else(|| "no <svg> element found in output".to_string())?;
    let (extracted, complete) = if let Some(rel_end) = raw[start..].find("</svg>") {
        let span = &raw[start..start + rel_end + "</svg>".len()];
        (sanitize_svg_tags(span), true)
    } else {
        let closed = close_partial_svg(&raw[start..]);
        if closed.is_empty() {
            return Err("incomplete SVG before first complete tag".to_string());
        }
        (closed, false)
    };

    let final_svg = if keep_canvas {
        extracted
    } else {
        crop_svg_viewbox(&extracted, placed, orig_size)
    };
    Ok((final_svg, complete))
}

fn is_white_fill(tag: &str) -> bool {
    let lower = tag.to_ascii_lowercase();
    lower.contains("fill=\"#fff\"")
        || lower.contains("fill=\"#ffffff\"")
        || lower.contains("fill=\"white\"")
        || lower.contains("fill=\"url(#paper)\"")
}

fn tag_d_is_full_rect(tag: &str) -> bool {
    let lower = tag.to_ascii_lowercase();
    // Covers M0 0H1024V1024H0Z and padded variants like M162 0H862V1024H162Z
    lower.contains("v1024") && (lower.contains("h1024") || lower.contains("m0 0"))
}

/// Remove `<defs>...</defs>`, `<g id="background">...</g>`, and full-canvas white background
/// `<rect>` / `<path>` elements so glyph import captures only the foreground glyph geometry.
pub fn strip_canvas_background(svg: &str) -> String {
    let mut work = svg.to_string();

    // Remove <defs>...</defs> blocks so unreferenced helper shapes aren't imported as contours.
    while let Some(ds) = work.find("<defs") {
        if let Some(de_rel) = work[ds..].find("</defs>") {
            work.replace_range(ds..ds + de_rel + "</defs>".len(), "");
        } else {
            break;
        }
    }

    // Remove <g id="background">...</g>
    for needle in ["<g id=\"background\"", "<g id='background'"] {
        while let Some(gs) = work.find(needle) {
            if let Some(ge_rel) = work[gs..].find("</g>") {
                work.replace_range(gs..gs + ge_rel + "</g>".len(), "");
            } else {
                break;
            }
        }
    }

    // Drop standalone full-canvas white background <path .../> or <rect .../> elements.
    let mut out = String::with_capacity(work.len());
    let mut pos = 0;
    while let Some(rel_lt) = work[pos..].find('<') {
        let lt = pos + rel_lt;
        out.push_str(&work[pos..lt]);
        let Some(rel_gt) = work[lt..].find('>') else {
            out.push_str(&work[lt..]);
            return out;
        };
        let gt = lt + rel_gt;
        let tag = &work[lt..=gt];
        let drop_tag = (tag.starts_with("<rect") && is_white_fill(tag))
            || (tag.starts_with("<path") && is_white_fill(tag) && tag_d_is_full_rect(tag));
        if !drop_tag {
            out.push_str(tag);
        }
        pos = gt + 1;
    }
    out.push_str(&work[pos..]);
    out
}

/// Convert an Unlimited-SVG document into normalized font contours scaled to `upm`.
pub fn svg_to_glyph_contours(svg: &str, upm: u16, strip_bg: bool) -> Result<Vec<Contour>, String> {
    let cleaned = if strip_bg {
        strip_canvas_background(svg)
    } else {
        svg.to_string()
    };
    let raw = import_svg_glyph(&cleaned, upm)?;
    let no_overlap = remove_overlap(&raw);
    let source = if no_overlap.is_empty() {
        raw
    } else {
        no_overlap
    };
    Ok(normalize_winding(&source, false))
}

/// Detect potentially active or external SVG constructs before previewing or saving.
pub fn svg_safety_warnings(svg: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    let lower = svg.to_ascii_lowercase();
    for tag in [
        "script",
        "foreignobject",
        "iframe",
        "embed",
        "object",
        "audio",
        "video",
    ] {
        let needle = format!("<{tag}");
        let mut from = 0;
        while let Some(rel) = lower[from..].find(&needle) {
            let after = lower.as_bytes().get(from + rel + needle.len()).copied();
            if matches!(after, Some(b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')) {
                warnings.push(format!("<{tag}> element"));
                break;
            }
            from += rel + needle.len();
        }
    }
    if lower.contains(" on")
        && lower.match_indices(" on").any(|(idx, _)| {
            let rest = &lower[idx + 3..];
            let mut chars = rest.chars().peekable();
            let mut has_name = false;
            while let Some(&c) = chars.peek() {
                if c.is_ascii_alphabetic() {
                    has_name = true;
                    chars.next();
                } else {
                    break;
                }
            }
            has_name && matches!(chars.peek(), Some('='))
        })
    {
        warnings.push("inline event handler".to_string());
    }
    for (attr, quote) in [
        ("href=\"", '"'),
        ("href='", '\''),
        ("xlink:href=\"", '"'),
        ("xlink:href='", '\''),
    ] {
        let mut from = 0;
        while let Some(rel) = lower[from..].find(attr) {
            let vstart = from + rel + attr.len();
            if let Some(vend_rel) = lower[vstart..].find(quote) {
                let val = lower[vstart..vstart + vend_rel].trim();
                if !val.starts_with('#') && !val.starts_with("data:image/") {
                    warnings.push(format!("external href ({val})"));
                    break;
                }
                from = vstart + vend_rel + 1;
            } else {
                break;
            }
        }
    }
    if let Some(idx) = lower.find("url(") {
        let after = lower[idx + 4..]
            .trim_start()
            .trim_start_matches(['"', '\'']);
        if !after.starts_with('#') {
            warnings.push("external url() reference".to_string());
        }
    }
    warnings
}

/// Minimal RFC 4648 standard base64 encoder (avoids adding external crate dependencies).
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn prepares_transparent_non_square_image_with_gray_pad() {
        let mut rgba = RgbaImage::from_pixel(100, 50, Rgba([0, 0, 0, 0]));
        rgba.put_pixel(50, 25, Rgba([20, 40, 60, 255]));
        let mut raw = Vec::new();
        DynamicImage::ImageRgba8(rgba)
            .write_to(&mut Cursor::new(&mut raw), ImageFormat::Png)
            .expect("encode png");

        let prepared = prepare_image_bytes(&raw).expect("prepare");
        assert!(prepared.had_alpha);
        assert_eq!(prepared.orig_size, (100, 50));
        assert_eq!(prepared.placed, (0, 512, 2048, 1024));

        let decoded = image::load_from_memory(&prepared.png_bytes)
            .expect("decode prepared")
            .to_rgb8();
        assert_eq!(decoded.dimensions(), (2048, 2048));
        // Gray padding at top-left corner
        assert_eq!(decoded.get_pixel(0, 0).0, PAD_COLOR);
        // Transparent pixel inside placed area flattened onto white
        assert_eq!(decoded.get_pixel(10, 520).0, [255, 255, 255]);
    }

    #[test]
    fn loop_guard_detects_short_period_repeats() {
        let mut tokens: Vec<i64> = (0..300).collect();
        assert!(!stuck_in_loop(&tokens, 256, 8));
        for _ in 0..140 {
            tokens.extend_from_slice(&[42, 99]);
        }
        assert!(stuck_in_loop(&tokens, 256, 8));
    }

    #[test]
    fn closes_partial_nested_svg_and_dedups_attributes() {
        let raw = r##"prefix <svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024"><defs><linearGradient id="g"><stop offset="0"/></linearGradient></defs><g id="layer1"><path fill="#000" opacity=".9" opacity=".5" d="M100 100H300V300H100Z"/><path d="M50 50"##;
        let (svg, complete) =
            extract_and_crop_svg(raw, (0, 512, 2048, 1024), (100, 50), false).expect("extract");
        assert!(!complete);
        assert!(svg.contains(r##"viewBox="0 256 1024 512""##), "{svg}");
        assert!(svg.contains(r##"width="100" height="50""##), "{svg}");
        assert!(svg.ends_with("</g></svg>"), "{svg}");
        assert_eq!(svg.matches("opacity=").count(), 1, "{svg}");
    }

    #[test]
    fn strips_background_and_imports_glyph_contours() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512" viewBox="0 0 1024 1024"><defs><path id="helper" d="M0 0H10V10Z"/></defs><g id="background"><path fill="#fff" d="M0 0H1024V1024H0Z"/></g><g id="glyph"><path fill="#111" d="M200 100H800V900H200Z"/></g></svg>"##;
        let contours = svg_to_glyph_contours(svg, 1000, true).expect("contours");
        assert_eq!(contours.len(), 1);
    }

    #[test]
    fn detects_unsafe_svg_constructs() {
        let safe = "<svg><path fill=\"url(#g)\" d=\"M0 0\"/></svg>";
        assert!(svg_safety_warnings(safe).is_empty());
        let bad = "<svg><script>x()</script><rect onclick=\"y()\"/><image href='https://example.com/a.png'/></svg>";
        let warnings = svg_safety_warnings(bad);
        assert_eq!(warnings.len(), 3, "{warnings:?}");
    }
}
