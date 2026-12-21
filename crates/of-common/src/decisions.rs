//! DECISIONS ledger parsing, standing/active resolution, and native Ed25519 human-grant
//! verification, mirroring `runtime/scripts/decisions.py`.

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use ed25519_dalek::{Signature, VerifyingKey};
use regex::Regex;
use std::collections::HashMap;
use std::sync::OnceLock;

pub const SEP_CHAR: char = '·';
pub const GRANT_PUBKEY_REL: &str = ".orca/human-grant-pubkey";
pub const MAX_FUTURE_SKEW_SECONDS: i64 = 300;
const CLASSES: &[&str] = &["mechanical", "taste", "one-way"];

const RESERVED_HUMAN_NAMES: &[&str] = &[
    "agent",
    "ai",
    "anonymous",
    "assistant",
    "auto",
    "automatic",
    "bot",
    "coordinator",
    "fleet",
    "human",
    "model",
    "nobody",
    "none",
    "orca",
    "system",
    "unknown",
    "worker",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionRecord {
    pub ts: String,
    pub id: String,
    pub class: String,
    pub answer: String,
    pub why: String,
    pub task_id: String,
    pub raw: String,
}

fn ts_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}").expect("valid ts prefix regex"))
}

fn human_source_suffix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\[source=human:([^\s\]]+?)(?: sig=([0-9a-fA-F]{128}))?\]\s*$")
            .expect("valid human source regex")
    })
}

fn human_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z][A-Za-z0-9._-]*$").expect("valid human name regex"))
}

fn secret_shapes() -> &'static [(&'static str, Regex)] {
    static SHAPES: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    SHAPES.get_or_init(|| {
        vec![
            (
                "aws-access-key",
                Regex::new(r"\bAKIA[0-9A-Z]{16}\b").expect("regex"),
            ),
            (
                "github-token",
                Regex::new(r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})")
                    .expect("regex"),
            ),
            (
                "slack-token",
                Regex::new(r"\bxox[abprs]-[A-Za-z0-9-]{10,}").expect("regex"),
            ),
            (
                "private-key-block",
                Regex::new(
                    r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----(?:[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----)?",
                )
                .expect("regex"),
            ),
            (
                "bearer-literal",
                Regex::new(r"\b(Bearer|Authorization:)\s+[A-Za-z0-9._\-]{20,}").expect("regex"),
            ),
            (
                "provider-secret-key",
                Regex::new(
                    r"\b(?:sk-ant-[A-Za-z0-9_-]{10,}|sk-proj-[A-Za-z0-9_-]{10,}|sk-[A-Za-z0-9]{20,})",
                )
                .expect("regex"),
            ),
            (
                "assigned-secret",
                Regex::new(
                    r#"\b(?:(?:password|passwd|secret|token|api[_-]?key|access[_-]?key)\b\s*[=:]\s*["']?[A-Za-z0-9/+._\-]{12,}|(?:[A-Z][A-Z0-9_]*)?(?:TOKEN|SECRET|API_KEY|PRIVATE_KEY|PASSWORD|PASSWD|CREDENTIAL)[A-Z0-9_]*=(?:"[^"\n]+"|'[^'\n]+'|[^\s'"]+))"#,
                )
                .expect("regex"),
            ),
        ]
    })
}

pub fn secret_hits(text: &str) -> Vec<&'static str> {
    let mut hits: Vec<&'static str> = secret_shapes()
        .iter()
        .filter(|(_, re)| re.is_match(text))
        .map(|(name, _)| *name)
        .collect();
    hits.sort_unstable();
    hits.dedup();
    hits
}

pub fn redact_secrets(text: &str) -> String {
    let mut out = text.to_string();
    for (name, re) in secret_shapes() {
        let rep = format!("[REDACTED:{name}]");
        out = re.replace_all(&out, rep.as_str()).into_owned();
    }
    out
}

pub fn is_unicode_cf(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

pub fn has_invisible_cf(text: &str) -> bool {
    text.chars().any(is_unicode_cf)
}

/// LF, CR, or any Unicode/ASCII vertical line break, U+001C..U+001E included: Python's
/// `str.splitlines()` ends a line at those too (#811 AR-37).
pub fn has_line_break(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            '\n' | '\r'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{0085}'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
        )
    })
}

