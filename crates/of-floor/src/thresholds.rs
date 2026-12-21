//! Constraints-row key extraction, Unicode NFKC folding, and threshold-lowering detection,
//! mirroring `runtime/scripts/floor_guard.py:526-718` with hardened unit normalization,
//! signed/leading-decimal parsing, ceiling comparators, and pairwise/by-unit matching.

use regex::Regex;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

pub fn normalize_text(s: &str) -> String {
    s.replace('\u{FF5C}', "|")
        .replace('\u{2212}', "-")
        .nfkc()
        .collect()
}

pub fn is_table_row(text: &str) -> bool {
    normalize_text(text).trim().starts_with('|')
}

fn not_a_threshold_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\d{4}-\d{2}-\d{2}(?:T[\d:]+Z?)?|#\d+|\b[A-Z]+\d+(?:[.-][A-Za-z0-9]+)*")
            .expect("regex")
    })
}

fn number_unit_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(-)?(\d+(?:\.\d+)?|\.\d+)([ \t]?)(%|[A-Za-zµμ]+)?").expect("regex")
    })
}

fn floor_words_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)>=|<=|≥|≤|\bfloor\b|\bceiling\b|\bthreshold\b|\beffective\b|\bmin(?:imum)?\b|\bmax(?:imum)?\b|\bat least\b|\bat most\b|\bunder\b|\bbelow\b|\bno (?:lower|less|fewer|higher|more|greater)\b",
        )
        .expect("regex")
    })
}

fn comparator_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r">=|<=|≥|≤|>|<").expect("regex"))
}

fn comparator_numeric_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:>=|<=|≥|≤|>|<)\s*=?\s*-?(?:\d|\.\d)").expect("regex"))
}

fn dir_cue_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(<=|≤|<|>=|≥|>|\b(?:max|maximum|at\s+most|under|below|ceiling|upper\s+bound|no\s+(?:more|greater|higher)\s+than|min|minimum|at\s+least|above|over|floor|lower\s+bound|no\s+(?:less|lower|fewer)\s+than)\b)",
        )
        .expect("regex")
    })
}

fn label_dir_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(<=|≤|<|>=|≥|>|\b(?:max|maximum|at\s+most|ceiling|upper\s+bound|min|minimum|at\s+least|floor|lower\s+bound)\b)",
        )
        .expect("regex")
    })
}

fn trailing_comparator_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:>=|<=|≥|≤|>|<)\s*=?\s*$").expect("regex"))
}

fn leading_number_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[ \t]+-?(?:\d|\.\d)").expect("regex"))
}

