//! Pure-Rust WOFF2 encoder (<https://www.w3.org/TR/WOFF2/>) with the null transform:
//! every table is stored as-is and the concatenated table data is one Brotli
//! stream. Single sfnt input only; font collections are rejected.

use brotli::enc::backward_references::BrotliEncoderMode;
use brotli::enc::BrotliEncoderParams;

/// Brotli effort for the WOFF2 output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Woff2Quality {
    /// Quality 11, for static/design-kit exports.
    Static,
    /// Quality 5, for fast on-demand previews (~5% larger, ~20x faster).
    OnDemand,
}

/// Known table tags in WOFF2 directory-flag order (index = flag value).
const KNOWN_TAGS: [&[u8; 4]; 63] = [
    b"cmap", b"head", b"hhea", b"hmtx", b"maxp", b"name", b"OS/2", b"post", b"cvt ", b"fpgm",
    b"glyf", b"loca", b"prep", b"CFF ", b"VORG", b"EBDT", b"EBLC", b"gasp", b"hdmx", b"kern",
    b"LTSH", b"PCLT", b"VDMX", b"vhea", b"vmtx", b"BASE", b"GDEF", b"GPOS", b"GSUB", b"EBSC",
    b"JSTF", b"MATH", b"CBDT", b"CBLC", b"COLR", b"CPAL", b"SVG ", b"sbix", b"acnt", b"avar",
    b"bdat", b"bloc", b"bsln", b"cvar", b"fdsc", b"feat", b"fmtx", b"fvar", b"gvar", b"hsty",
    b"just", b"lcar", b"mort", b"morx", b"opbd", b"prop", b"trak", b"Zapf", b"Silf", b"Glat",
    b"Gloc", b"Feat", b"Sill",
];

const HEADER_LEN: usize = 48;
/// Null-transform version for glyf and loca (version 0 is the real transform).
const NULL_TRANSFORM_GLYF_LOCA: u8 = 3;

struct Table<'a> {
    tag: [u8; 4],
    data: &'a [u8],
}

fn be16(b: &[u8], at: usize) -> Result<u16, String> {
    let s = b
        .get(at..at + 2)
        .ok_or_else(|| "truncated SFNT header/table".to_string())?;
    Ok(u16::from_be_bytes([s[0], s[1]]))
}

fn be32(b: &[u8], at: usize) -> Result<u32, String> {
    let s = b
        .get(at..at + 4)
        .ok_or_else(|| "truncated SFNT header/table".to_string())?;
    Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn parse_tables(sfnt: &[u8]) -> Result<Vec<Table<'_>>, String> {
    if sfnt.len() < 12 || &sfnt[..4] == b"ttcf" {
        return Err("input is not a single-face SFNT font".into());
    }
    let flavor = &sfnt[0..4];
    let valid_flavor = flavor == [0x00, 0x01, 0x00, 0x00] || flavor == b"OTTO" || flavor == b"true";
    if !valid_flavor {
        return Err("only single-face TTF/OTF SFNT fonts can be converted to WOFF2".into());
    }
    let num = usize::from(be16(sfnt, 4)?);
    if num == 0 {
        return Err("SFNT font has zero tables".into());
    }
    let mut tables: Vec<Table> = Vec::with_capacity(num);
    for i in 0..num {
        let rec = 12 + 16 * i;
        let tag: [u8; 4] = sfnt
            .get(rec..rec + 4)
            .ok_or_else(|| "truncated SFNT table directory".to_string())?
            .try_into()
            .map_err(|_| "truncated SFNT table tag".to_string())?;
        let offset = be32(sfnt, rec + 8)? as usize;
        let length = be32(sfnt, rec + 12)? as usize;
        let end = offset
            .checked_add(length)
            .ok_or_else(|| "SFNT table bounds overflow".to_string())?;
        let data = sfnt
            .get(offset..end)
            .ok_or_else(|| format!("truncated SFNT table {}", String::from_utf8_lossy(&tag)))?;
        if tables.iter().any(|t| t.tag == tag) {
            return Err(format!(
                "SFNT has duplicate {} tables",
                String::from_utf8_lossy(&tag)
            ));
        }
        tables.push(Table { tag, data });
    }
    // Directory order is by tag; glyf must be immediately followed by loca.
    tables.sort_by_key(|t| t.tag);
    if let Some(l) = tables.iter().position(|t| &t.tag == b"loca") {
        if let Some(g) = tables.iter().position(|t| &t.tag == b"glyf") {
            let loca = tables.remove(l);
            let g = if l < g { g - 1 } else { g };
            tables.insert(g + 1, loca);
        }
    }
    Ok(tables)
}

fn push_base128(out: &mut Vec<u8>, mut v: u32) {
    let mut buf = [0u8; 5];
    let mut n = 0;
    loop {
        buf[n] = (v & 0x7f) as u8;
        n += 1;
        v >>= 7;
        if v == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        out.push(buf[i] | if i == 0 { 0 } else { 0x80 });
    }
}