pub fn parse_grant_pubkey(text: &str, where_label: &str) -> Result<[u8; 32], String> {
    let bytes = hex::decode(text.trim())
        .map_err(|err| format!("{where_label} is not a hex public key: {err}"))?;
    if bytes.len() != 32 {
        return Err(format!("{where_label} is not a 32-byte public key"));
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    Ok(arr)
}

pub fn parse_line(line: &str) -> Option<DecisionRecord> {
    if !line.contains(SEP_CHAR) {
        return None;
    }
    let trimmed = line.trim().trim_start_matches(['-', '*', '#', ' ']);
    let mut parts: Vec<String> = trimmed
        .split(SEP_CHAR)
        .map(|p| p.trim().to_string())
        .collect();
    if parts.len() < 5 {
        return None;
    }
    let ts_clean = parts[0].trim_matches('`').to_string();
    if !ts_prefix_re().is_match(&ts_clean) {
        return None;
    }
    parts[0] = ts_clean;
    let (why, task_id) = if parts.len() > 6 {
        (
            parts[4..parts.len() - 1].join(&SEP_CHAR.to_string()),
            parts[parts.len() - 1].clone(),
        )
    } else {
        (parts[4].clone(), parts.get(5).cloned().unwrap_or_default())
    };
    Some(DecisionRecord {
        ts: parts[0].clone(),
        id: parts[1].clone(),
        class: parts[2].clone(),
        answer: parts[3].clone(),
        why,
        task_id,
        raw: line.trim_end_matches('\n').to_string(),
    })
}

pub fn human_grant_of(record: &DecisionRecord) -> (Option<String>, Option<String>, String) {
    let why = &record.why;
    let Some(caps) = human_source_suffix_re().captures(why) else {
        return (None, None, why.clone());
    };
    let name = caps.get(1).map(|m| m.as_str()).unwrap_or("");
    let sig = caps.get(2).map(|m| m.as_str().to_ascii_lowercase());
    if !human_name_re().is_match(name)
        || RESERVED_HUMAN_NAMES.contains(&name.to_ascii_lowercase().as_str())
    {
        return (None, None, why.clone());
    }
    let start = caps.get(0).map(|m| m.start()).unwrap_or(why.len());
    let why_core = why[..start].trim_end().to_string();
    (Some(name.to_string()), sig, why_core)
}

pub fn grant_payload(
    ident: &str,
    answer: &str,
    why_core: &str,
    task_id: &str,
    ts: &str,
    klass: &str,
    source: Option<&str>,
) -> Vec<u8> {
    if let Some(src) = source {
        let canonical = if src.starts_with("human:") {
            src.to_string()
        } else {
            format!("human:{src}")
        };
        format!(
            "open-fleet human grant v3\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            ts, ident, klass, answer, why_core, task_id, canonical
        )
        .into_bytes()
    } else {
        format!(
            "open-fleet human grant v2\n{}\n{}\n{}\n{}\n{}\n{}",
            ts, ident, klass, answer, why_core, task_id
        )
        .into_bytes()
    }
}

/// The UTC instant a DECISIONS timestamp names: one explicit grammar, the same regex as
/// `decisions.py` `_instant` (#811 AR-09), applied instead of a library parser so the engines
/// cannot disagree on which stamps are readable. `YYYY-MM-DD`, optionally `T` or one space,
/// `HH:MM`, optional `:SS` (00-59) and `.fraction` (1-9 digits, read to the microsecond), then
/// `Z`, `+HH:MM`, `+HHMM` (or `-`) or nothing (UTC). Anything else is unreadable.
pub fn instant(ts: &str) -> Option<DateTime<Utc>> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"^([0-9]{4})-([0-9]{2})-([0-9]{2})(?:[T ]([0-9]{2}):([0-9]{2})(?::([0-9]{2})(?:\.([0-9]{1,9}))?)?(?:([Zz])|([+-])([0-9]{2}):?([0-9]{2}))?)?$",
        )
        .expect("timestamp grammar")
    });
    let clean = ts.trim().trim_matches('`');
    let caps = re.captures(clean)?;
    let num = |i: usize| -> u32 {
        caps.get(i)
            .map_or(0, |m| m.as_str().parse::<u32>().unwrap_or(u32::MAX))
    };
    if num(1) == 0 {
        return None; // Python's datetime has no year 0
    }
    let date = NaiveDate::from_ymd_opt(i32::try_from(num(1)).ok()?, num(2), num(3))?;
    let micros = caps.get(7).map_or(0, |m| {
        let mut digits: String = m.as_str().chars().take(6).collect();
        while digits.len() < 6 {
            digits.push('0');
        }
        digits.parse::<u32>().unwrap_or(u32::MAX)
    });
    if num(6) > 59 {
        return None;
    }
    let naive = date.and_hms_micro_opt(num(4), num(5), num(6), micros)?;
    let mut offset_secs: i64 = 0;
    if let Some(sign) = caps.get(9) {
        let (oh, om) = (num(10), num(11));
        if oh > 23 || om > 59 {
            return None;
        }
        offset_secs = i64::from(oh * 3600 + om * 60);
        if sign.as_str() == "-" {
            offset_secs = -offset_secs;
        }
    }
    let utc = Utc.from_utc_datetime(&naive) - chrono::Duration::seconds(offset_secs);
    // `decisions.py` reads the instant `datetime.min` (UTC) as its unreadable sentinel.
    let py_min = NaiveDate::from_ymd_opt(1, 1, 1)?.and_hms_opt(0, 0, 0)?;
    (utc != Utc.from_utc_datetime(&py_min)).then_some(utc)
}

