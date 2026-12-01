//! License-safe renaming for subsetted fonts: rewrites `name` table records
//! and `CFF ` table strings when redistributing a subset of an OFL font with
//! Reserved Font Names (or UFL / Apache 2.0), preserving copyright/notice IDs.

use std::collections::BTreeMap;
use std::ops::Range;

use write_fonts::from_obj::ToOwnedTable;
use write_fonts::read::{FontRef, TableProvider};
use write_fonts::tables::name::{Name, NameRecord};
use write_fonts::types::{NameId, Tag};
use write_fonts::FontBuilder;

use super::subset_cff::{self, CffNames};

/// The license of the upstream font, which decides how a subset is named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubsetLicence {
    /// SIL Open Font License, with its Reserved Font Names (may be empty).
    Ofl { reserved_names: Vec<String> },
    /// Ubuntu Font Licence 1.0.
    Ufl,
    /// Apache 2.0.
    Apache,
}

/// Metadata needed to rename a subset safely for its license.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubsetNaming {
    pub licence: SubsetLicence,
    pub family_name: String,
    /// Short deterministic identifier (e.g. first 8 bytes of upstream SHA-256).
    pub hash_tag: u64,
}

impl SubsetNaming {
    pub fn from_sha256_bytes(
        licence: SubsetLicence,
        family_name: impl Into<String>,
        sha256: &[u8],
    ) -> Self {
        let mut buf = [0u8; 8];
        let len = sha256.len().min(8);
        buf[..len].copy_from_slice(&sha256[..len]);
        Self {
            licence,
            family_name: family_name.into(),
            hash_tag: u64::from_be_bytes(buf) % 1_000_000_000,
        }
    }
}

const FAMILY_IDS: [u16; 3] = [1, 16, 21];
const FULL_IDS: [u16; 2] = [4, 18];
const PS_ID: u16 = 6;
const UNIQUE_ID: u16 = 3;
const DROPPED_IDS: [u16; 3] = [19, 20, 25];
const STYLE_IDS: [u16; 3] = [2, 17, 22];
const DESCRIPTION_ID: u16 = 10;
const MAX_PS_LEN: usize = 63;
const CFF: Tag = Tag::new(b"CFF ");

struct NewNames {
    family: String,
    full: String,
    ps: String,
    instance_ps: BTreeMap<u16, String>,
    notice: Option<String>,
    banned: Banned,
}

/// Rewrites the `name` table (and `CFF ` names if present) of `sfnt`.
pub fn rename_subset_sfnt(sfnt: &[u8], naming: &SubsetNaming) -> Result<Vec<u8>, String> {
    let font = FontRef::new(sfnt).map_err(|e| format!("cannot read subset font: {e}"))?;
    let mut name: Name = font
        .name()
        .map_err(|e| format!("missing name table: {e}"))?
        .to_owned_table();
    let new = new_names(&font, &name, naming)?;

    let mut records: Vec<NameRecord> = name
        .name_record
        .iter()
        .filter_map(|rec| {
            let string = new_string(rec.name_id.to_u16(), rec.string.as_str(), &new)?;
            let mut rec = rec.clone();
            rec.string = string.into();
            Some(rec)
        })
        .collect();
    if let Some(notice) = &new.notice {
        if !records.iter().any(|r| r.name_id.to_u16() == DESCRIPTION_ID) {
            records.push(NameRecord::new(
                3,
                1,
                0x409,
                NameId::new(DESCRIPTION_ID),
                notice.clone().into(),
            ));
        }
    }
    records.sort();
    records.dedup_by(|a, b| {
        (a.platform_id, a.encoding_id, a.language_id, a.name_id)
            == (b.platform_id, b.encoding_id, b.language_id, b.name_id)
    });
    name.name_record = records;

    let mut builder = FontBuilder::new();
    builder
        .add_table(&name)
        .map_err(|e| format!("cannot build name table: {e}"))?;
    if let Some(data) = font.table_data(CFF) {
        let names = CffNames {
            ps: &new.ps,
            full: &new.full,
            family: &new.family,
            banned: &new.banned,
        };
        builder.add_raw(CFF, subset_cff::rename(data.as_bytes(), &names)?);
    }
    Ok(builder.copy_missing_tables(font).build())
}

