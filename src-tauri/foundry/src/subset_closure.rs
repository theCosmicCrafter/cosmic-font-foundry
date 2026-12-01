//! Shaping closure, canonical codepoint range formatting/parsing, and default
//! preview instance selection for variable fonts.

use std::collections::BTreeSet;
use std::fmt::Write;

use skrifa::raw::tables::head::MacStyle;
use skrifa::raw::tables::os2::SelectionFlags;
use skrifa::raw::TableProvider;
use skrifa::{FontRef, MetadataProvider};
use unicode_normalization::char::decompose_compatible;

/// Characters every subset carries: space, ZWNJ, ZWJ, and the dotted circle
/// (which shapers insert for unbased combining marks).
pub const ALWAYS_INCLUDED_CODEPOINTS: [u32; 4] = [0x20, 0x200c, 0x200d, 0x25cc];

/// Expands `codepoints` with their NFKD compatibility decompositions plus
/// [`ALWAYS_INCLUDED_CODEPOINTS`], so decomposed scripts and combining marks
/// shape cleanly after subsetting.
pub fn shaping_closure(codepoints: impl IntoIterator<Item = u32>) -> BTreeSet<u32> {
    let mut set: BTreeSet<u32> = ALWAYS_INCLUDED_CODEPOINTS.into_iter().collect();
    for cp in codepoints {
        set.insert(cp);
        if let Some(c) = char::from_u32(cp) {
            decompose_compatible(c, |d| {
                set.insert(u32::from(d));
            });
        }
    }
    set
}

/// Expands `text` characters into a shaping-safe codepoint set.
pub fn text_shaping_closure(text: &str) -> BTreeSet<u32> {
    shaping_closure(
        text.chars()
            .map(u32::from)
            .filter(|&cp| is_allowed_codepoint(cp)),
    )
}

/// Whether a codepoint may appear in a canonical subset range list
/// (excludes C0 controls, DEL, C1 controls, and UTF-16 surrogates).
pub fn is_allowed_codepoint(cp: u32) -> bool {
    !(cp < 0x20 || (0x7f..=0x9f).contains(&cp) || (0xd800..=0xdfff).contains(&cp) || cp > 0x10ffff)
}

/// Formats a sorted codepoint set in canonical compact form (e.g. `20,41-5a,e9`).
pub fn format_codepoint_ranges(set: &BTreeSet<u32>) -> String {
    let mut out = String::new();
    let mut iter = set.iter().copied().peekable();
    while let Some(first) = iter.next() {
        let mut last = first;
        while iter.peek() == Some(&(last + 1)) {
            last += 1;
            iter.next();
        }
        if !out.is_empty() {
            out.push(',');
        }
        if last == first {
            let _ = write!(out, "{first:x}");
        } else {
            let _ = write!(out, "{first:x}-{last:x}");
        }
    }
    out
}

/// Parses a hex codepoint range string such as `"20,41-5a,e9"` into sorted,
/// deduplicated, allowed codepoints.
pub fn parse_codepoint_ranges(s: &str) -> Result<BTreeSet<u32>, String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut set = BTreeSet::new();
    for item in trimmed.split(',') {
        let item = item.trim();
        if item.is_empty() {
            return Err("empty codepoint range item".into());
        }
        let (first, last) = match item.split_once('-') {
            Some((a, b)) => (parse_hex_cp(a)?, parse_hex_cp(b)?),
            None => {
                let cp = parse_hex_cp(item)?;
                (cp, cp)
            }
        };
        if last < first {
            return Err(format!("reversed codepoint range '{item}'"));
        }
        for cp in first..=last {
            if !is_allowed_codepoint(cp) {
                return Err(format!("disallowed codepoint U+{cp:04X}"));
            }
            set.insert(cp);
        }
    }
    Ok(set)
}

fn parse_hex_cp(s: &str) -> Result<u32, String> {
    let s = s.trim().trim_start_matches("U+").trim_start_matches("u+");
    if s.is_empty() || s.len() > 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid hex codepoint '{s}'"));
    }
    u32::from_str_radix(s, 16).map_err(|_| format!("invalid hex codepoint '{s}'"))
}

/// Picks the default preview named instance coordinates for a variable font:
/// `"Italic"` when the font's italic bits or named instances indicate italic,
/// otherwise `"Regular"`, or empty if neither is present (meaning axis defaults).
pub fn default_preview_instance(font: &FontRef) -> Vec<(String, f32)> {
    let axes = font.axes();
    if axes.is_empty() {
        return Vec::new();
    }
    let instances = font.named_instances();
    let subfamilies: Vec<String> = instances
        .iter()
        .map(|inst| {
            font.localized_strings(inst.subfamily_name_id())
                .english_or_first()
                .map(|s| s.to_string().trim().to_owned())
                .unwrap_or_default()
        })
        .collect();
    let italic_flag = font
        .os2()
        .is_ok_and(|os2| os2.fs_selection().contains(SelectionFlags::ITALIC))
        || font
            .head()
            .is_ok_and(|head| head.mac_style().contains(MacStyle::ITALIC));
    let Some(idx) = pick_list_instance(&subfamilies, italic_flag) else {
        return Vec::new();
    };
    let Some(inst) = instances.get(idx) else {
        return Vec::new();
    };
    axes.iter()
        .map(|a| a.tag().to_string())
        .zip(inst.user_coords())
        .collect()
}

fn pick_list_instance(subfamilies: &[String], italic_flag: bool) -> Option<usize> {
    let italic = italic_flag
        || (!subfamilies.is_empty() && subfamilies.iter().all(|s| s.ends_with("Italic")));
    let find = |name: &str| subfamilies.iter().position(|s| s == name);
    italic
        .then(|| find("Italic"))
        .flatten()
        .or_else(|| find("Regular"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closure_includes_nfkd_and_always_set() {
        // U+00E9 ('é') decomposes to 'e' (0x65) + combining acute (0x301)
        let set = text_shaping_closure("é");
        assert!(set.contains(&0x00e9));
        assert!(set.contains(&0x0065));
        assert!(set.contains(&0x0301));
        for cp in ALWAYS_INCLUDED_CODEPOINTS {
            assert!(set.contains(&cp));
        }
    }

    #[test]
    fn codepoint_ranges_round_trip() {
        let parsed = parse_codepoint_ranges("20,41-5a,e9").unwrap();
        assert_eq!(format_codepoint_ranges(&parsed), "20,41-5a,e9");
        assert!(parse_codepoint_ranges("5a-41").is_err());
        assert!(parse_codepoint_ranges("d800").is_err());
    }

    #[test]
    fn list_instance_prefers_italic_in_italic_fonts() {
        let upright: Vec<String> = ["Thin", "Regular", "Bold", "Italic"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(pick_list_instance(&upright, false), Some(1));
        assert_eq!(pick_list_instance(&upright, true), Some(3));
    }
}