fn undated_sentinel() -> DateTime<Utc> {
    DateTime::<Utc>::MIN_UTC
}

pub fn recency(record: &DecisionRecord, position: usize) -> (DateTime<Utc>, usize) {
    (
        instant(&record.ts).unwrap_or_else(undated_sentinel),
        position,
    )
}

fn verify_ed25519(sig_hex: &str, payload: &[u8], pub_bytes: &[u8; 32]) -> bool {
    let Ok(sig_vec) = hex::decode(sig_hex) else {
        return false;
    };
    let Ok(sig_arr): Result<[u8; 64], _> = sig_vec.try_into() else {
        return false;
    };
    let sig = Signature::from_bytes(&sig_arr);
    let Ok(vk) = VerifyingKey::from_bytes(pub_bytes) else {
        return false;
    };
    vk.verify_strict(payload, &sig).is_ok()
}

pub fn validate_record(record: &DecisionRecord, grant_pub: Option<&[u8; 32]>) -> Vec<String> {
    let mut problems = Vec::new();
    if record.id.is_empty() {
        problems.push("empty gate-or-ask id".to_string());
    }
    if !CLASSES.contains(&record.class.as_str()) {
        problems.push(format!(
            "class {:?} is not one of {}",
            record.class,
            CLASSES.join(", ")
        ));
    }
    if record.answer.is_empty() {
        problems.push("empty answer".to_string());
    }
    if record.why.is_empty() {
        problems.push("empty why (a decision nobody can reconstruct is not a record)".to_string());
    }
    if has_invisible_cf(&record.raw)
        || [
            &record.ts,
            &record.id,
            &record.class,
            &record.answer,
            &record.why,
            &record.task_id,
        ]
        .iter()
        .any(|s| has_invisible_cf(s))
    {
        problems.push(
            "invisible format/bidi control character (Unicode Cf) in ledger record — refusing hidden text (#772)".to_string(),
        );
    }
    if has_line_break(&record.raw)
        || [
            &record.ts,
            &record.id,
            &record.class,
            &record.answer,
            &record.why,
            &record.task_id,
        ]
        .iter()
        .any(|s| has_line_break(s))
    {
        problems.push(
            "embedded carriage return or Unicode line break in ledger record — refusing line-break injection (one record, one line)".to_string(),
        );
    }
    match instant(&record.ts) {
        None => {
            problems.push(format!(
                "ts {:?} is not a readable timestamp — a record whose time cannot be read sorts before everything and would pass for history",
                record.ts
            ));
        }
        Some(dt) => {
            let ahead = (dt - Utc::now()).num_seconds();
            if ahead > MAX_FUTURE_SKEW_SECONDS {
                problems.push(format!(
                    "ts is {ahead}s in the future — active() ranks by ts, so a future stamp out-ranks every later decision on this id (P2-3)"
                ));
            }
        }
    }
    let shapes = secret_hits(&record.raw);
    if !shapes.is_empty() {
        problems.push(format!(
            "credential-shaped text ({}) — the log is permanent",
            shapes.join(", ")
        ));
    }
    if record.class != "one-way" {
        if let Some(caps) = human_source_suffix_re().captures(&record.why) {
            if caps.get(2).is_some() {
                problems.push(
                    "grant signature on a non-one-way line — a signed suffix only ever binds a one-way grant; refusing an unchecked signed-looking marker".to_string(),
                );
            }
        }
    }
    if record.class == "one-way" {
        let (name_opt, sig_opt, why_core) = human_grant_of(record);
        match (name_opt, sig_opt) {
            (None, _) => {
                problems.push(
                    "class one-way with no human source — the why must end with [source=human:<name>] recorded via append --source".to_string(),
                );
            }
            (Some(_), None) if grant_pub.is_some() => {
                problems.push(
                    "class one-way with no grant signature while a human grant pubkey is pinned (.orca/human-grant-pubkey) — every one-way line must carry a signature that verifies (sign-grant, then append --grant-sig)".to_string(),
                );
            }
            (Some(name), Some(sig)) => {
                if let Some(pub_bytes) = grant_pub {
                    let src = format!("human:{name}");
                    let p3 = grant_payload(
                        &record.id,
                        &record.answer,
                        &why_core,
                        &record.task_id,
                        &record.ts,
                        &record.class,
                        Some(&src),
                    );
                    let p2 = grant_payload(
                        &record.id,
                        &record.answer,
                        &why_core,
                        &record.task_id,
                        &record.ts,
                        &record.class,
                        None,
                    );
                    if !(verify_ed25519(&sig, &p3, pub_bytes)
                        || verify_ed25519(&sig, &p2, pub_bytes))
                    {
                        problems.push(
                            "grant signature does not verify against the pinned human grant pubkey for this line's ts/id/class/answer/why/task/source (payload v3/v2: a v1 signature, a spoofed source on v3, or one replayed under another ts does not)".to_string(),
                        );
                    }
                } else {
                    problems.push(
                        "carries a grant signature but no human grant pubkey is pinned (.orca/human-grant-pubkey) — a signature nothing can verify fails closed".to_string(),
                    );
                }
            }
            (Some(_), None) => {}
        }
    }
    problems
}

