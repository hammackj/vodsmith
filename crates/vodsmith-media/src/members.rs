//! Channel members for the outro's credit roll, from
//! YouTube's "Your members" CSV export.
//!
//! The export's columns are Member, Link to profile, Current level, Total
//! time on level (months), Total time as member (months), Last update, Last
//! update timestamp, Price version timestamp and Price. Only Member (the
//! name), Current level (the tier) and Price (`$4.99`, which orders the
//! tiers) are used.
//!
//! The roll is a snapshot: whoever is in the export, at the tier they hold
//! in it. Tiers go by price, highest first; names alphabetically within a
//! tier, ignoring case. Several labelled exports can be combined (newest
//! first): a member is credited in the first section they appear in.
//! Lapsed members are never marked as such.

use std::path::{Path, PathBuf};

use vodsmith_core::textblock::{
    FontSource, Roll, RollWindow, Shadow, TextBlock, TextLine, TextStyle,
};

use crate::error::{MediaError, Result};

/// One row of the export.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub name: String,
    pub tier: String,
    /// The tier's price (`$4.99` is 4.99); 0 when missing.
    pub price: f64,
}

/// The members of one tier, sorted.
#[derive(Clone, Debug, PartialEq)]
pub struct Tier {
    pub name: String,
    pub price: f64,
    pub members: Vec<String>,
}

/// A labelled export (`None`: no header, the usual single snapshot).
#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub label: Option<String>,
    pub tiers: Vec<Tier>,
}

impl Section {
    pub fn count(&self) -> usize {
        self.tiers.iter().map(|t| t.members.len()).sum()
    }
}

/// Splits CSV text into rows of fields (RFC 4180: quoted fields may hold
/// commas, quotes as `""` and line breaks).
fn rows(text: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    field.push('"');
                    chars.next();
                }
                '"' => quoted = false,
                _ => field.push(c),
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                out.push(std::mem::take(&mut row));
            }
            _ => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        out.push(row);
    }
    out
}

/// A name as the roll shows it: fullwidth and curly quotes made ASCII,
/// whitespace trimmed.
pub fn clean_name(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{FF07}' | '\u{2018}' | '\u{2019}' | '\u{02BC}' => '\'',
            '\u{FF02}' | '\u{201C}' | '\u{201D}' => '"',
            _ => c,
        })
        .collect::<String>()
        .trim()
        .to_string()
}

fn price_of(s: &str) -> f64 {
    let digits: String = s
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    digits.parse().unwrap_or(0.0)
}

/// Reads an export. Rows without a name are skipped; a missing column is an
/// error that names it.
pub fn parse(text: &str) -> Result<Vec<Member>> {
    let mut rows = rows(text).into_iter();
    let header = rows
        .next()
        .ok_or_else(|| MediaError::Invalid("the members file is empty".into()))?;
    let col = |name: &str| {
        header
            .iter()
            .position(|h| h.trim().eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                MediaError::Invalid(format!(
                    "the members file has no {name:?} column; is it YouTube's \"Your members\" export?"
                ))
            })
    };
    let (name, tier, price) = (col("Member")?, col("Current level")?, col("Price")?);
    let mut out = Vec::new();
    for r in rows {
        let get = |i: usize| r.get(i).map(String::as_str).unwrap_or("");
        let n = clean_name(get(name));
        if n.is_empty() {
            continue;
        }
        out.push(Member {
            name: n,
            tier: get(tier).trim().to_string(),
            price: price_of(get(price)),
        });
    }
    Ok(out)
}

/// Reads an export file.
pub fn read(path: &Path) -> Result<Vec<Member>> {
    let text = std::fs::read_to_string(path).map_err(|e| MediaError::io(path, e))?;
    parse(&text)
}

/// Groups members by tier: highest price first (ties by tier name), names
/// alphabetically ignoring case. A name listed twice is credited once.
pub fn tiers(members: &[Member]) -> Vec<Tier> {
    let mut tiers: Vec<Tier> = Vec::new();
    for m in members {
        let t = match tiers.iter_mut().position(|t| t.name == m.tier) {
            Some(i) => &mut tiers[i],
            None => {
                tiers.push(Tier {
                    name: m.tier.clone(),
                    price: m.price,
                    members: Vec::new(),
                });
                tiers.last_mut().expect("just pushed")
            }
        };
        t.price = t.price.max(m.price);
        if !t.members.iter().any(|n| n.eq_ignore_ascii_case(&m.name)) {
            t.members.push(m.name.clone());
        }
    }
    for t in &mut tiers {
        t.members
            .sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then(a.cmp(b)));
    }
    tiers.sort_by(|a, b| {
        b.price
            .partial_cmp(&a.price)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.name.cmp(&b.name))
    });
    tiers
}