fn new_string(id: u16, old: &str, new: &NewNames) -> Option<String> {
    if FAMILY_IDS.contains(&id) {
        Some(new.family.clone())
    } else if FULL_IDS.contains(&id) {
        Some(new.full.clone())
    } else if id == PS_ID || id == UNIQUE_ID {
        Some(new.ps.clone())
    } else if DROPPED_IDS.contains(&id) {
        None
    } else if let Some(ps) = new.instance_ps.get(&id) {
        Some(ps.clone())
    } else if id == DESCRIPTION_ID && new.notice.is_some() {
        new.notice.clone()
    } else if id == 0 || (7..=14).contains(&id) {
        Some(old.to_owned())
    } else if STYLE_IDS.contains(&id) || id >= 256 {
        Some(style_part(old, &new.banned).unwrap_or_else(|| {
            if id == 2 {
                "Regular".to_owned()
            } else {
                format!("Style {id}")
            }
        }))
    } else {
        Some(new.banned.replace(old, &new.family))
    }
}

fn style_part(old: &str, banned: &Banned) -> Option<String> {
    if !banned.found_in(old) {
        return Some(old.to_owned());
    }
    let rest = banned.replace(old, "");
    let rest = rest.split_whitespace().collect::<Vec<_>>().join(" ");
    let rest = rest.trim_matches(|c: char| c.is_whitespace() || "-_,;:".contains(c));
    (!rest.is_empty() && !banned.found_in(rest)).then(|| rest.to_owned())
}

fn new_names(font: &FontRef, name: &Name, naming: &SubsetNaming) -> Result<NewNames, String> {
    let n = naming.hash_tag;
    let reserved: Vec<&str> = match &naming.licence {
        SubsetLicence::Ofl { reserved_names } => reserved_names
            .iter()
            .flat_map(|s| words(s).chain([s.as_str()]))
            .collect(),
        SubsetLicence::Ufl | SubsetLicence::Apache => Vec::new(),
    };
    let rfn = Banned::new(reserved.iter().copied());
    let banned = banned_names(font, name, naming, &reserved);

    let ufl = naming.licence == SubsetLicence::Ufl;
    let raw_style = english(name, 17).or_else(|| english(name, 2));
    let (family, ps) = if ufl {
        let orig_ps = source_ps(name, PS_ID, naming, raw_style.as_deref());
        (
            format!("{} derivative CFF{n}", naming.family_name),
            derivative_ps(&orig_ps, n),
        )
    } else {
        (format!("CFFSub {n}"), format!("CFFSub-{n}"))
    };
    let style = raw_style
        .and_then(|s| style_part(&s, &banned))
        .filter(|s| s != "Regular");
    let full = match style {
        Some(style) => format!("{family} {style}"),
        None => family.clone(),
    };
    let instance_ps = instance_ps_names(font, name, naming, &banned);
    let notice = (naming.licence == SubsetLicence::Apache).then(|| {
        format!(
            "Subset of {}, generated by Cosmic Font Foundry",
            naming.family_name
        )
    });

    for s in [&family, &full, &ps]
        .into_iter()
        .chain(instance_ps.values())
    {
        if rfn.found_in(s) {
            return Err(format!(
                "generated name {s:?} contains a Reserved Font Name"
            ));
        }
    }
    Ok(NewNames {
        family,
        full,
        ps,
        instance_ps,
        notice,
        banned,
    })
}

fn banned_names(font: &FontRef, name: &Name, naming: &SubsetNaming, reserved: &[&str]) -> Banned {
    let ps = english(name, PS_ID).unwrap_or_default();
    let ps_family = ps.split('-').next().unwrap_or_default().to_owned();
    let cff = font
        .table_data(CFF)
        .and_then(|data| subset_cff::family_names(data.as_bytes()).ok())
        .unwrap_or_default();
    let family: Vec<String> = [
        Some(naming.family_name.clone()),
        english(name, 16).or_else(|| english(name, 1)),
        Some(ps_family),
    ]
    .into_iter()
    .flatten()
    .chain(cff)
    .collect();
    Banned::new(
        reserved
            .iter()
            .copied()
            .chain(family.iter().map(String::as_str)),
    )
}

fn source_ps(name: &Name, id: u16, naming: &SubsetNaming, style: Option<&str>) -> String {
    english(name, id)
        .filter(|ps| !ps_chars(ps, MAX_PS_LEN).is_empty())
        .unwrap_or_else(|| match style {
            Some(style) if !ps_chars(style, MAX_PS_LEN).is_empty() => {
                format!("{}-{}", ps_chars(&naming.family_name, MAX_PS_LEN), style)
            }
            _ => naming.family_name.clone(),
        })
}