pub fn grant_problems(record: &DecisionRecord, grant_pub: Option<&[u8; 32]>) -> Vec<String> {
    let mut problems = Vec::new();
    if record.class != "one-way" {
        problems.push(format!(
            "class {:?} is not one-way — a grant is a one-way human decision",
            record.class
        ));
    }
    problems.extend(validate_record(record, grant_pub));
    problems
}

fn is_standing_malformed(record: &DecisionRecord) -> bool {
    if record.id.is_empty() || record.answer.is_empty() || record.why.is_empty() {
        return true;
    }
    if !CLASSES.contains(&record.class.as_str()) {
        return true;
    }
    let Some(dt) = instant(&record.ts) else {
        return true;
    };
    if (dt - Utc::now()).num_seconds() > MAX_FUTURE_SKEW_SECONDS {
        return true;
    }
    if has_invisible_cf(&record.raw)
        || [
            &record.ts,
            &record.id,
            &record.class,
            &record.answer,
            &record.why,
            &record.task_id,
        ]
        .iter()
        .any(|s| has_invisible_cf(s))
    {
        return true;
    }
    if has_line_break(&record.raw)
        || [
            &record.ts,
            &record.id,
            &record.class,
            &record.answer,
            &record.why,
            &record.task_id,
        ]
        .iter()
        .any(|s| has_line_break(s))
    {
        return true;
    }
    if record.class != "one-way" {
        if let Some(caps) = human_source_suffix_re().captures(&record.why) {
            if caps.get(2).is_some() {
                return true;
            }
        }
    }
    false
}