/// Labelled exports, newest first, as sections: each member is credited in
/// the first section that lists them; empty sections are dropped.
pub fn sections(exports: &[(Option<String>, Vec<Member>)]) -> Vec<Section> {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for (label, members) in exports {
        let fresh: Vec<Member> = members
            .iter()
            .filter(|m| !seen.contains(&m.name.to_lowercase()))
            .cloned()
            .collect();
        seen.extend(fresh.iter().map(|m| m.name.to_lowercase()));
        let section = Section {
            label: label.clone(),
            tiers: tiers(&fresh),
        };
        if section.count() > 0 {
            out.push(section);
        }
    }
    out
}

/// The outro's styles: TikTok Sans, white names, gold bold
/// headers, the 2 px outline and the soft drop shadow.
pub struct RollStyle {
    pub font: FontSource,
    pub heading: String,
}

/// The font a new outro's text starts in: the default font (Settings),
/// else TikTok Sans as in the Kdenlive outro.
pub fn default_family() -> String {
    crate::library::default_font().unwrap_or_else(|| "TikTok Sans".into())
}

impl Default for RollStyle {
    fn default() -> RollStyle {
        RollStyle {
            font: FontSource::Family(default_family()),
            heading: "THANK YOU TO OUR MEMBERS".into(),
        }
    }
}

const GOLD: [u8; 4] = [242, 193, 78, 255];

/// The roll's text block for `sections`: the heading, then per section an
/// optional `—  LABEL  —` header, then each tier's `—  TIER  —` header and
/// its names.
pub fn roll_block(sections: &[Section], style: &RollStyle) -> TextBlock {
    let base = TextStyle {
        font: style.font.clone(),
        weight: 400,
        size: 44.0,
        colour: [255, 255, 255, 255],
        tracking: 0.0,
        outline: Some((2.0, [0, 0, 0, 190])),
        shadow: Some(Shadow {
            offset: (3.0, 4.0),
            blur: 14.0,
            colour: [0, 0, 0, 0xc8],
        }),
    };
    let gold = |size: f64, tracking: f64| TextStyle {
        weight: 700,
        size,
        colour: GOLD,
        tracking,
        ..base.clone()
    };
    // Styles: 0 heading, 1 section header, 2 tier header, 3 names.
    let styles = vec![gold(42.0, 4.0), gold(46.0, 5.0), gold(34.0, 6.0), base];
    let line = |text: String, style: usize, before: f64, advance: f64| TextLine {
        text,
        style,
        before,
        advance,
    };
    let rule = |s: &str| format!("\u{2014}  {}  \u{2014}", s.to_uppercase());
    let mut lines = vec![line(style.heading.clone(), 0, 0.0, 42.0 * 1.3 + 70.0)];
    for s in sections {
        if let Some(label) = &s.label {
            lines.push(line(rule(label), 1, 80.0, 46.0 * 1.3 + 44.0));
        }
        for (i, t) in s.tiers.iter().enumerate() {
            let before = if i == 0 { 0.0 } else { 56.0 };
            lines.push(line(rule(&t.name), 2, before, 34.0 * 1.3 + 34.0));
            for m in &t.members {
                lines.push(line(m.clone(), 3, 0.0, 66.0));
            }
        }
    }
    TextBlock {
        styles,
        lines,
        bottom: 30.0,
    }
}

/// The roll for `sections`, `frames` long, in the outro's window.
pub fn roll(sections: &[Section], style: &RollStyle, frames: u32) -> Roll {
    Roll {
        block: roll_block(sections, style),
        window: RollWindow::default(),
        frames,
    }
}

/// Copies an export into the series (`assets/members/`), so a later rebuild
/// does not depend on the Downloads folder. Returns the copy's path; a file
/// already there with the same name is replaced (it is the same export).
pub fn keep_in_series(series_dir: &Path, csv: &Path) -> Result<PathBuf> {
    keep_in(&series_dir.join("assets").join("members"), csv)
}