fn instance_ps_names(
    font: &FontRef,
    name: &Name,
    naming: &SubsetNaming,
    banned: &Banned,
) -> BTreeMap<u16, String> {
    let Ok(fvar) = font.fvar() else {
        return BTreeMap::new();
    };
    let Ok(instances) = fvar.instances() else {
        return BTreeMap::new();
    };
    let n = naming.hash_tag;
    let mut out = BTreeMap::new();
    for (i, inst) in instances.iter().enumerate() {
        let Ok(inst) = inst else { continue };
        let Some(id) = inst.post_script_name_id.filter(|id| id.to_u16() != 0xffff) else {
            continue;
        };
        let style = english(name, inst.subfamily_name_id.to_u16());
        let ps = if naming.licence == SubsetLicence::Ufl {
            derivative_ps(&source_ps(name, id.to_u16(), naming, style.as_deref()), n)
        } else {
            let style = style
                .and_then(|s| style_part(&s, banned))
                .unwrap_or_default();
            let ps = ps_chars(&format!("CFFSub-{n}-{style}"), MAX_PS_LEN);
            if banned.found_in(&ps) {
                format!("CFFSub-{n}-{i}")
            } else {
                ps
            }
        };
        out.insert(id.to_u16(), ps);
    }
    out
}

fn derivative_ps(ps: &str, n: u64) -> String {
    let suffix = format!("-derivativeCFF{n}");
    let base = ps_chars(ps, MAX_PS_LEN - suffix.len());
    format!("{base}{suffix}")
}

fn ps_chars(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| c.is_ascii_graphic() && !"[](){}<>/%".contains(*c))
        .take(max)
        .collect()
}

fn english(name: &Name, id: u16) -> Option<String> {
    let mut matching = name.name_record.iter().filter(|r| r.name_id.to_u16() == id);
    let first = matching.clone().next()?;
    let best = matching
        .find(|r| r.platform_id == 3 && r.language_id == 0x409)
        .unwrap_or(first);
    Some(best.string.as_str().to_owned())
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
}

const MIN_SUBSTRING: usize = 3;

#[derive(Debug, Default)]
pub(crate) struct Banned(Vec<Vec<char>>);

impl Banned {
    pub(crate) fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let mut folded: Vec<Vec<char>> = names
            .into_iter()
            .map(|s| fold(s).0)
            .filter(|f| !f.is_empty())
            .collect();
        folded.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        folded.dedup();
        Self(folded)
    }

    pub(crate) fn found_in(&self, s: &str) -> bool {
        !self.matches(s).is_empty()
    }

    pub(crate) fn replace(&self, s: &str, with: &str) -> String {
        let mut out = String::new();
        let mut at = 0;
        for range in self.matches(s) {
            out.push_str(&s[at..range.start.max(at)]);
            out.push_str(with);
            at = range.end.max(at);
        }
        out.push_str(&s[at..]);
        out
    }

    fn matches(&self, s: &str) -> Vec<Range<usize>> {
        let (chars, spans) = fold(s);
        let mut taken = vec![false; chars.len()];
        let mut out = Vec::new();
        for name in &self.0 {
            let mut i = 0;
            while i + name.len() <= chars.len() {
                let end = i + name.len();
                let range = spans[i].start..spans[end - 1].end;
                if chars[i..end] == name[..]
                    && !taken[i..end].contains(&true)
                    && (name.len() >= MIN_SUBSTRING || whole_word(s, &range))
                {
                    taken[i..end].fill(true);
                    out.push(range);
                    i = end;
                } else {
                    i += 1;
                }
            }
        }
        out.sort_by_key(|r| r.start);
        out
    }
}

fn fold(s: &str) -> (Vec<char>, Vec<Range<usize>>) {
    let mut chars = Vec::new();
    let mut spans = Vec::new();
    for (at, c) in s.char_indices().filter(|(_, c)| c.is_alphanumeric()) {
        for lower in c.to_lowercase() {
            chars.push(lower);
            spans.push(at..at + c.len_utf8());
        }
    }
    (chars, spans)
}

fn whole_word(s: &str, range: &Range<usize>) -> bool {
    !s[..range.start]
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric)
        && !s[range.end..]
            .chars()
            .next()
            .is_some_and(char::is_alphanumeric)
}

#[cfg(test)]
mod tests {
    use super::{style_part, Banned};

    #[test]
    fn banned_names_match_across_case_and_separators() {
        let banned = Banned::new(["ABeeZee", "Roboto Flex", "PT"]);
        assert!(banned.found_in("ABeeZeeBold"));
        assert!(banned.found_in("roboto-flex"));
        assert!(!banned.found_in("Script"));
        assert!(banned.found_in("PT Serif"));
        assert_eq!(
            style_part("Roboto Flex Bold", &banned).as_deref(),
            Some("Bold")
        );
        assert_eq!(
            style_part("ABeeZee-Italic", &banned).as_deref(),
            Some("Italic")
        );
        assert_eq!(style_part("ABeeZee", &banned), None);
        assert_eq!(
            banned.replace("Version 1.0; ABeeZee", "CFFSub 1"),
            "Version 1.0; CFFSub 1"
        );
    }
}