fn is_waiver_retirement(record: &DecisionRecord, prior_one_way: Option<&DecisionRecord>) -> bool {
    record.id.trim().starts_with("floor-waiver:")
        && record.answer.trim().eq_ignore_ascii_case("superseded")
        && prior_one_way
            .map(|p| p.answer.trim().eq_ignore_ascii_case("allow"))
            .unwrap_or(false)
}

fn valid_one_way(record: &DecisionRecord, grant_pub: Option<&[u8; 32]>) -> bool {
    record.class == "one-way" && grant_problems(record, grant_pub).is_empty()
}

pub fn standing(records: &[DecisionRecord], grant_pub: Option<&[u8; 32]>) -> Vec<DecisionRecord> {
    let mut survivors: Vec<(usize, &DecisionRecord)> = Vec::new();
    for (pos, r) in records.iter().enumerate() {
        if is_standing_malformed(r) {
            continue;
        }
        // With a key pinned, a one-way line stands only if its signature verifies. With none
        // pinned the marker is a record-format check, as in the reference engine: only a line
        // carrying a signature nothing can verify is dropped (#811 AR-35). Dropping every line
        // with a grant problem dropped an unsourced one-way retirement and kept the grant.
        if r.class == "one-way" {
            let drop = match grant_pub {
                Some(_) => !grant_problems(r, grant_pub).is_empty(),
                None => human_grant_of(r).1.is_some(),
            };
            if drop {
                continue;
            }
        }
        survivors.push((pos, r));
    }

    type RankedDecision<'a> = ((DateTime<Utc>, usize), &'a DecisionRecord);
    let mut one_way_by_id: HashMap<&str, Vec<RankedDecision<'_>>> = HashMap::new();
    for &(pos, r) in &survivors {
        if valid_one_way(r, grant_pub) {
            one_way_by_id
                .entry(r.id.as_str())
                .or_default()
                .push((recency(r, pos), r));
        }
    }
    for rows in one_way_by_id.values_mut() {
        rows.sort_by_key(|(k, _)| *k);
    }

    let mut out = Vec::new();
    for (pos, r) in survivors {
        if r.class != "one-way" {
            let my_key = recency(r, pos);
            if let Some(rows) = one_way_by_id.get(r.id.as_str()) {
                let prior: Vec<&DecisionRecord> = rows
                    .iter()
                    .filter(|(k, _)| *k < my_key)
                    .map(|(_, rec)| *rec)
                    .collect();
                if let Some(last_prior) = prior.last().copied() {
                    if !is_waiver_retirement(r, Some(last_prior)) {
                        continue;
                    }
                }
            }
        }
        out.push(r.clone());
    }
    out
}