/// Copies an export into the folder `dir` (made if missing), replacing a
/// file of the same name. Returns the copy's path.
pub fn keep_in(dir: &Path, csv: &Path) -> Result<PathBuf> {
    let name = csv
        .file_name()
        .ok_or_else(|| MediaError::Invalid(format!("{} is not a file", csv.display())))?;
    std::fs::create_dir_all(dir).map_err(|e| MediaError::io(dir, e))?;
    let dest = dir.join(name);
    if dest != csv {
        crate::library::copy_atomic(csv, &dest)?;
    }
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made-up members only: no real names in the repo.
    const CSV: &str = "Member,Link to profile,Current level,Total time on level (months),Total time as member (months),Last update,Last update timestamp,Price version timestamp,Price\n\
zed example,https://x/1,Member,1,1,Joined,1,1,$4.99\n\
Ann O\u{FF07}Test,https://x/2,Member,2,2,Joined,1,1,$4.99\n\
bob builder,https://x/3,Small Tier,1,1,Joined,1,1,$0.99\n\
\"Smith, Jo\",https://x/4,Member,1,1,Joined,1,1,$4.99\n\
,https://x/5,Member,1,1,Joined,1,1,$4.99\n\
Alpha \u{2019}Q\u{2019},https://x/6,Small Tier,1,1,Joined,1,1,$0.99\n";

    #[test]
    fn a_two_tier_export_is_grouped_by_price_and_sorted_by_name() {
        let m = parse(CSV).unwrap();
        assert_eq!(m.len(), 5, "the row without a name is skipped");
        let t = tiers(&m);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].name, "Member");
        assert_eq!(t[0].members, ["Ann O'Test", "Smith, Jo", "zed example"]);
        assert_eq!(t[1].name, "Small Tier");
        assert_eq!(t[1].members, ["Alpha 'Q'", "bob builder"]);
        assert!((t[0].price - 4.99).abs() < 1e-9);
    }

    #[test]
    fn the_block_follows_the_brief() {
        let s = sections(&[(None, parse(CSV).unwrap())]);
        let b = roll_block(&s, &RollStyle::default());
        let texts: Vec<&str> = b.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "THANK YOU TO OUR MEMBERS",
                "\u{2014}  MEMBER  \u{2014}",
                "Ann O'Test",
                "Smith, Jo",
                "zed example",
                "\u{2014}  SMALL TIER  \u{2014}",
                "Alpha 'Q'",
                "bob builder",
            ]
        );
        // Heading 42*1.3+70, tier 34*1.3+34, names 66, 56 before the
        // second tier, 30 at the bottom.
        let h = 124.6 + 78.2 + 3.0 * 66.0 + 56.0 + 78.2 + 2.0 * 66.0 + 30.0;
        assert!((b.height() - h).abs() < 1e-9);
        assert_eq!(b.lines[5].before, 56.0);
        assert_eq!(b.styles[b.lines[0].style].colour, GOLD);
        assert_eq!(b.styles[b.lines[2].style].weight, 400);
    }

    /// October 2026: 27 + 7 members make the brief's 5221 px roll at 4K
    /// (5222 here: Kdenlive rounds each line).
    #[test]
    fn october_sized_lists_give_the_kdenlive_height() {
        let mut csv = String::from("Member,Current level,Price\n");
        for i in 0..27 {
            csv.push_str(&format!("Example {i},Member,$4.99\n"));
        }
        for i in 0..7 {
            csv.push_str(&format!("Other {i},Second,$0.99\n"));
        }
        let s = sections(&[(None, parse(&csv).unwrap())]);
        assert_eq!(s[0].count(), 34);
        let px4k = roll_block(&s, &RollStyle::default()).height() * 2.0;
        assert!((px4k - 5221.0).abs() <= 1.5, "{px4k}");
    }

    #[test]
    fn labelled_sections_credit_each_member_in_the_newest_only() {
        let newer = parse("Member,Current level,Price\nA,Member,$4.99\nB,Member,$4.99\n").unwrap();
        let older = parse("Member,Current level,Price\nB,Member,$4.99\nC,Member,$4.99\n").unwrap();
        let s = sections(&[
            (Some("November".into()), newer),
            (Some("October".into()), older),
        ]);
        assert_eq!(s[0].tiers[0].members, ["A", "B"]);
        assert_eq!(
            s[1].tiers[0].members,
            ["C"],
            "B is credited in November only"
        );
        let b = roll_block(&s, &RollStyle::default());
        assert!(
            b.lines
                .iter()
                .any(|l| l.text == "\u{2014}  OCTOBER  \u{2014}" && l.before == 80.0)
        );
    }

    #[test]
    fn missing_columns_and_empty_files_say_what_is_wrong() {
        let e = parse("Name,Tier\nx,y\n").unwrap_err().to_string();
        assert!(e.contains("\"Member\""), "{e}");
        assert!(parse("").is_err());
        // A header-only export is fine: no members.
        assert!(parse("Member,Current level,Price\n").unwrap().is_empty());
    }

    #[test]
    fn the_export_is_kept_in_the_series() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("Your members Oct.csv");
        std::fs::write(&src, CSV).unwrap();
        let series = t.path().join("nome");
        let kept = keep_in_series(&series, &src).unwrap();
        assert_eq!(kept, series.join("assets/members/Your members Oct.csv"));
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), CSV);
    }
}