fn row_bullet_key_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[-*#\s]*([A-Za-z0-9_.][A-Za-z0-9_.-]*)").expect("regex"))
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum UnitDim {
    None,
    Percent,
    Bytes,
    Duration,
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Floor,
    Ceiling,
}

#[derive(Debug, Clone)]
struct Measure {
    raw_val: f64,
    unit: String,
    dim: UnitDim,
    norm_val: f64,
    dir: Direction,
    has_comparator: bool,
}

fn is_known_unit_strict(raw_unit: &str) -> bool {
    if raw_unit == "B" || raw_unit == "%" {
        return true;
    }
    let low = raw_unit.to_ascii_lowercase();
    matches!(
        low.as_str(),
        "byte"
            | "bytes"
            | "kb"
            | "kib"
            | "mb"
            | "mib"
            | "gb"
            | "gib"
            | "tb"
            | "tib"
            | "ns"
            | "nsec"
            | "nsecs"
            | "us"
            | "µs"
            | "μs"
            | "usec"
            | "usecs"
            | "ms"
            | "msec"
            | "msecs"
            | "s"
            | "sec"
            | "secs"
            | "second"
            | "seconds"
            | "m"
            | "min"
            | "mins"
            | "minute"
            | "minutes"
            | "h"
            | "hr"
            | "hrs"
            | "hour"
            | "hours"
    )
}

fn classify_unit(unit_lower: &str) -> (UnitDim, f64) {
    match unit_lower {
        "" => (UnitDim::None, 1.0),
        "%" => (UnitDim::Percent, 1.0),
        "b" | "byte" | "bytes" => (UnitDim::Bytes, 1.0),
        "kb" => (UnitDim::Bytes, 1_000.0),
        "kib" => (UnitDim::Bytes, 1_024.0),
        "mb" => (UnitDim::Bytes, 1_000_000.0),
        "mib" => (UnitDim::Bytes, 1_048_576.0),
        "gb" => (UnitDim::Bytes, 1_000_000_000.0),
        "gib" => (UnitDim::Bytes, 1_073_741_824.0),
        "tb" => (UnitDim::Bytes, 1_000_000_000_000.0),
        "tib" => (UnitDim::Bytes, 1_099_511_627_776.0),
        "ns" | "nsec" | "nsecs" => (UnitDim::Duration, 1.0),
        "us" | "µs" | "μs" | "usec" | "usecs" => (UnitDim::Duration, 1_000.0),
        "ms" | "msec" | "msecs" => (UnitDim::Duration, 1_000_000.0),
        "s" | "sec" | "secs" | "second" | "seconds" => (UnitDim::Duration, 1_000_000_000.0),
        "m" | "min" | "mins" | "minute" | "minutes" => (UnitDim::Duration, 60_000_000_000.0),
        "h" | "hr" | "hrs" | "hour" | "hours" => (UnitDim::Duration, 3_600_000_000_000.0),
        other => (UnitDim::Other(other.to_string()), 1.0),
    }
}

fn cue_direction(cue: &str) -> Direction {
    let low = cue.to_ascii_lowercase();
    if low == "<="
        || low == "≤"
        || low == "<"
        || low == "max"
        || low == "maximum"
        || low == "ceiling"
        || low == "under"
        || low == "below"
        || low.starts_with("at most")
        || low.starts_with("upper")
        || low.starts_with("no more")
        || low.starts_with("no greater")
        || low.starts_with("no higher")
    {
        Direction::Ceiling
    } else {
        Direction::Floor
    }
}

fn last_direction_in(slice: &str) -> Option<Direction> {
    let mut found = None;
    for m in dir_cue_re().find_iter(slice) {
        let tok = m.as_str();
        // Avoid matching arrows like `->` or `<-` as comparators.
        if tok == ">" && slice[..m.start()].ends_with('-') {
            continue;
        }
        if tok == "<" && slice[m.end()..].starts_with('-') {
            continue;
        }
        found = Some(cue_direction(tok));
    }
    found
}

fn row_context_direction(cells_before: &[String]) -> Direction {
    let mut dir = None;
    for cell in cells_before {
        let folded = normalize_text(cell);
        for m in label_dir_re().find_iter(&folded) {
            let tok = m.as_str();
            if tok == ">" && folded[..m.start()].ends_with('-') {
                continue;
            }
            if tok == "<" && folded[m.end()..].starts_with('-') {
                continue;
            }
            dir = Some(cue_direction(tok));
        }
    }
    dir.unwrap_or(Direction::Floor)
}

pub fn is_constraints(path: &str, constraints_name: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let a = Path::new(path).file_name();
    let b = Path::new(constraints_name).file_name();
    a.is_some() && a == b
}

/// Format float identically to Python's `{v:g}` (6 significant digits, trimming trailing zeros).
pub fn fmt_g(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    if v.fract() == 0.0 && v.abs() < 1e6 {
        return format!("{}", v as i64);
    }
    let s = format!("{v:.6}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    trimmed.to_string()
}

fn count_ge_comp(text: &str) -> usize {
    let folded = normalize_text(text);
    let chars: Vec<char> = folded.chars().collect();
    let mut count = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '≥' {
            count += 1;
            i += 1;
        } else if chars[i] == '>' && i + 1 < chars.len() && chars[i + 1] == '=' {
            count += 1;
            i += 2;
        } else if chars[i] == '>' {
            let prev_bad = i > 0 && matches!(chars[i - 1], '-' | '<' | '>' | '=' | '≤' | '≥');
            let next_bad = i + 1 < chars.len() && chars[i + 1] == '=';
            if !prev_bad && !next_bad {
                count += 1;
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    count
}

fn count_le_comp(text: &str) -> usize {
    let folded = normalize_text(text);
    let chars: Vec<char> = folded.chars().collect();
    let mut count = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '≤' {
            count += 1;
            i += 1;
        } else if chars[i] == '<' && i + 1 < chars.len() && chars[i + 1] == '=' {
            count += 1;
            i += 2;
        } else if chars[i] == '<' {
            let prev_bad = i > 0 && matches!(chars[i - 1], '<' | '>' | '=' | '≤' | '≥');
            let next_bad = i + 1 < chars.len() && matches!(chars[i + 1], '=' | '-');
            if !prev_bad && !next_bad {
                count += 1;
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    count
}

fn comparator_flipped(bcell: &str, acell: &str) -> bool {
    let b_ge = count_ge_comp(bcell);
    let a_ge = count_ge_comp(acell);
    let b_le = count_le_comp(bcell);
    let a_le = count_le_comp(acell);
    (b_ge > 0 && a_ge < b_ge && a_le > b_le) || (b_le > 0 && a_le < b_le && a_ge > b_ge)
}

fn parse_measures(text: &str, default_dir: Direction) -> Vec<Measure> {
    let folded = normalize_text(text);
    let cleaned = not_a_threshold_re().replace_all(&folded, " ");
    let mut out = Vec::new();
    let mut prev_end = 0usize;
    let mut active_dir = default_dir;

    for caps in number_unit_re().captures_iter(&cleaned) {
        let full = caps.get(0).expect("full match");
        let has_sign = caps.get(1).is_some();
        let num_str = &caps[2];
        let had_space = !caps.get(3).map(|m| m.as_str()).unwrap_or("").is_empty();
        let raw_unit = caps.get(4).map(|m| m.as_str());

        let prev_char = cleaned[..full.start()].chars().next_back();
        let prev_is_ident = prev_char.is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_');

        // Ignore trailing version fragments like `.3` in `1.2.3`.
        if num_str.starts_with('.') && prev_is_ident {
            continue;
        }

        let Ok(mut val) = num_str.parse::<f64>() else {
            continue;
        };
        if has_sign && !prev_is_ident && val != 0.0 {
            val = -val;
        }

        let unit = match raw_unit {
            Some(u) => {
                let tail = &cleaned[full.end()..];
                if had_space && leading_number_re().is_match(tail) && !is_known_unit_strict(u) {
                    String::new()
                } else {
                    u.to_lowercase()
                }
            }
            None => String::new(),
        };

        let between = &cleaned[prev_end..full.start()];
        if let Some(d) = last_direction_in(between) {
            active_dir = d;
        }
        let has_comparator = trailing_comparator_re().is_match(between);
        let (dim, scale) = classify_unit(&unit);
        let norm_val = val * scale;

        out.push(Measure {
            raw_val: val,
            unit,
            dim,
            norm_val,
            dir: active_dir,
            has_comparator,
        });
        prev_end = full.end();
    }
    out
}

pub fn numbers(text: &str) -> Vec<f64> {
    parse_measures(text, Direction::Floor)
        .into_iter()
        .map(|m| m.raw_val)
        .collect()
}

pub fn numbers_with_units(text: &str) -> Vec<(f64, String)> {
    parse_measures(text, Direction::Floor)
        .into_iter()
        .map(|m| (m.raw_val, m.unit))
        .collect()
}

pub fn cells(text: &str) -> Vec<String> {
    let folded = normalize_text(text);
    let trimmed = folded.trim();
    if trimmed.starts_with('|') {
        trimmed
            .trim_matches('|')
            .split('|')
            .map(|c| c.trim().to_string())
            .collect()
    } else {
        vec![trimmed.to_string()]
    }
}

pub fn row_key(text: &str) -> String {
    let folded = normalize_text(text);
    let trimmed = folded.trim();
    if !trimmed.starts_with('|') {
        return row_bullet_key_re()
            .captures(trimmed)
            .map(|c| c[1].to_ascii_lowercase())
            .unwrap_or_default();
    }
    for token in trimmed.split('|') {
        let cleaned = token
            .trim()
            .trim_matches(['-', '*', '#', ' '])
            .to_ascii_lowercase();
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    String::new()
}

pub fn shape_key(text: &str) -> String {
    let key = row_key(text);
    if key.is_empty() {
        return String::new();
    }
    if is_table_row(text) {
        format!("row:{key}")
    } else {
        format!("line:{key}")
    }
}

fn is_weaker(old: &Measure, new: &Measure) -> bool {
    let (ov, nv) = if old.dim == new.dim {
        (old.norm_val, new.norm_val)
    } else {
        (old.raw_val, new.raw_val)
    };
    match old.dir {
        Direction::Floor => nv < ov,
        Direction::Ceiling => nv > ov,
    }
}

fn same_value(a: &Measure, b: &Measure) -> bool {
    a.dim == b.dim && (a.norm_val - b.norm_val).abs() <= 1e-12 * a.norm_val.abs().max(1.0)
}

fn format_change(old: &Measure, new: &Measure) -> String {
    if old.unit != new.unit && (!old.unit.is_empty() || !new.unit.is_empty()) {
        format!(
            "{}{} -> {}{}",
            fmt_g(old.raw_val),
            old.unit,
            fmt_g(new.raw_val),
            new.unit
        )
    } else {
        format!("{} -> {}", fmt_g(old.raw_val), fmt_g(new.raw_val))
    }
}

fn compare_single_cell(bcell: &str, acell: &str, default_dir: Direction) -> Option<String> {
    let b_folded = normalize_text(bcell);
    let a_folded = normalize_text(acell);
    if comparator_flipped(&b_folded, &a_folded) {
        return Some("comparator direction flipped".to_string());
    }
    let b_meas = parse_measures(&b_folded, default_dir);
    let a_meas = parse_measures(&a_folded, default_dir);

    if !b_meas.is_empty()
        && comparator_re().is_match(&b_folded)
        && !comparator_numeric_re().is_match(&a_folded)
    {
        return Some("criterion no longer compares against a number".to_string());
    }
    if b_meas.is_empty() {
        return None;
    }
    if a_meas.is_empty() {
        return Some(format!("{} -> (no number)", fmt_g(b_meas[0].raw_val)));
    }

    // Fast path: equal number of measurements whose dimensions line up pairwise.
    if b_meas.len() == a_meas.len()
        && b_meas
            .iter()
            .zip(a_meas.iter())
            .all(|(b, a)| b.dim == a.dim)
    {
        for (old, new) in b_meas.iter().zip(a_meas.iter()) {
            if is_weaker(old, new) {
                return Some(format_change(old, new));
            }
        }
        return None;
    }

    // Group measurements by normalized unit dimension so unrelated numbers in the same cell
    // (e.g. `80% across 10` -> `10% across 100`) never mask one another.
    let mut b_by_dim: BTreeMap<UnitDim, Vec<&Measure>> = BTreeMap::new();
    let mut a_by_dim: BTreeMap<UnitDim, Vec<&Measure>> = BTreeMap::new();
    for m in &b_meas {
        b_by_dim.entry(m.dim.clone()).or_default().push(m);
    }
    for m in &a_meas {
        a_by_dim.entry(m.dim.clone()).or_default().push(m);
    }

    let mut dim_order: Vec<UnitDim> = Vec::new();
    for m in &b_meas {
        if !dim_order.contains(&m.dim) {
            dim_order.push(m.dim.clone());
        }
    }

    let a_has_constraint =
        floor_words_re().is_match(&a_folded) || comparator_re().is_match(&a_folded);

    for dim in dim_order {
        let bs = &b_by_dim[&dim];
        let as_vec = a_by_dim.get(&dim).map(Vec::as_slice).unwrap_or(&[]);

        if as_vec.is_empty() {
            // Unit disappeared (e.g. `80%` -> `60` or `80%` -> word).
            if b_meas.len() == 1 && a_meas.len() == 1 {
                if is_weaker(bs[0], &a_meas[0]) {
                    return Some(format_change(bs[0], &a_meas[0]));
                }
                continue;
            }
            if a_meas.len() < b_meas.len() {
                return Some(format!("{} -> (no number)", fmt_g(bs[0].raw_val)));
            }
            // Fallback to comparing against remaining numbers of any dimension.
            let mut weaker: Vec<&Measure> =
                a_meas.iter().filter(|new| is_weaker(bs[0], new)).collect();
            if !weaker.is_empty() {
                weaker.sort_by(|x, y| {
                    x.raw_val
                        .partial_cmp(&y.raw_val)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                let picked = match bs[0].dir {
                    Direction::Floor => weaker[weaker.len() - 1],
                    Direction::Ceiling => weaker[0],
                };
                return Some(format_change(bs[0], picked));
            }
            continue;
        }

        // Multiset 1-to-1 cancellation within the SAME unit dimension only.
        let mut used_a = vec![false; as_vec.len()];
        let mut gone: Vec<&Measure> = Vec::new();
        for &old in bs {
            if let Some(idx) = as_vec
                .iter()
                .enumerate()
                .position(|(i, new)| !used_a[i] && same_value(old, new))
            {
                used_a[idx] = true;
            } else {
                gone.push(old);
            }
        }
        let fresh: Vec<&Measure> = as_vec
            .iter()
            .enumerate()
            .filter_map(|(i, &m)| if !used_a[i] { Some(m) } else { None })
            .collect();

        if gone.is_empty() {
            if !fresh.is_empty() {
                for &old in bs {
                    for &new in &fresh {
                        if new.has_comparator && is_weaker(old, new) {
                            return Some(format_change(old, new));
                        }
                    }
                    let mut weaker: Vec<&Measure> = fresh
                        .iter()
                        .copied()
                        .filter(|new| is_weaker(old, new))
                        .collect();
                    if !weaker.is_empty() && (old.dim != UnitDim::None || a_has_constraint) {
                        weaker.sort_by(|x, y| {
                            x.norm_val
                                .partial_cmp(&y.norm_val)
                                .unwrap_or(std::cmp::Ordering::Equal)
                        });
                        let picked = match old.dir {
                            Direction::Floor => weaker[0],
                            Direction::Ceiling => weaker[weaker.len() - 1],
                        };
                        return Some(format_change(old, picked));
                    }
                }
            }
            continue;
        }

        if fresh.is_empty() {
            return Some(format!("{} -> (no number)", fmt_g(gone[0].raw_val)));
        }

        if gone.len() == fresh.len() {
            for (old, new) in gone.iter().zip(fresh.iter()) {
                if is_weaker(old, new) {
                    return Some(format_change(old, new));
                }
            }
            continue;
        }

        for &old in &gone {
            let mut weaker: Vec<&Measure> = fresh
                .iter()
                .copied()
                .filter(|new| is_weaker(old, new))
                .collect();
            if !weaker.is_empty() {
                weaker.sort_by(|x, y| {
                    x.norm_val
                        .partial_cmp(&y.norm_val)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                let picked = match old.dir {
                    Direction::Floor => weaker[weaker.len() - 1],
                    Direction::Ceiling => weaker[0],
                };
                return Some(format_change(old, picked));
            }
        }

        for &old in bs {
            for &new in &fresh {
                if new.has_comparator && is_weaker(old, new) {
                    return Some(format_change(old, new));
                }
            }
            let mut weaker: Vec<&Measure> = fresh
                .iter()
                .copied()
                .filter(|new| is_weaker(old, new))
                .collect();
            if !weaker.is_empty() && (old.dim != UnitDim::None || a_has_constraint) {
                weaker.sort_by(|x, y| {
                    x.norm_val
                        .partial_cmp(&y.norm_val)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                let picked = match old.dir {
                    Direction::Floor => weaker[0],
                    Direction::Ceiling => weaker[weaker.len() - 1],
                };
                return Some(format_change(old, picked));
            }
        }
    }

    None
}

/// How `after_text` lowers `before_text` (same-key constraints lines), or None: a measure that
/// got weaker, else a tolerance that was exactly 0 and is now not (#811 AR-10).
pub fn lowering(before_text: &str, after_text: &str) -> Option<String> {
    let (detail, before, after) = version_lowering(before_text, after_text);
    if detail.is_some() {
        return detail;
    }
    value_lowering(&before, &after)
        .or_else(|| zero_raised(&before, &after))
        .or_else(|| comparator_carve_out(&before, &after))
}

/// A lower number written after a comparator on a one-cell line (`coverage 80` ->
/// `coverage 80 (>= 60 on legacy)`): the word after the new number reads as its unit, so the
/// measure comparison, which looks inside one unit at a time, never sets it beside the floor it
/// undercuts. The same scan as `floor_guard.py` `_value_lowering` runs over `_comparator_numbers`
/// (#811 AR-112).
fn comparator_carve_out(before_text: &str, after_text: &str) -> Option<String> {
    let b_cells = cells(before_text);
    let a_cells = cells(after_text);
    if b_cells.len() != 1 || a_cells.len() != 1 {
        return None;
    }
    let before = numbers(&b_cells[0]);
    let a_meas = parse_measures(&a_cells[0], Direction::Floor);
    let gone = before
        .iter()
        .filter(|v| !a_meas.iter().any(|m| m.raw_val == **v))
        .count();
    let fresh = a_meas
        .iter()
        .filter(|m| !before.contains(&m.raw_val))
        .count();
    // Numbers that moved one for one were compared as a restatement, as the reference does.
    if fresh == 0 || (gone != 0 && gone == fresh) {
        return None;
    }
    for old in &before {
        for new in &a_meas {
            if new.has_comparator && !before.contains(&new.raw_val) && new.raw_val < *old {
                return Some(format!("{} -> {}", fmt_g(*old), fmt_g(new.raw_val)));
            }
        }
    }
    None
}

/// A dotted token: `3.11`, `8.30.1`. Read as a decimal, `8.30.1` was 8.3 (#811 AR-36).
fn dotted_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[0-9]+(?:\.[0-9]+)+").expect("regex"))
}

/// The dotted tokens of a folded line, outside dates, issue refs and upper-case row ids.
fn dotted_tokens(folded: &str) -> Vec<(usize, usize, &str)> {
    let skip: Vec<(usize, usize)> = not_a_threshold_re()
        .find_iter(folded)
        .map(|m| (m.start(), m.end()))
        .collect();
    dotted_re()
        .find_iter(folded)
        .filter(|m| !skip.iter().any(|&(s, e)| s < m.end() && m.start() < e))
        .map(|m| (m.start(), m.end(), m.as_str()))
        .collect()
}

/// Two runs of ASCII digits compared as unbounded integers.
fn cmp_digits(a: &str, b: &str) -> std::cmp::Ordering {
    let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// Two dotted tokens compared component by component (`8.10.0` > `8.9.1`).
fn cmp_parts(a: &str, b: &str) -> std::cmp::Ordering {
    let (pa, pb): (Vec<&str>, Vec<&str>) = (a.split('.').collect(), b.split('.').collect());
    for (x, y) in pa.iter().zip(pb.iter()) {
        let ord = cmp_digits(x, y);
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    pa.len().cmp(&pb.len())
}

/// `(detail, before, after)` for dotted versions, as `floor_guard.py` `_version_lowering`
/// (#811 AR-36): three or more components is a version, compared component-wise, and blanked out
/// of the returned texts when none went down; a two-component token whose decimal and component
/// orders disagree (`3.9` against `3.11`) is flagged as ambiguous rather than guessed.
fn version_lowering(before_text: &str, after_text: &str) -> (Option<String>, String, String) {
    let (b_fold, a_fold) = (normalize_text(before_text), normalize_text(after_text));
    let (b_tok, a_tok) = (dotted_tokens(&b_fold), dotted_tokens(&a_fold));
    let b_ver: Vec<_> = b_tok
        .iter()
        .filter(|t| t.2.matches('.').count() >= 2)
        .collect();
    let a_ver: Vec<_> = a_tok
        .iter()
        .filter(|t| t.2.matches('.').count() >= 2)
        .collect();
    let unchanged = (before_text.to_string(), after_text.to_string());
    if b_ver.len() == a_ver.len() {
        for (old, new) in b_ver.iter().zip(a_ver.iter()) {
            if cmp_parts(new.2, old.2) == std::cmp::Ordering::Less {
                return (
                    Some(format!("{} -> {}", old.2, new.2)),
                    unchanged.0,
                    unchanged.1,
                );
            }
        }
    }
    let b_dec: Vec<&str> = b_tok
        .iter()
        .filter(|t| t.2.matches('.').count() == 1)
        .map(|t| t.2)
        .collect();
    let a_dec: Vec<&str> = a_tok
        .iter()
        .filter(|t| t.2.matches('.').count() == 1)
        .map(|t| t.2)
        .collect();
    if b_dec.len() == a_dec.len() {
        for (old, new) in b_dec.iter().zip(a_dec.iter()) {
            let (Ok(ov), Ok(nv)) = (old.parse::<f64>(), new.parse::<f64>()) else {
                continue;
            };
            let by_value = nv.partial_cmp(&ov).unwrap_or(std::cmp::Ordering::Equal);
            if by_value != cmp_parts(new, old) {
                return (
                    Some(format!(
                        "{old} -> {new}: a version or a decimal, the order is ambiguous"
                    )),
                    unchanged.0,
                    unchanged.1,
                );
            }
        }
    }
    if !b_ver.is_empty() && b_ver.len() == a_ver.len() {
        let blank = |folded: &str, spans: &[&(usize, usize, &str)]| {
            let mut out = folded.to_string();
            for &&(start, end, _) in spans.iter().rev() {
                out.replace_range(start..end, " ");
            }
            out
        };
        return (None, blank(&b_fold, &b_ver), blank(&a_fold, &a_ver));
    }
    (None, unchanged.0, unchanged.1)
}

/// A floor cue: the number is a minimum. The same pattern as `floor_guard.py` `_FLOOR_CUE`.
fn floor_cue_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)>=|≥|\b(?:min|minimum|at\s+least|floor|lower\s+bound|no\s+(?:less|lower|fewer)\s+than)\b",
        )
        .expect("regex")
    })
}

/// A number that was exactly 0 and is now not (`0 failures` -> `9 failures`), outside a floor
/// cue, cell by cell: no number went down, so the measure comparison is silent (#811 AR-10).
fn zero_raised(before_text: &str, after_text: &str) -> Option<String> {
    let b_cells = cells(before_text);
    let a_cells = cells(after_text);
    for (i, bcell) in b_cells.iter().enumerate() {
        let acell = a_cells.get(i).map(|s| s.as_str()).unwrap_or("");
        let (b_folded, a_folded) = (normalize_text(bcell), normalize_text(acell));
        if floor_cue_re().is_match(&b_folded) || floor_cue_re().is_match(&a_folded) {
            continue;
        }
        let before = numbers(&b_folded);
        let after = numbers(&a_folded);
        let zeros = |v: &[f64]| v.iter().filter(|x| **x == 0.0).count();
        if zeros(&after) >= zeros(&before) {
            continue;
        }
        let mut fresh = after.clone();
        for value in &before {
            if let Some(pos) = fresh.iter().position(|x| x == value) {
                fresh.remove(pos);
            }
        }
        if let Some(raised) = fresh.iter().find(|x| **x != 0.0) {
            return Some(format!("0 -> {}", fmt_g(*raised)));
        }
    }
    None
}

fn value_lowering(before_text: &str, after_text: &str) -> Option<String> {
    let b_cells = cells(before_text);
    let a_cells = cells(after_text);

    if b_cells.len() == 1 && a_cells.len() == 1 {
        return compare_single_cell(&b_cells[0], &a_cells[0], Direction::Floor);
    }

    for (i, bcell) in b_cells.iter().enumerate() {
        let acell = a_cells.get(i).map(|s| s.as_str()).unwrap_or("");
        let b_folded = normalize_text(bcell);
        let a_folded = normalize_text(acell);
        if comparator_flipped(&b_folded, &a_folded) {
            return Some("comparator direction flipped".to_string());
        }
        let default_dir = row_context_direction(&b_cells[..i]);
        let b_meas = parse_measures(&b_folded, default_dir);
        let a_meas = parse_measures(&a_folded, default_dir);

        if !b_meas.is_empty() {
            if let Some(detail) = compare_single_cell(bcell, acell, default_dir) {
                return Some(detail);
            }
        }
        if a_meas.len() > b_meas.len()
            && (floor_words_re().is_match(&a_folded) || comparator_re().is_match(&a_folded))
        {
            return Some(format!(
                "a floor-shaped number was added: {}",
                fmt_g(a_meas[b_meas.len()].raw_val)
            ));
        }
    }

    let extra_start = b_cells.len().min(a_cells.len());
    for acell in &a_cells[extra_start..] {
        let a_folded = normalize_text(acell);
        let nums = numbers(&a_folded);
        if !nums.is_empty()
            && (floor_words_re().is_match(&a_folded) || comparator_re().is_match(&a_folded))
        {
            return Some(format!(
                "a floor-shaped number was added: {}",
                fmt_g(nums[0])
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ar36_dotted_versions_compare_by_component() {
        let low = |b: &str, a: &str| lowering(b, a);
        assert_eq!(
            low("- S1: pinned 8.30.1", "- S1: pinned 8.4.0").as_deref(),
            Some("8.30.1 -> 8.4.0")
        );
        assert_eq!(
            low("- S1: pinned 8.30.1", "- S1: pinned 8.9.1").as_deref(),
            Some("8.30.1 -> 8.9.1")
        );
        assert_eq!(low("- S2: pinned 8.9.1", "- S2: pinned 8.10.0"), None);
        assert_eq!(low("- S2: pinned 8.9.1", "- S2: pinned 9.0.0"), None);
        assert_eq!(
            low("- S3: python >= 3.11", "- S3: python >= 3.9").as_deref(),
            Some("3.11 -> 3.9: a version or a decimal, the order is ambiguous")
        );
        assert_eq!(
            low("- S4: python >= 3.9", "- S4: python >= 3.10").as_deref(),
            Some("3.9 -> 3.10: a version or a decimal, the order is ambiguous")
        );
        assert_eq!(
            low("- S5: score >= 1.0", "- S5: score >= 0.9").as_deref(),
            Some("1 -> 0.9")
        );
        assert_eq!(low("- S5: score >= 1.0", "- S5: score >= 1.5"), None);
        assert_eq!(
            cmp_digits("00099999999999999999999", "100000000000000000000"),
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn fullwidth_pipes_normalize_across_cells_row_key_and_shape_key() {
        let ascii = "| D1 | coverage | 85 |";
        let fullwidth = "\u{FF5C} D1 \u{FF5C} coverage \u{FF5C} 60 \u{FF5C}";
        assert!(is_table_row(fullwidth));
        assert_eq!(row_key(fullwidth), "d1");
        assert_eq!(shape_key(fullwidth), "row:d1");
        assert_eq!(shape_key(ascii), shape_key(fullwidth));
        assert_eq!(cells(fullwidth), vec!["D1", "coverage", "60"]);
        assert_eq!(lowering(ascii, fullwidth).as_deref(), Some("85 -> 60"));
    }

    #[test]
    fn signed_and_leading_decimal_numbers_are_preserved() {
        assert_eq!(numbers("-50"), vec![-50.0]);
        assert_eq!(numbers(".50"), vec![0.5]);
        assert_eq!(numbers("-.50"), vec![-0.5]);
        assert_eq!(numbers("v1.2 and 3"), vec![1.2, 3.0]);
        assert_eq!(
            numbers_with_units("min -10 dB and .75"),
            vec![(-10.0, "db".to_string()), (0.75, String::new())]
        );
        // Floor lowered with negative numbers: -10 -> -50 is weaker
        assert_eq!(
            lowering("| D1 | min score | -10 |", "| D1 | min score | -50 |").as_deref(),
            Some("-10 -> -50")
        );
        // Floor lowered with leading decimals: .80 -> .50 is weaker
        assert_eq!(
            lowering("| D1 | ratio | .80 |", "| D1 | ratio | .50 |").as_deref(),
            Some("0.8 -> 0.5")
        );
        assert!(lowering("| D1 | ratio | .50 |", "| D1 | ratio | .80 |").is_none());
    }

    #[test]
    fn unit_normalization_catches_data_size_and_duration_weakening() {
        // Data size floor weakened by unit downgrade (same raw number 10)
        assert_eq!(
            lowering("| D1 | buffer | 10 MB |", "| D1 | buffer | 10 B |").as_deref(),
            Some("10mb -> 10b")
        );
        assert!(lowering("| D1 | buffer | 10 KB |", "| D1 | buffer | 10 MB |").is_none());
        assert_eq!(
            lowering("| D1 | buffer | 1 GiB |", "| D1 | buffer | 500 MiB |").as_deref(),
            Some("1gib -> 500mib")
        );

        // Duration ceiling relaxed across units: 1s -> 2000ms
        assert_eq!(
            lowering("| P1 | p95 | <= 1s |", "| P1 | p95 | <= 2000ms |").as_deref(),
            Some("1s -> 2000ms")
        );
        // Duration ceiling tightened across units: 1s -> 500ms
        assert!(lowering("| P1 | p95 | <= 1s |", "| P1 | p95 | <= 500ms |").is_none());
        // Microsecond unit normalization (`µs` vs `ms`)
        assert_eq!(
            lowering("latency <= 500µs", "latency <= 1ms").as_deref(),
            Some("500μs -> 1ms")
        );
    }

    #[test]
    fn a_zero_tolerance_raised_is_flagged_and_a_raised_zero_floor_is_not() {
        for (before, after, want) in [
            (
                "| D8 | eval | false-done 0, skipped 0 | x |",
                "| D8 | eval | false-done 3, skipped 0 | x |",
                "0 -> 3",
            ),
            ("- D4: 0 unwaived leaks", "- D4: 5 unwaived leaks", "0 -> 5"),
            (
                "| D1 | tests | (0 failures, 0 errors) | x |",
                "| D1 | tests | (9 failures, 0 errors) | x |",
                "0 -> 9",
            ),
            (
                "| C8 | t | exit 0 | x |",
                "| C8 | t | exit 1 | x |",
                "0 -> 1",
            ),
        ] {
            assert_eq!(
                lowering(before, after).as_deref(),
                Some(want),
                "{before:?} -> {after:?}"
            );
        }
        assert_eq!(
            lowering("| C | cov | >= 0% | x |", "| C | cov | >= 80% | x |"),
            None
        );
        assert_eq!(
            lowering(
                "| C | cov | at least 0 | x |",
                "| C | cov | at least 5 | x |"
            ),
            None
        );
        assert_eq!(lowering("- D4: 0 leaks", "- D4: 0 leaks (3 scans)"), None);
    }

    #[test]
    fn ceiling_comparators_flag_increases_and_allow_decreases() {
        for (before, after) in [
            ("| P1 | p95 | <= 200ms |", "| P1 | p95 | <= 99999ms |"),
            ("| P1 | p95 | < 200ms |", "| P1 | p95 | < 500ms |"),
            ("| P1 | p95 | ≤ 200ms |", "| P1 | p95 | ≤ 400ms |"),
            ("max latency 200ms", "max latency 500ms"),
            ("at most 5 errors", "at most 10 errors"),
            ("under 100ms", "under 250ms"),
            ("below 50 KB", "below 1 MB"),
            (
                "| P1 | max memory | 100 MB |",
                "| P1 | max memory | 500 MB |",
            ),
            (
                "| P1 | p95 | <= 200ms |",
                "| P1 | p95 | <= 99999ms (was 200ms) |",
            ),
        ] {
            assert!(
                lowering(before, after).is_some(),
                "expected ceiling relaxation to flag: {before:?} -> {after:?}"
            );
        }
        // Tightening a ceiling must stay silent
        assert!(lowering("| P1 | p95 | <= 200ms |", "| P1 | p95 | <= 100ms |").is_none());
        assert!(lowering(
            "| P1 | max memory | 100 MB |",
            "| P1 | max memory | 50 MB |"
        )
        .is_none());
        // Flipping ceiling to floor must flag
        assert_eq!(
            lowering("| P1 | p95 | <= 200ms |", "| P1 | p95 | >= 200ms |").as_deref(),
            Some("comparator direction flipped")
        );
    }

    #[test]
    fn single_cell_multi_number_masking_is_blocked() {
        // Adversarial bypass: `10` in before used to mask `10%` in after.
        assert_eq!(
            lowering("80% across 10", "10% across 100").as_deref(),
            Some("80 -> 10")
        );
        // Even if reordered inside the same cell:
        assert_eq!(
            lowering("80% across 10", "across 100, 10%").as_deref(),
            Some("80 -> 10")
        );
        // Preserves existing legitimate behavior:
        assert_eq!(
            lowering("| D | a 10 b 20 |", "| D | a 10 b 15 |").as_deref(),
            Some("20 -> 15")
        );
        assert!(lowering("| D | a 10 |", "| D | a 10 b 5 |").is_none());
        assert!(lowering(
            "| D9 | coverage | line >= 80% | `coverage report` | validate.yml | **75% (6058 stmts, 1541 missed) — BELOW BAR** | FROZEN-BELOW-BAR |",
            "| D9 | coverage | line >= 80% | `coverage report` | validate.yml | **76% (6100 stmts, 1600 missed) — BELOW BAR** | FROZEN-BELOW-BAR |"
        ).is_none());
        assert_eq!(
            lowering(
                "| D9 | coverage | line >= 80% | `coverage report` | validate.yml | **75% (6058 stmts, 1541 missed) — BELOW BAR** | FROZEN-BELOW-BAR |",
                "| D9 | coverage | line >= 80% | `coverage report` | validate.yml | **74% (6100 stmts, 1600 missed) — BELOW BAR** | FROZEN-BELOW-BAR |"
            ).as_deref(),
            Some("75 -> 74")
        );
        assert!(lowering(
            "- D9: the human froze 80% against an UNMEASURED dimension",
            "- D9: the human froze 85% against an UNMEASURED dimension (3 modules)"
        )
        .is_none());
    }

    #[test]
    fn a_lower_number_after_a_comparator_undercuts_the_floor_beside_it() {
        assert_eq!(
            lowering("- N08: coverage 80", "- N08: coverage 80 (>= 60 on legacy)").as_deref(),
            Some("80 -> 60")
        );
        assert_eq!(
            lowering(
                "- N12: coverage >= 80",
                "- N12: coverage >= 80, >= 60 legacy"
            )
            .as_deref(),
            Some("80 -> 60")
        );
        // A reworded line and a raised floor stay silent.
        assert_eq!(
            lowering("- N08: coverage 80", "- N08: line coverage 80"),
            None
        );
        assert_eq!(
            lowering("- N08: coverage >= 80", "- N08: coverage >= 85"),
            None
        );
        assert_eq!(
            lowering("- N08: coverage 80", "- N08: coverage 80 (>= 90 on core)"),
            None
        );
    }
}