pub fn active(records: &[DecisionRecord]) -> Vec<DecisionRecord> {
    let mut latest: HashMap<&str, ((DateTime<Utc>, usize), &DecisionRecord)> = HashMap::new();
    let mut order: Vec<&str> = Vec::new();
    for (pos, rec) in records.iter().enumerate() {
        let key = recency(rec, pos);
        match latest.get(rec.id.as_str()) {
            None => {
                order.push(rec.id.as_str());
                latest.insert(rec.id.as_str(), (key, rec));
            }
            Some((cur_key, _)) if key > *cur_key => {
                latest.insert(rec.id.as_str(), (key, rec));
            }
            _ => {}
        }
    }
    order
        .into_iter()
        .filter_map(|id| latest.get(id).map(|(_, r)| *r))
        .filter(|r| !r.answer.trim().eq_ignore_ascii_case("superseded"))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey, Verifier};

    #[test]
    fn instant_reads_exactly_the_shared_grammar() {
        let at = |s: &str| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f")
                .map(|n| Utc.from_utc_datetime(&n))
                .unwrap()
        };
        for (ts, want) in [
            ("2026-09-01T10:30Z", "2026-09-01 10:30:00"),
            ("2026-09-01T10:30", "2026-09-01 10:30:00"),
            ("2026-09-01 10:30:00z", "2026-09-01 10:30:00"),
            ("2026-09-01T10:30:00.5+05:30", "2026-09-01 05:00:00.5"),
            ("2026-09-01T10:30:00+0530", "2026-09-01 05:00:00"),
            (
                "2026-09-01T10:30:00.123456789-02:00",
                "2026-09-01 12:30:00.123456",
            ),
            ("`2026-09-01`", "2026-09-01 00:00:00"),
        ] {
            assert_eq!(instant(ts), Some(at(want)), "{ts}");
        }
        for ts in [
            "2026-09-01T10:30:60Z",
            "2026-09-01  10:30Z",
            "2026-09-01T10Z",
            "2026-09-01T10:30:00+05",
            "2026-09-01X10:30Z",
            "2026-09-01t10:30Z",
            "2026-02-30",
            "2026-09-01T24:00Z",
            "2026-09-01T10:30:00,5Z",
            "2026-09-01T10:30+24:00",
            "0000-01-01",
            "0001-01-01T00:00:00Z",
            "\u{0662}026-09-01",
        ] {
            assert_eq!(instant(ts), None, "{ts}");
        }
    }

    fn mk_record(id: &str, class: &str, answer: &str, why: &str) -> DecisionRecord {
        let line = format!("2026-09-01T00:00:00Z · {id} · {class} · {answer} · {why} · t-1");
        parse_line(&line).expect("valid line")
    }

    #[test]
    fn verify_ed25519_uses_strict_verification_and_rejects_small_order_forgery() {
        // Identity point (order 1) as public key and R = identity, S = 0:
        // cofactored verification accepts [8][0]B == [8]I + [8][k]I, but verify_strict rejects it.
        let mut small_order_pub = [0u8; 32];
        small_order_pub[0] = 1; // compressed Edwards identity point (x=0, y=1)
        let mut forged_sig = [0u8; 64];
        forged_sig[0] = 1; // R = identity, S = 0
        let sig_hex = hex::encode(forged_sig);
        let payload = grant_payload(
            "gate-1",
            "allow",
            "deploy",
            "t-1",
            "2026-09-01T00:00:00Z",
            "one-way",
            Some("human:lia"),
        );

        // Confirm the non-strict verifier would have accepted this forgery.
        let vk = VerifyingKey::from_bytes(&small_order_pub).expect("identity point decodes");
        let sig = Signature::from_bytes(&forged_sig);
        assert!(vk.verify(&payload, &sig).is_ok());

        // Strict verification rejects it.
        assert!(!verify_ed25519(&sig_hex, &payload, &small_order_pub));
        let rec = mk_record(
            "gate-1",
            "one-way",
            "allow",
            &format!("deploy [source=human:lia sig={sig_hex}]"),
        );
        assert!(!validate_record(&rec, Some(&small_order_pub)).is_empty());

        // Genuine Ed25519 key + canonical signature still verifies.
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let genuine_pub = sk.verifying_key().to_bytes();
        let genuine_sig = sk.sign(&payload);
        let genuine_hex = hex::encode(genuine_sig.to_bytes());
        assert!(verify_ed25519(&genuine_hex, &payload, &genuine_pub));
        let good = mk_record(
            "gate-1",
            "one-way",
            "allow",
            &format!("deploy [source=human:lia sig={genuine_hex}]"),
        );
        assert!(validate_record(&good, Some(&genuine_pub)).is_empty());

        // Non-canonical signature (S + L would overflow or high-bit set, or malleated S):
        let mut non_canonical = genuine_sig.to_bytes();
        // Flip top bit of S so scalar S is unreduced (>= L).
        non_canonical[63] |= 0x80;
        assert!(!verify_ed25519(
            &hex::encode(non_canonical),
            &payload,
            &genuine_pub
        ));
    }

    #[test]
    fn standing_rejects_sourceless_and_synthetic_one_way_even_when_unpinned() {
        let mech = mk_record("g-mech", "mechanical", "retry", "transient error");
        let legit_ow = mk_record(
            "g-legit",
            "one-way",
            "allow",
            "deploy to prod [source=human:lia]",
        );
        let sourceless = mk_record("g-nosrc", "one-way", "allow", "deploy to prod");
        let empty_src = mk_record(
            "g-empty",
            "one-way",
            "allow",
            "deploy to prod [source=human:]",
        );
        let non_human_actor = mk_record(
            "g-nonhuman",
            "one-way",
            "allow",
            "deploy to prod [source=agent:bot]",
        );
        let mut all = vec![
            mech.clone(),
            legit_ow.clone(),
            sourceless,
            empty_src,
            non_human_actor,
        ];
        for synth in [
            "agent",
            "assistant",
            "worker",
            "model",
            "auto",
            "bot",
            "system",
            "unknown",
        ] {
            all.push(mk_record(
                &format!("g-{synth}"),
                "one-way",
                "allow",
                &format!("deploy [source=human:{synth}]"),
            ));
        }

        // #811 AR-35: unpinned, a one-way line is dropped only if it carries a signature, as the
        // reference engine does; these lines carry none, so every one is still listed (none is a
        // valid grant: grant_problems() refuses each, which is what the floor guard checks).
        let kept = standing(&all, None);
        assert_eq!(kept, all);
    }

    #[test]
    fn ar37_information_separators_are_line_breaks() {
        for sep in ['\x1c', '\x1d', '\x1e', '\x0b', '\u{2028}'] {
            assert!(has_line_break(&format!("flaky{sep}net")), "{sep:?}");
            let rec = mk_record("g-1", "mechanical", "retry", &format!("flaky{sep}net"));
            assert!(
                !validate_record(&rec, None).is_empty(),
                "{sep:?} passed check"
            );
        }
        assert!(!has_line_break("flaky\x1fnet"));
    }

    #[test]
    fn ar35_unpinned_only_a_signed_one_way_line_is_dropped() {
        let grant = mk_record("w", "one-way", "allow", "ok [source=human:lia]");
        let mut retire = mk_record("w", "one-way", "superseded", "shipped");
        retire.ts = "2026-09-12T00:00:00Z".to_string();
        let why = format!("no [source=human:lia sig={}]", "0".repeat(128));
        let mut signed = mk_record("w", "one-way", "deny", &why);
        signed.ts = "2026-09-13T00:00:00Z".to_string();
        let kept = standing(&[grant.clone(), retire.clone(), signed], None);
        assert_eq!(kept, vec![grant, retire]);
    }

    #[test]
    fn secret_redaction_catches_provider_keys_pats_env_vars_and_full_pem_blocks() {
        let anthropic = concat!("sk-a", "nt-api03-abcdefghij123456_xyz");
        let openai_proj = concat!("sk-pr", "oj-abcdef_123456-xyz789");
        let gh_pat = concat!("github_", "pat_11ABCDEF0123456789_abcdef");
        let env_api = concat!("OPENAI_API_", "KEY=super_secret_val");
        let env_tok = concat!("MY_SERVICE_", "TOKEN=tok12345");
        let env_pwd = concat!("DB_PASS", "WORD=\"p@ssword123\"");
        let pem = concat!(
            "-----BEGIN EC PRI",
            "VATE KEY-----\nMIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgSECRETBODY\n-----END EC PRI",
            "VATE KEY-----"
        );

        for (label, sample) in [
            ("anthropic", anthropic),
            ("openai_proj", openai_proj),
            ("gh_pat", gh_pat),
            ("env_api", env_api),
            ("env_tok", env_tok),
            ("env_pwd", env_pwd),
            ("pem", pem),
        ] {
            let hits = secret_hits(sample);
            assert!(!hits.is_empty(), "{label} should be detected as a secret");
            let redacted = redact_secrets(sample);
            assert!(
                redacted.contains("[REDACTED:"),
                "{label} should contain redaction marker: {redacted}"
            );
            assert!(
                !redacted.contains("SECRETBODY")
                    && !redacted.contains("abcdefghij")
                    && !redacted.contains("super_secret_val")
                    && !redacted.contains("tok12345")
                    && !redacted.contains("p@ssword123")
                    && !redacted.contains("11ABCDEF0123456789"),
                "{label} leaked raw secret material in redacted output: {redacted}"
            );
        }

        // Ordinary prose remains unflagged.
        assert!(secret_hits("the token bucket refilled, so retry once").is_empty());
    }
}