fn padded(n: usize) -> usize {
    (n + 3) & !3
}

/// Converts a single SFNT (`.ttf` or `.otf`) binary into a WOFF2 web font container.
pub fn sfnt_to_woff2(sfnt: &[u8], quality: Woff2Quality) -> Result<Vec<u8>, String> {
    let tables = parse_tables(sfnt)?;

    let mut directory = Vec::new();
    let mut raw = Vec::new();
    let mut sfnt_size = 12 + 16 * tables.len();
    for t in &tables {
        let len = u32::try_from(t.data.len()).map_err(|_| "SFNT table too large for WOFF2")?;
        let null_version = if matches!(&t.tag, b"glyf" | b"loca") {
            NULL_TRANSFORM_GLYF_LOCA
        } else {
            0
        };
        match KNOWN_TAGS.iter().position(|k| **k == t.tag) {
            Some(i) => directory.push(i as u8 | (null_version << 6)),
            None => {
                directory.push(63 | (null_version << 6));
                directory.extend_from_slice(&t.tag);
            }
        }
        push_base128(&mut directory, len);
        raw.extend_from_slice(t.data);
        sfnt_size += padded(t.data.len());
    }
    let total_sfnt_size = u32::try_from(sfnt_size).map_err(|_| "SFNT too large for WOFF2")?;

    let params = BrotliEncoderParams {
        quality: match quality {
            Woff2Quality::Static => 11,
            Woff2Quality::OnDemand => 5,
        },
        lgwin: 22,
        mode: BrotliEncoderMode::BROTLI_MODE_FONT,
        size_hint: raw.len(),
        ..Default::default()
    };
    let mut compressed = Vec::new();
    brotli::BrotliCompress(&mut raw.as_slice(), &mut compressed, &params)
        .map_err(|e| format!("Brotli compression failed: {e}"))?;
    let compressed_len =
        u32::try_from(compressed.len()).map_err(|_| "compressed WOFF2 exceeds 4 GB")?;

    let length = padded(HEADER_LEN + directory.len() + compressed.len());
    let mut out = Vec::with_capacity(length);
    out.extend_from_slice(b"wOF2");
    out.extend_from_slice(&sfnt[..4]); // flavor
    out.extend_from_slice(
        &u32::try_from(length)
            .map_err(|_| "WOFF2 exceeds 4 GB")?
            .to_be_bytes(),
    );
    out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // reserved
    out.extend_from_slice(&total_sfnt_size.to_be_bytes());
    out.extend_from_slice(&compressed_len.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes()); // major version
    out.extend_from_slice(&0u16.to_be_bytes()); // minor version
    out.extend_from_slice(&[0; 20]); // meta and private block offsets and sizes
    out.extend_from_slice(&directory);
    out.extend_from_slice(&compressed);
    out.resize(length, 0);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn encodes_fixture_ttf_to_valid_woff2() {
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/GochiHand-Regular.ttf");
        let sfnt = std::fs::read(&fixture).expect("fixture font readable");
        let tables = parse_tables(&sfnt).unwrap();
        for quality in [Woff2Quality::Static, Woff2Quality::OnDemand] {
            let woff2 = sfnt_to_woff2(&sfnt, quality).expect("woff2 conversion should succeed");
            assert_eq!(&woff2[0..4], b"wOF2");
            assert_eq!(&woff2[4..8], &sfnt[0..4]);
            assert_eq!(be32(&woff2, 8).unwrap() as usize, woff2.len());
            assert_eq!(woff2.len() % 4, 0);
            assert_eq!(usize::from(be16(&woff2, 12).unwrap()), tables.len());
            assert!(woff2.len() < sfnt.len());
        }
    }

    #[test]
    fn loca_follows_glyf() {
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/GochiHand-Regular.ttf");
        let sfnt = std::fs::read(&fixture).expect("fixture font readable");
        let tables = parse_tables(&sfnt).unwrap();
        let g = tables.iter().position(|t| &t.tag == b"glyf").unwrap();
        assert_eq!(&tables[g + 1].tag, b"loca");
    }

    #[test]
    fn base128_encodes_per_spec() {
        for (v, bytes) in [
            (0u32, &[0u8][..]),
            (63, &[63]),
            (128, &[0x81, 0]),
            (0x3fff, &[0xff, 0x7f]),
        ] {
            let mut out = Vec::new();
            push_base128(&mut out, v);
            assert_eq!(out, bytes);
        }
    }

    #[test]
    fn rejects_invalid_or_collection_sfnt() {
        assert!(sfnt_to_woff2(b"not a font", Woff2Quality::OnDemand).is_err());
        assert!(sfnt_to_woff2(
            b"ttcf\x00\x01\x00\x00\x00\x00\x00\x00",
            Woff2Quality::OnDemand
        )
        .is_err());
    }
}
